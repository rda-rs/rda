//! The state and counters of a gateway proxy, and its management
//! endpoints: `/healthz`, `/readyz`, `/metrics` and
//! `/snapshot/{partition}` on the metrics port.
//!
//! Liveness only says the process answers: a Discord outage must not get
//! the proxy restarted, which would cost identifies. Readiness says every
//! shard of the range has a session (READY or RESUMED since its last
//! disconnect) and the proxy is not shutting down. Both answer with a
//! status word only, except while the proxy waits after an earlier run's
//! fatal error (see [`fatal`](super::fatal)): liveness then still passes,
//! with `fatal: <reason>` as its body, and readiness fails.
//!
//! `GET /snapshot/{partition}` answers with a cache snapshot of the
//! partition's guilds (`application/octet-stream`, the format of
//! `rda_cache::snapshot`), for a worker that takes the partition over.
//! It holds the guild structure of every guild in the partition, so it is
//! served only with the snapshot secret (`Proxy-Authorization: Bearer
//! <secret>`, else `407` with `X-Rda-Proxy: auth`), over a connection
//! with a client certificate from the client CA (mutual TLS, else the same
//! `407`), or with both when both are configured. Without either it is
//! served only while the port is on a loopback address; otherwise it
//! answers `404`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{Request, Response, StatusCode};
use rda_base::metrics::{self, MetricsSink as _, Registry, text};
use rda_base::rt::BoxFuture;
use rda_cache::Cache;
use rda_gateway::source::partition::PartitionKey;
use rda_http::proxy::ProxySecret;

use super::commands::CommandStats;
use super::defer::DeferStats;
use crate::server::Handler;
use crate::tls::ClientCertified;

/// What a gateway proxy reports.
///
/// Every counter and gauge lives in [`metrics`](Self::metrics), under the
/// names of rda-base's metric catalog, so `/metrics` and the OTLP export
/// carry the same series.
#[derive(Debug)]
pub(crate) struct GatewayStats {
    /// Worker commands.
    pub(crate) commands: CommandStats,
    /// Interactions the proxy deferred, or decided not to
    /// (`--auto-defer-after`).
    pub(crate) defer: Arc<DeferStats>,
    /// The proxy's and the shards' metrics (reconnects, latency, events,
    /// publishing, commands); the shard tasks record into it as well.
    pub(crate) metrics: Arc<Registry>,
    /// Whether each shard of the range has a session, by shard number.
    sessions: Mutex<BTreeMap<u32, bool>>,
    /// The shard count of the bot those shards belong to. During a reshard
    /// the old shards still report for a moment under the same numbers.
    total: AtomicU32,
    /// Set once the proxy shuts down.
    stopping: AtomicBool,
    /// While the proxy waits after an earlier run's fatal error: what went
    /// wrong.
    fatal: Mutex<Option<String>>,
}

impl Default for GatewayStats {
    fn default() -> Self {
        Self::new(Arc::new(Registry::new()))
    }
}

impl GatewayStats {
    /// The stats of a proxy that records into `metrics`.
    ///
    /// The proxy's own counters and gauges start at `0`, so they are
    /// served before anything happened.
    pub(crate) fn new(metrics: Arc<Registry>) -> Self {
        for name in [
            metrics::PROXY_GATEWAY_PUBLISHED_TOTAL,
            metrics::PROXY_GATEWAY_PUBLISH_FAILURES_TOTAL,
            metrics::PROXY_GATEWAY_PROJECTION_FAILURES_TOTAL,
        ] {
            metrics.add(name, &[], 0);
        }
        for name in [
            metrics::PROXY_GATEWAY_SHARDS,
            metrics::PROXY_GATEWAY_SHARDS_CONNECTED,
        ] {
            metrics.set(name, &[], 0.0);
        }
        Self {
            commands: CommandStats::new(Arc::clone(&metrics)),
            defer: Arc::new(DeferStats::new(Arc::clone(&metrics))),
            metrics,
            sessions: Mutex::new(BTreeMap::new()),
            total: AtomicU32::new(0),
            stopping: AtomicBool::new(false),
            fatal: Mutex::new(None),
        }
    }

    /// Counts `count` events stored in the broker.
    pub(crate) fn published(&self, count: u64) {
        self.metrics
            .add(metrics::PROXY_GATEWAY_PUBLISHED_TOTAL, &[], count);
    }

    /// Counts a publish round trip that failed.
    pub(crate) fn publish_failure(&self) {
        self.metrics
            .increment(metrics::PROXY_GATEWAY_PUBLISH_FAILURES_TOTAL, &[]);
    }

    /// Counts a batch the cache projection could not write.
    pub(crate) fn projection_failure(&self) {
        self.metrics
            .increment(metrics::PROXY_GATEWAY_PROJECTION_FAILURES_TOTAL, &[]);
    }

    /// Starts tracking `shard` of `total`, without a session.
    pub(crate) fn add_shard(&self, (shard, total): (u32, u32)) {
        let mut sessions = self.sessions();
        self.total.store(total, Ordering::Relaxed);
        sessions.insert(shard, false);
        self.count_shards(&sessions);
    }

    /// Tracks `shards` of `total` instead of the shards tracked so far, each with a
    /// session: after a reshard's cut-over, every new shard received
    /// `READY`.
    pub(crate) fn replace_shards(&self, shards: impl IntoIterator<Item = u32>, total: u32) {
        let mut sessions = self.sessions();
        self.total.store(total, Ordering::Relaxed);
        sessions.clear();
        sessions.extend(shards.into_iter().map(|shard| (shard, true)));
        self.count_shards(&sessions);
    }

    /// Records whether `shard` of `total` has a session now. Ignored for a
    /// shard of another shard count: one that a reshard replaced.
    pub(crate) fn set_session(&self, (shard, total): (u32, u32), connected: bool) {
        let mut sessions = self.sessions();
        if self.total.load(Ordering::Relaxed) != total {
            return;
        }
        sessions.insert(shard, connected);
        self.count_shards(&sessions);
    }

    /// Sets the shard gauges from `sessions`.
    fn count_shards(&self, sessions: &BTreeMap<u32, bool>) {
        let connected = sessions.values().filter(|connected| **connected).count();
        for (name, count) in [
            (metrics::PROXY_GATEWAY_SHARDS, sessions.len()),
            (metrics::PROXY_GATEWAY_SHARDS_CONNECTED, connected),
        ] {
            self.metrics.set(
                name,
                &[],
                f64::from(u32::try_from(count).unwrap_or(u32::MAX)),
            );
        }
    }

    /// Marks the proxy as shutting down: it is no longer ready.
    pub(crate) fn stop(&self) {
        self.stopping.store(true, Ordering::Relaxed);
    }

    /// Shows `reason` in the liveness answer while the proxy waits after
    /// an earlier run's fatal error; `None` once the wait is over.
    pub(crate) fn set_fatal(&self, reason: Option<String>) {
        *self.fatal.lock().unwrap_or_else(PoisonError::into_inner) = reason;
    }

    /// The fatal error the proxy waits after, if it does.
    pub(crate) fn fatal(&self) -> Option<String> {
        self.fatal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether every shard has a session and the proxy is not stopping.
    pub(crate) fn is_ready(&self) -> bool {
        let sessions = self.sessions();
        !self.stopping.load(Ordering::Relaxed)
            && !sessions.is_empty()
            && sessions.values().all(|connected| *connected)
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, BTreeMap<u32, bool>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The Prometheus text exposition of the proxy's and the shards'
    /// metrics: metrics in name order, series in label order.
    pub(crate) fn render(&self) -> String {
        self.metrics.render()
    }
}

/// Who may download partition snapshots, and from which cache.
pub(crate) struct Snapshots {
    pub(crate) cache: Arc<Cache>,
    pub(crate) partitions: u32,
    /// The secret callers must send; `None` serves anyone (loopback only)
    /// unless client certificates are required.
    pub(crate) secret: Option<ProxySecret>,
    /// Whether callers need a client certificate from the client CA
    /// (requests marked [`ClientCertified`]).
    pub(crate) client_certificates: bool,
}

/// The management endpoints of a gateway proxy.
pub(crate) struct GatewayManagement {
    stats: Arc<GatewayStats>,
    snapshots: Option<Snapshots>,
}

impl GatewayManagement {
    /// The health and metrics endpoints of `stats`, without snapshots.
    pub(crate) fn new(stats: Arc<GatewayStats>) -> Self {
        Self {
            stats,
            snapshots: None,
        }
    }

    /// Serves partition snapshots as `snapshots` allows.
    pub(crate) fn snapshots(mut self, snapshots: Snapshots) -> Self {
        self.snapshots = Some(snapshots);
        self
    }

    /// Answers `GET /snapshot/{partition}`.
    async fn snapshot(&self, request: &Request<Bytes>, partition: &str) -> Response<Bytes> {
        let Some(snapshots) = &self.snapshots else {
            return plain(StatusCode::NOT_FOUND, "not found\n");
        };
        let refusal = if snapshots.client_certificates
            && request.extensions().get::<ClientCertified>().is_none()
        {
            Some("a client certificate from the client CA is required\n")
        } else if let Some(secret) = &snapshots.secret {
            let given = request
                .headers()
                .get(http::header::PROXY_AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .and_then(|value| ProxySecret::new(value).ok());
            (given.as_ref() != Some(secret)).then_some("the snapshot secret is missing or wrong\n")
        } else {
            None
        };
        if let Some(refusal) = refusal {
            let mut response = plain(StatusCode::PROXY_AUTHENTICATION_REQUIRED, refusal);
            response.headers_mut().insert(
                rda_http::proxy::PROXY_HEADER,
                http::HeaderValue::from_static("auth"),
            );
            return response;
        }
        if request.method() != http::Method::GET {
            return plain(StatusCode::METHOD_NOT_ALLOWED, "use GET\n");
        }
        let partitions = snapshots.partitions;
        let Some(partition) = partition
            .parse::<u32>()
            .ok()
            .filter(|partition| *partition < partitions)
        else {
            return plain(StatusCode::NOT_FOUND, "no such partition\n");
        };
        let cache = Arc::clone(&snapshots.cache);
        // Each guild is copied with its stream position, so the snapshot
        // may be taken while events are applied.
        let encoded = tokio::task::spawn_blocking(move || {
            cache
                .snapshot_partition(partition, partitions, |guild| {
                    PartitionKey::Guild(guild).partition(partitions) == partition
                })
                .encode()
        })
        .await;
        match encoded {
            Ok(bytes) => Response::builder()
                .status(StatusCode::OK)
                .header(CONTENT_TYPE, "application/octet-stream")
                .body(Bytes::from(bytes))
                .unwrap_or_else(|_| Response::new(Bytes::new())),
            Err(_) => plain(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the snapshot could not be taken\n",
            ),
        }
    }
}

/// A plain-text response.
fn plain(status: StatusCode, body: &'static str) -> Response<Bytes> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain")
        .body(Bytes::from_static(body.as_bytes()))
        .unwrap_or_else(|_| Response::new(Bytes::new()))
}

impl Handler for GatewayManagement {
    fn call(self: Arc<Self>, request: Request<Bytes>) -> BoxFuture<'static, Response<Bytes>> {
        Box::pin(async move {
            let path = request.uri().path().to_owned();
            if let Some(partition) = path.strip_prefix("/snapshot/") {
                return self.snapshot(&request, partition).await;
            }
            match path.as_str() {
                "/healthz" => match self.stats.fatal() {
                    Some(reason) => Response::builder()
                        .status(StatusCode::OK)
                        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
                        .body(Bytes::from(format!("fatal: {reason}\n")))
                        .unwrap_or_else(|_| Response::new(Bytes::new())),
                    None => plain(StatusCode::OK, "ok\n"),
                },
                "/readyz" if self.stats.is_ready() => plain(StatusCode::OK, "ready\n"),
                "/readyz" => plain(StatusCode::SERVICE_UNAVAILABLE, "not ready\n"),
                "/metrics" => Response::builder()
                    .status(StatusCode::OK)
                    .header(CONTENT_TYPE, text::CONTENT_TYPE)
                    .body(Bytes::from(self.stats.render()))
                    .unwrap_or_else(|_| Response::new(Bytes::new())),
                _ => plain(StatusCode::NOT_FOUND, "not found\n"),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rda_model::id::GuildId;

    async fn get(management: &Arc<GatewayManagement>, path: &str) -> (StatusCode, String) {
        let request = Request::get(path).body(Bytes::new()).unwrap();
        let response = Arc::clone(management).call(request).await;
        let status = response.status();
        (
            status,
            String::from_utf8(response.into_body().to_vec()).unwrap(),
        )
    }

    #[tokio::test]
    async fn ready_once_every_shard_has_a_session_until_stopping() {
        let stats = Arc::new(GatewayStats::default());
        let management = Arc::new(GatewayManagement::new(Arc::clone(&stats)));
        assert_eq!(get(&management, "/healthz").await.0, StatusCode::OK);
        assert_eq!(
            get(&management, "/readyz").await.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "no shard yet"
        );
        stats.add_shard((0, 5));
        stats.add_shard((1, 5));
        stats.set_session((0, 5), true);
        assert_eq!(
            get(&management, "/readyz").await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        stats.set_session((1, 5), true);
        assert_eq!(
            get(&management, "/readyz").await,
            (StatusCode::OK, "ready\n".to_owned())
        );
        stats.stop();
        assert_eq!(
            get(&management, "/readyz").await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(
            get(&management, "/snapshot/1").await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn a_fatal_wait_stays_live_and_shows_its_reason() {
        let stats = Arc::new(GatewayStats::default());
        let management = Arc::new(GatewayManagement::new(Arc::clone(&stats)));
        stats.set_fatal(Some("the bot token is invalid".to_owned()));
        assert_eq!(
            get(&management, "/healthz").await,
            (
                StatusCode::OK,
                "fatal: the bot token is invalid\n".to_owned()
            )
        );
        assert_eq!(
            get(&management, "/readyz").await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        stats.set_fatal(None);
        assert_eq!(
            get(&management, "/healthz").await,
            (StatusCode::OK, "ok\n".to_owned())
        );
    }

    #[tokio::test]
    async fn snapshots_can_require_a_client_certificate_and_the_secret() {
        let management = Arc::new(
            GatewayManagement::new(Arc::new(GatewayStats::default())).snapshots(Snapshots {
                cache: Arc::new(Cache::new()),
                partitions: 4,
                secret: Some(ProxySecret::new("snapshot-secret").unwrap()),
                client_certificates: true,
            }),
        );
        let request = |certified: bool, secret: &str| {
            let mut request = Request::get("/snapshot/0")
                .header("proxy-authorization", format!("Bearer {secret}"))
                .body(Bytes::new())
                .unwrap();
            if certified {
                request.extensions_mut().insert(ClientCertified);
            }
            request
        };
        let status = |request| async { Arc::clone(&management).call(request).await.status() };
        let refused = StatusCode::PROXY_AUTHENTICATION_REQUIRED;
        assert_eq!(status(request(false, "snapshot-secret")).await, refused);
        assert_eq!(status(request(true, "wrong")).await, refused);
        assert_eq!(
            status(request(true, "snapshot-secret")).await,
            StatusCode::OK
        );
        // Health checks need neither.
        let health = Request::get("/healthz").body(Bytes::new()).unwrap();
        assert_eq!(status(health).await, StatusCode::OK);
    }

    #[tokio::test]
    async fn snapshots_need_the_secret_and_hold_the_partitions_guilds() {
        let cache = Arc::new(Cache::new());
        let guild = r#"{"op":0,"s":1,"t":"GUILD_CREATE","d":{"id":"81384788765712384","unavailable":true}}"#;
        if let rda_gateway::dispatch::Payload::Event(event) =
            rda_gateway::pipeline::process::parse(Bytes::from_static(guild.as_bytes()))
        {
            cache.apply_at(&event, rda_cache::EventPosition::new(7, 1));
        }
        let partition =
            PartitionKey::Guild(GuildId::new(81_384_788_765_712_384).unwrap()).partition(4);
        let management = Arc::new(
            GatewayManagement::new(Arc::new(GatewayStats::default())).snapshots(Snapshots {
                cache,
                partitions: 4,
                secret: Some(ProxySecret::new("snapshot-secret").unwrap()),
                client_certificates: false,
            }),
        );
        let path = format!("/snapshot/{partition}");
        let response = Arc::clone(&management)
            .call(Request::get(&path).body(Bytes::new()).unwrap())
            .await;
        assert_eq!(response.status(), StatusCode::PROXY_AUTHENTICATION_REQUIRED);
        assert_eq!(response.headers()["x-rda-proxy"], "auth");
        let authorized = |path: &str| {
            Request::get(path)
                .header("proxy-authorization", "Bearer snapshot-secret")
                .body(Bytes::new())
                .unwrap()
        };
        assert_eq!(
            Arc::clone(&management)
                .call(authorized("/snapshot/4"))
                .await
                .status(),
            StatusCode::NOT_FOUND,
            "partitions are 0..4"
        );
        let response = Arc::clone(&management).call(authorized(&path)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let restored = Cache::new();
        let report = restored
            .restore_partition(response.body(), partition, 4)
            .unwrap();
        assert_eq!(report.guilds, 1);
        assert_eq!(report.applied, Some(rda_cache::EventPosition::new(7, 1)));
        let other = (partition + 1) % 4;
        let response = Arc::clone(&management)
            .call(authorized(&format!("/snapshot/{other}")))
            .await;
        let report = Cache::new()
            .restore_partition(response.body(), other, 4)
            .unwrap();
        assert_eq!(report.guilds, 0, "only the partition's guilds");
    }

    #[tokio::test]
    async fn metrics_cover_publishing_commands_and_shards() {
        let stats = Arc::new(GatewayStats::default());
        stats.add_shard((3, 5));
        stats.set_session((3, 5), true);
        stats.published(7);
        stats.commands.count("sent");
        stats.commands.count("sent");
        let (status, body) = get(&Arc::new(GatewayManagement::new(stats)), "/metrics").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("rda_proxy_gateway_published_total 7"),
            "{body}"
        );
        assert!(body.contains("rda_proxy_gateway_commands_total{outcome=\"sent\"} 2"));
        assert!(body.contains("rda_proxy_gateway_shards_connected 1"));
        assert!(body.contains("# TYPE rda_proxy_gateway_shards gauge\n"));
    }

    /// What the proxy served before its counters moved onto the
    /// registry, for the values recorded in `the_served_text_is_pinned`.
    /// Only the order of metrics and series may differ.
    const SERVED: &str = r#"# HELP rda_proxy_gateway_published_total Gateway events the proxy stored in the broker.
# TYPE rda_proxy_gateway_published_total counter
rda_proxy_gateway_published_total 7
# HELP rda_proxy_gateway_publish_failures_total Publish round trips to the broker that failed and were retried.
# TYPE rda_proxy_gateway_publish_failures_total counter
rda_proxy_gateway_publish_failures_total 0
# HELP rda_proxy_gateway_projection_failures_total Batches of events the proxy could not write to the cache projection in Redis.
# TYPE rda_proxy_gateway_projection_failures_total counter
rda_proxy_gateway_projection_failures_total 0
# HELP rda_proxy_gateway_commands_total Gateway commands from workers, by outcome: sent on the shard, failed, stale (waited too long), rejected (did not decode).
# TYPE rda_proxy_gateway_commands_total counter
rda_proxy_gateway_commands_total{outcome="sent"} 2
rda_proxy_gateway_commands_total{outcome="failed"} 0
rda_proxy_gateway_commands_total{outcome="stale"} 0
rda_proxy_gateway_commands_total{outcome="rejected"} 0
# HELP rda_proxy_gateway_auto_defer_total Interactions the gateway proxy's automatic defer (`rda-proxy gateway --auto-defer-after`) decided on, by outcome: `sent` (deferred by the proxy), `failed` (Discord refused the defer or it could not be sent; the claim was released so a worker can still answer), `read` (a worker read it in time), `answered` (a worker answered first), `late` (no decision in time, or Redis failed), `skipped` (the workers' registry does not allow it) or `dropped` (too many waiting). Served by the proxy's own `/metrics`.
# TYPE rda_proxy_gateway_auto_defer_total counter
rda_proxy_gateway_auto_defer_total{outcome="sent"} 0
rda_proxy_gateway_auto_defer_total{outcome="failed"} 0
rda_proxy_gateway_auto_defer_total{outcome="read"} 0
rda_proxy_gateway_auto_defer_total{outcome="answered"} 0
rda_proxy_gateway_auto_defer_total{outcome="late"} 1
rda_proxy_gateway_auto_defer_total{outcome="skipped"} 0
rda_proxy_gateway_auto_defer_total{outcome="dropped"} 0
# HELP rda_proxy_gateway_shards Shards this proxy runs.
# TYPE rda_proxy_gateway_shards gauge
rda_proxy_gateway_shards 2
# HELP rda_proxy_gateway_shards_connected Shards of this proxy with a gateway session.
# TYPE rda_proxy_gateway_shards_connected gauge
rda_proxy_gateway_shards_connected 1
"#;

    #[test]
    fn the_served_text_is_pinned() {
        let stats = GatewayStats::default();
        stats.add_shard((3, 5));
        stats.add_shard((4, 5));
        stats.set_session((3, 5), true);
        stats.published(7);
        stats.commands.count("sent");
        stats.commands.count("sent");
        stats.defer.count(super::super::defer::Outcome::Late);
        let sorted = |text: &str| {
            let mut lines: Vec<String> = text.lines().map(str::to_owned).collect();
            lines.sort_unstable();
            lines
        };
        let text = stats.render();
        assert_eq!(sorted(&text), sorted(SERVED), "{text}");
    }

    #[test]
    fn rejected_commands_follow_the_readers_total() {
        let stats = GatewayStats::default();
        stats.commands.rejected(2);
        stats.commands.rejected(5);
        stats.commands.rejected(5);
        let rejected = stats
            .metrics
            .value(metrics::PROXY_GATEWAY_COMMANDS_TOTAL, &["rejected"]);
        assert_eq!(rejected, Some(5.0));
    }

    #[test]
    fn a_replaced_shard_does_not_mark_its_successor_down() {
        let stats = GatewayStats::default();
        stats.add_shard((0, 1));
        stats.set_session((0, 1), true);
        stats.replace_shards([0, 1], 2);
        stats.set_session((0, 1), false);
        assert!(stats.sessions().values().all(|connected| *connected));
        stats.set_session((0, 2), false);
        assert_eq!(stats.sessions().get(&0), Some(&false));
    }
}

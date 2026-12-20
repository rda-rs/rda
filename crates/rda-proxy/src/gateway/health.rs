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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use http::header::CONTENT_TYPE;
use http::{Request, Response, StatusCode};
use rda_base::metrics::{self, MetricKind, Registry, text};
use rda_base::rt::BoxFuture;
use rda_cache::Cache;
use rda_gateway::source::partition::PartitionKey;
use rda_http::proxy::ProxySecret;

use super::commands::CommandStats;
use super::defer::DeferStats;
use crate::server::Handler;
use crate::tls::ClientCertified;

/// What a gateway proxy reports.
#[derive(Debug, Default)]
pub(crate) struct GatewayStats {
    /// Events stored in the broker.
    pub(crate) published: AtomicU64,
    /// Publish round trips that failed (and were retried).
    pub(crate) failures: AtomicU64,
    /// Cache projection writes that failed.
    pub(crate) projection_failures: AtomicU64,
    /// Worker commands.
    pub(crate) commands: CommandStats,
    /// Interactions the proxy deferred, or decided not to
    /// (`--auto-defer-after`).
    pub(crate) defer: Arc<DeferStats>,
    /// The shards' metrics (reconnects, latency, events), from the shard
    /// tasks.
    pub(crate) shard_metrics: Arc<Registry>,
    /// Whether each shard of the range has a session, by shard number.
    sessions: Mutex<BTreeMap<u32, bool>>,
    /// Set once the proxy shuts down.
    stopping: AtomicBool,
    /// While the proxy waits after an earlier run's fatal error: what went
    /// wrong.
    fatal: Mutex<Option<String>>,
}

impl GatewayStats {
    /// Starts tracking `shard`, without a session.
    pub(crate) fn add_shard(&self, shard: u32) {
        self.sessions().insert(shard, false);
    }

    /// Tracks `shards` instead of the shards tracked so far, each with a
    /// session: after a reshard's cut-over, every new shard received
    /// `READY`.
    pub(crate) fn replace_shards(&self, shards: impl IntoIterator<Item = u32>) {
        let mut sessions = self.sessions();
        sessions.clear();
        sessions.extend(shards.into_iter().map(|shard| (shard, true)));
    }

    /// Records whether `shard` has a session now.
    pub(crate) fn set_session(&self, shard: u32, connected: bool) {
        self.sessions().insert(shard, connected);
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

    /// The Prometheus text exposition of the proxy's counters and the
    /// shards' metrics.
    pub(crate) fn render(&self) -> String {
        let mut out = self.shard_metrics.render();
        let counter = |out: &mut String, name: &str, help: &str, value: u64| {
            text::header(out, name, MetricKind::Counter, help);
            text::sample(out, name, &[], as_f64(value));
        };
        counter(
            &mut out,
            "rda_proxy_gateway_published_total",
            "Gateway events the proxy stored in the broker.",
            self.published.load(Ordering::Relaxed),
        );
        counter(
            &mut out,
            "rda_proxy_gateway_publish_failures_total",
            "Publish round trips to the broker that failed and were retried.",
            self.failures.load(Ordering::Relaxed),
        );
        counter(
            &mut out,
            "rda_proxy_gateway_projection_failures_total",
            "Batches of events the proxy could not write to the cache projection in Redis.",
            self.projection_failures.load(Ordering::Relaxed),
        );
        let name = "rda_proxy_gateway_commands_total";
        text::header(
            &mut out,
            name,
            MetricKind::Counter,
            "Gateway commands from workers, by outcome: sent on the shard, failed, stale \
             (waited too long), rejected (did not decode).",
        );
        let commands = &self.commands;
        for (outcome, value) in [
            ("sent", &commands.sent),
            ("failed", &commands.failed),
            ("stale", &commands.stale),
            ("rejected", &commands.rejected),
        ] {
            text::sample(
                &mut out,
                name,
                &[("outcome", outcome)],
                as_f64(value.load(Ordering::Relaxed)),
            );
        }
        let name = metrics::PROXY_GATEWAY_AUTO_DEFER_TOTAL;
        let help = metrics::find(name).map_or("", |info| info.help);
        text::header(&mut out, name, MetricKind::Counter, help);
        let defer = &self.defer;
        for (outcome, value) in [
            ("sent", &defer.sent),
            ("failed", &defer.failed),
            ("read", &defer.read),
            ("answered", &defer.answered),
            ("late", &defer.late),
            ("skipped", &defer.skipped),
            ("dropped", &defer.dropped),
        ] {
            text::sample(
                &mut out,
                name,
                &[("outcome", outcome)],
                as_f64(value.load(Ordering::Relaxed)),
            );
        }
        let (total, connected) = {
            let sessions = self.sessions();
            let connected = sessions.values().filter(|connected| **connected).count();
            (sessions.len(), connected)
        };
        for (name, help, value) in [
            ("rda_proxy_gateway_shards", "Shards this proxy runs.", total),
            (
                "rda_proxy_gateway_shards_connected",
                "Shards of this proxy with a gateway session.",
                connected,
            ),
        ] {
            text::header(&mut out, name, MetricKind::Gauge, help);
            text::sample(
                &mut out,
                name,
                &[],
                as_f64(u64::try_from(value).unwrap_or(u64::MAX)),
            );
        }
        out
    }
}

#[allow(clippy::cast_precision_loss)]
fn as_f64(value: u64) -> f64 {
    value as f64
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
                    PartitionKey::Guild(guild.get()).partition(partitions) == partition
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
    fn call(&self, request: Request<Bytes>) -> BoxFuture<'_, Response<Bytes>> {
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

    async fn get(management: &GatewayManagement, path: &str) -> (StatusCode, String) {
        let request = Request::get(path).body(Bytes::new()).unwrap();
        let response = management.call(request).await;
        let status = response.status();
        (
            status,
            String::from_utf8(response.into_body().to_vec()).unwrap(),
        )
    }

    #[tokio::test]
    async fn ready_once_every_shard_has_a_session_until_stopping() {
        let stats = Arc::new(GatewayStats::default());
        let management = GatewayManagement::new(Arc::clone(&stats));
        assert_eq!(get(&management, "/healthz").await.0, StatusCode::OK);
        assert_eq!(
            get(&management, "/readyz").await.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "no shard yet"
        );
        stats.add_shard(0);
        stats.add_shard(1);
        stats.set_session(0, true);
        assert_eq!(
            get(&management, "/readyz").await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        stats.set_session(1, true);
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
        let management = GatewayManagement::new(Arc::clone(&stats));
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
        let management =
            GatewayManagement::new(Arc::new(GatewayStats::default())).snapshots(Snapshots {
                cache: Arc::new(Cache::new()),
                partitions: 4,
                secret: Some(ProxySecret::new("snapshot-secret").unwrap()),
                client_certificates: true,
            });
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
        let status = |request| async { management.call(request).await.status() };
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
        let partition = PartitionKey::Guild(81_384_788_765_712_384).partition(4);
        let management =
            GatewayManagement::new(Arc::new(GatewayStats::default())).snapshots(Snapshots {
                cache,
                partitions: 4,
                secret: Some(ProxySecret::new("snapshot-secret").unwrap()),
                client_certificates: false,
            });
        let path = format!("/snapshot/{partition}");
        let response = management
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
            management.call(authorized("/snapshot/4")).await.status(),
            StatusCode::NOT_FOUND,
            "partitions are 0..4"
        );
        let response = management.call(authorized(&path)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let restored = Cache::new();
        let report = restored
            .restore_partition(response.body(), partition, 4)
            .unwrap();
        assert_eq!(report.guilds, 1);
        assert_eq!(report.applied, Some(rda_cache::EventPosition::new(7, 1)));
        let other = (partition + 1) % 4;
        let response = management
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
        stats.add_shard(3);
        stats.set_session(3, true);
        stats.published.store(7, Ordering::Relaxed);
        stats.commands.sent.store(2, Ordering::Relaxed);
        let (status, body) = get(&GatewayManagement::new(stats), "/metrics").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("rda_proxy_gateway_published_total 7"),
            "{body}"
        );
        assert!(body.contains("rda_proxy_gateway_commands_total{outcome=\"sent\"} 2"));
        assert!(body.contains("rda_proxy_gateway_shards_connected 1"));
        assert!(body.contains("# TYPE rda_proxy_gateway_shards gauge\n"));
    }
}

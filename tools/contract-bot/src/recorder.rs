//! A transport that records every exchange: the route template, the status,
//! the rate limit bucket Discord named and the body of a successful answer.
//!
//! The REST client's public API returns typed values and keeps response
//! headers to itself, so the contract bot wraps the transport underneath
//! instead. Only the template is kept, never the real path, because paths
//! can contain tokens and IDs. The body is kept so the unknown-field scan
//! can read the JSON Discord sent; it never goes into a report.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_http::route::{Method, Route};
use rda_http::transport::{Transport, TransportError};
use serde::Serialize;

/// One request and its answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exchange {
    /// `GET /users/@me` style: the method and the route template, or the
    /// method and `(unrecognized)` when no operation matches the path.
    pub route: String,
    /// The HTTP status, or `None` when the transport failed.
    pub status: Option<u16>,
    /// The `X-RateLimit-Bucket` header, if Discord sent one.
    pub bucket: Option<String>,
    /// The response body of a 2xx answer with content; `None` otherwise.
    /// It can hold IDs and other data, so it is read by the unknown-field
    /// scan only and never written anywhere.
    pub body: Option<Bytes>,
}

/// What the recorder saw for one route template.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct BucketEntry {
    /// Every distinct bucket hash seen for the route (normally one).
    pub buckets: Vec<String>,
    /// How many requests went to the route.
    pub requests: u64,
}

/// A snapshot of the rate limit buckets per route template.
pub type BucketSnapshot = BTreeMap<String, BucketEntry>;

/// Wraps a transport and records each exchange.
pub struct Recorder {
    inner: Arc<dyn Transport>,
    log: Arc<Mutex<Vec<Exchange>>>,
}

impl std::fmt::Debug for Recorder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recorder").finish_non_exhaustive()
    }
}

/// The reading side of a [`Recorder`].
#[derive(Clone, Debug, Default)]
pub struct Records {
    log: Arc<Mutex<Vec<Exchange>>>,
}

impl Recorder {
    /// Records the exchanges of `inner`; read them with the returned
    /// [`Records`].
    pub fn new(inner: Arc<dyn Transport>) -> (Self, Records) {
        let log = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                inner,
                log: Arc::clone(&log),
            },
            Records { log },
        )
    }
}

impl Records {
    /// Takes the exchanges recorded since the last call.
    pub fn drain(&self) -> Vec<Exchange> {
        std::mem::take(&mut *self.log.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// Adds `exchanges` to `snapshot`.
pub fn add_to_snapshot(snapshot: &mut BucketSnapshot, exchanges: &[Exchange]) {
    for exchange in exchanges {
        let entry = snapshot.entry(exchange.route.clone()).or_default();
        entry.requests += 1;
        if let Some(bucket) = &exchange.bucket
            && !entry.buckets.contains(bucket)
        {
            entry.buckets.push(bucket.clone());
        }
    }
}

/// The routes whose bucket set differs between two snapshots: merges and
/// splits show up as a changed hash. Routes seen in only one snapshot, or
/// without any bucket header, are not compared.
pub fn bucket_changes(before: &BucketSnapshot, after: &BucketSnapshot) -> Vec<String> {
    let mut changes = Vec::new();
    for (route, entry) in after {
        if let Some(old) = before.get(route)
            && !old.buckets.is_empty()
            && !entry.buckets.is_empty()
            && old.buckets != entry.buckets
        {
            changes.push(format!(
                "{route}: bucket {} became {}",
                old.buckets.join(", "),
                entry.buckets.join(", ")
            ));
        }
    }
    changes
}

/// The path below the API root: a leading `/api` and `/v<N>` are removed.
fn api_path(path: &str) -> &str {
    let path = path.strip_prefix("/api").unwrap_or(path);
    if let Some(rest) = path.strip_prefix("/v") {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0 {
            return &rest[digits..];
        }
    }
    path
}

/// The method and template of a request.
fn describe(request: &http::Request<Bytes>) -> String {
    let method = match *request.method() {
        http::Method::GET => Method::Get,
        http::Method::POST => Method::Post,
        http::Method::PUT => Method::Put,
        http::Method::PATCH => Method::Patch,
        http::Method::DELETE => Method::Delete,
        _ => return format!("{} (unrecognized)", request.method()),
    };
    match Route::recognize(method, api_path(request.uri().path())) {
        Some(route) => format!("{method} {}", route.template()),
        None => format!("{method} (unrecognized)"),
    }
}

impl Transport for Recorder {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        let route = describe(&request);
        let sent = self.inner.send(request);
        let log = Arc::clone(&self.log);
        Box::pin(async move {
            let result = sent.await;
            let (status, bucket, body) = match &result {
                Ok(response) => (
                    Some(response.status().as_u16()),
                    // discord: developers/topics/rate-limits.mdx, "Header
                    // Format": X-RateLimit-Bucket names the shared limit.
                    response
                        .headers()
                        .get("x-ratelimit-bucket")
                        .and_then(|value| value.to_str().ok())
                        .map(|value| value.trim().to_owned()),
                    // A clone of `Bytes` shares the buffer; nothing is copied.
                    (response.status().is_success() && !response.body().is_empty())
                        .then(|| response.body().clone()),
                ),
                Err(_) => (None, None, None),
            };
            log.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(Exchange {
                    route,
                    status,
                    bucket,
                    body,
                });
            result
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_paths_lose_the_prefix() {
        assert_eq!(api_path("/api/v10/users/@me"), "/users/@me");
        assert_eq!(api_path("/users/@me"), "/users/@me");
        assert_eq!(api_path("/api/voice"), "/voice");
    }

    #[test]
    fn requests_are_described_by_template() {
        let request = http::Request::builder()
            .method("DELETE")
            .uri("https://discord.com/api/v10/channels/7/messages/9")
            .body(Bytes::new())
            .unwrap();
        assert_eq!(
            describe(&request),
            "DELETE /channels/{channel_id}/messages/{message_id}"
        );
    }

    fn exchange(route: &str, bucket: Option<&str>) -> Exchange {
        Exchange {
            route: route.to_owned(),
            status: Some(200),
            bucket: bucket.map(str::to_owned),
            body: None,
        }
    }

    #[test]
    fn snapshots_collect_buckets_and_find_changes() {
        let mut before = BucketSnapshot::new();
        add_to_snapshot(
            &mut before,
            &[
                exchange("GET /a", Some("x")),
                exchange("GET /a", Some("x")),
                exchange("GET /b", None),
            ],
        );
        assert_eq!(before["GET /a"].requests, 2);
        assert_eq!(before["GET /a"].buckets, ["x"]);
        assert!(before["GET /b"].buckets.is_empty());

        let mut after = BucketSnapshot::new();
        add_to_snapshot(
            &mut after,
            &[exchange("GET /a", Some("y")), exchange("GET /b", Some("z"))],
        );
        assert_eq!(
            bucket_changes(&before, &after),
            ["GET /a: bucket x became y"]
        );
        assert!(bucket_changes(&before, &before).is_empty());
    }
}

//! The crash-loop marker requests of `rda fatal`.
//!
//! When a run stops with an error its owner must fix, a client with a
//! store records a marker that makes the next start with the same token
//! and settings wait (see `ClientBuilder::store`). Once the cause is
//! fixed, `rda fatal clear` deletes the marker so the next start connects
//! at once, and `rda fatal status` shows it. Like `rda jobs`, the tool
//! cannot open the bot's store itself, so it runs the bot's binary with
//! [`FATAL_REQUEST_ENV`] naming a request file and [`FATAL_RESPONSE_ENV`]
//! naming the file to answer in; [`Client::run`] and its variants answer
//! through the client's store and return without connecting to Discord.
//!
//! The request is a JSON object whose values are all strings:
//!
//! | key | meaning |
//! |---|---|
//! | `format` | `"1"` |
//! | `op` | `status` or `clear` |
//!
//! The response is `{"format": 1, "ok": true, "result": ...}` or
//! `{"format": 1, "ok": false, "error": "..."}`. The result of `status` is
//! `{"marker": null}` or a marker: `count`, `recorded_at` (Unix
//! milliseconds, store time), `reason`, `same_settings` (whether it was
//! written with this client's intents and shard range) and
//! `remaining_secs` (how long a start with these settings still waits).
//! The result of `clear` is `{"cleared": true|false}`, whether there was a
//! marker.

use std::path::Path;

use rda_gateway::persist::fatal::FatalMarkers;

use super::Client;
use super::jobs_tool::{Json, read_request, render};
use crate::error::{Error, Result};

/// The environment variable naming the request file of `rda fatal`.
pub(crate) const FATAL_REQUEST_ENV: &str = "RDA_FATAL_REQUEST";

/// The environment variable naming the file the answer is written to.
pub(crate) const FATAL_RESPONSE_ENV: &str = "RDA_FATAL_RESPONSE";

/// Answers the request named by [`FATAL_REQUEST_ENV`], if it is set.
/// Returns `None` when it is not, so the caller runs as usual.
pub(crate) async fn answer_if_requested(client: &Client) -> Option<Result> {
    let request = std::env::var_os(FATAL_REQUEST_ENV)?;
    let Some(response) = std::env::var_os(FATAL_RESPONSE_ENV) else {
        return Some(Err(Error::internal(format!(
            "{FATAL_REQUEST_ENV} is set but {FATAL_RESPONSE_ENV} is not; \
             set both, or neither to run the bot"
        ))));
    };
    let store = client
        .inner
        .router
        .states()
        .get::<crate::store::Store>()
        .ok();
    let outcome = match (read_request(Path::new(&request)), store) {
        (Ok(request), Some(store)) => {
            let markers = super::fatal_markers_in(&client.inner, &store);
            answer(&markers, request.get("op").map(String::as_str)).await
        }
        (Ok(_), None) => Err("the bot has no store: its client builder does not call \
             `store(..)`, so it keeps no fatal error marker"
            .to_owned()),
        (Err(error), _) => Err(error),
    };
    Some(
        std::fs::write(&response, render(outcome))
            .map_err(|error| {
                Error::internal(format!(
                    "cannot write the fatal marker response to {} ({FATAL_RESPONSE_ENV}): {error}",
                    Path::new(&response).display()
                ))
            })
            .inspect(|()| tracing::info!("answered a fatal marker request; not connecting")),
    )
}

/// Runs one request against `markers`.
async fn answer(markers: &FatalMarkers, op: Option<&str>) -> std::result::Result<Json, String> {
    let store_error = |error: rda_store::StoreError| format!("the store failed: {error}");
    match op.ok_or("the request has no `op`")? {
        "status" => {
            let marker = markers.status().await.map_err(store_error)?;
            let marker = marker.map_or(Json::Null, |status| {
                Json::object([
                    ("count", Json::Int(status.count.into())),
                    (
                        "recorded_at",
                        Json::Int(status.recorded_at.as_unix_millis().into()),
                    ),
                    ("reason", Json::Str(status.reason)),
                    ("same_settings", Json::Bool(status.same_settings)),
                    (
                        "remaining_secs",
                        Json::Int(status.remaining.as_secs().into()),
                    ),
                ])
            });
            Ok(Json::object([("marker", marker)]))
        }
        "clear" => {
            let cleared = markers.remove().await.map_err(store_error)?;
            if cleared {
                tracing::info!("deleted the fatal error marker; the next start connects at once");
            }
            Ok(Json::object([("cleared", Json::Bool(cleared))]))
        }
        other => Err(format!("unknown op `{other}`; use status or clear")),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use rda_base::time::Wall;
    use rda_model::gateway::Intents;
    use rda_model::secret::Token;
    use rda_rt::test::TestClock;
    use rda_store::Memory;

    use super::*;

    fn text(json: &Json) -> String {
        let mut out = String::new();
        json.write(&mut out);
        out
    }

    #[tokio::test(start_paused = true)]
    async fn status_shows_the_marker_and_clear_deletes_it() {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let kv = Arc::new(Memory::new(Arc::new(clock.clone())));
        let markers = FatalMarkers::new(kv, &Token::new("abc.def").unwrap(), Intents::GUILDS);
        assert_eq!(
            text(&answer(&markers, Some("status")).await.unwrap()),
            r#"{"marker":null}"#
        );
        markers.record("the bot token is \"invalid\"").await;
        clock.advance(Duration::from_secs(15)).await;
        assert_eq!(
            text(&answer(&markers, Some("status")).await.unwrap()),
            r#"{"marker":{"count":1,"recorded_at":1700000000000,"reason":"the bot token is \"invalid\"","same_settings":true,"remaining_secs":45}}"#
        );
        assert_eq!(
            text(&answer(&markers, Some("clear")).await.unwrap()),
            r#"{"cleared":true}"#
        );
        assert_eq!(
            text(&answer(&markers, Some("clear")).await.unwrap()),
            r#"{"cleared":false}"#
        );
        assert!(
            answer(&markers, Some("reset"))
                .await
                .unwrap_err()
                .contains("unknown op")
        );
        assert!(
            answer(&markers, None)
                .await
                .unwrap_err()
                .contains("no `op`")
        );
    }
}

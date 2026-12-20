//! The shard generation requests of `rda reshard`.
//!
//! Processes running shard ranges on a shared store reshard together
//! through the shard generation record in that store (see
//! `ClientBuilder::auto_reshard`). They ask for the next generation
//! themselves when Discord closes a shard with 4011; `rda reshard request`
//! asks for it by hand, ahead of that (for example before a launch that
//! will add many guilds). Like `rda jobs`, the tool cannot open the bot's
//! store itself, so it runs the bot's binary with [`RESHARD_REQUEST_ENV`]
//! naming a request file and [`RESHARD_RESPONSE_ENV`] naming the file to
//! answer in; [`Client::run`] and its variants answer through the
//! client's store and return without connecting to Discord.
//!
//! The request is a JSON object whose values are all strings:
//!
//! | key | meaning |
//! |---|---|
//! | `format` | `"1"` |
//! | `op` | `status` or `request` |
//! | `shards` | the shard count of the next generation (`request`) |
//!
//! Until a first reshard, no record is stored: generation 0 then runs the
//! shard count of the bot's own shard range (`ClientBuilder::shards`).
//!
//! The response is `{"format": 1, "ok": true, "result": ...}` or
//! `{"format": 1, "ok": false, "error": "..."}`. The result is the record:
//! `generation`, `total` and `next` (`null`, or the prepared generation's
//! `generation`, `total`, `requested_at` and `deadline` in Unix
//! milliseconds, and `ready_shards`), and for `request` whether the request
//! was written (`requested`).

use std::path::Path;

use rda_gateway::persist::generation::preparation_lead;
use rda_store::generation::{GenerationRecord, GenerationStore};

use super::Client;
use super::jobs_tool::{Json, read_request, render};
use crate::error::{Error, Result};

/// The environment variable naming the request file of `rda reshard`.
pub(crate) const RESHARD_REQUEST_ENV: &str = "RDA_RESHARD_REQUEST";

/// The environment variable naming the file the answer is written to.
pub(crate) const RESHARD_RESPONSE_ENV: &str = "RDA_RESHARD_RESPONSE";

/// Answers the request named by [`RESHARD_REQUEST_ENV`], if it is set.
/// Returns `None` when it is not, so the caller runs as usual.
pub(crate) async fn answer_if_requested(client: &Client) -> Option<Result> {
    let request = std::env::var_os(RESHARD_REQUEST_ENV)?;
    let Some(response) = std::env::var_os(RESHARD_RESPONSE_ENV) else {
        return Some(Err(Error::internal(format!(
            "{RESHARD_REQUEST_ENV} is set but {RESHARD_RESPONSE_ENV} is not; \
             set both, or neither to run the bot"
        ))));
    };
    let store = client
        .inner
        .router
        .states()
        .get::<crate::store::Store>()
        .ok();
    let initial = client.inner.shard_range.map(|range| range.total());
    let outcome = match read_request(Path::new(&request)) {
        Ok(request) => match (store, initial) {
            (_, None) => Err("the bot runs no shard range (`shards(..)` on its client \
                 builder): only processes running shard ranges reshard together"
                .to_owned()),
            (Some(store), Some(initial)) if store.is_shared() => {
                let generations = GenerationStore::new(std::sync::Arc::clone(store.kv()));
                answer(
                    &generations,
                    initial,
                    request.get("op").map(String::as_str),
                    request.get("shards").map(String::as_str),
                )
                .await
            }
            (Some(_), Some(_)) => Err(
                "the bot's store is not shared between processes (a memory store); \
                 shard generations need a shared store such as Redis or Postgres"
                    .to_owned(),
            ),
            (None, Some(_)) => {
                Err("the bot has no store: its client builder does not call `store(..)`".into())
            }
        },
        Err(error) => Err(error),
    };
    Some(
        std::fs::write(&response, render(outcome))
            .map_err(|error| {
                Error::internal(format!(
                    "cannot write the reshard response to {} ({RESHARD_RESPONSE_ENV}): {error}",
                    Path::new(&response).display()
                ))
            })
            .inspect(|()| tracing::info!("answered a reshard request; not connecting")),
    )
}

/// Runs one request against `store`; generation 0 has `initial` shards.
async fn answer(
    store: &GenerationStore,
    initial: u32,
    op: Option<&str>,
    shards: Option<&str>,
) -> std::result::Result<Json, String> {
    let shards = shards
        .map(|shards| {
            shards
                .parse::<u32>()
                .ok()
                .filter(|&shards| shards > 0)
                .ok_or_else(|| format!("`shards` is not a positive shard count: {shards}"))
        })
        .transpose()?;
    let store_error = |error: rda_store::StoreError| format!("the store failed: {error}");
    match op.ok_or("the request has no `op`")? {
        "status" => {
            let record = store.load(initial).await.map_err(store_error)?;
            Ok(record_json(&record, None))
        }
        "request" => {
            let total = shards.ok_or("`request` needs `shards`, the new shard count")?;
            let seen = store.load(initial).await.map_err(store_error)?;
            if let Some(next) = &seen.next {
                return Err(format!(
                    "generation {} ({} shards) is being prepared already; wait until it is \
                     cut over or given up",
                    next.generation, next.total
                ));
            }
            if seen.total == total {
                return Err(format!(
                    "generation {} runs {total} shards already",
                    seen.generation
                ));
            }
            // The processes' own requests know the bot's identify
            // concurrency; without it, the longest lead (one identify at a
            // time) leaves every bot enough time.
            let lead = preparation_lead(total, 1);
            let change = store
                .request(&seen, total, lead)
                .await
                .map_err(store_error)?;
            Ok(record_json(&change.record, Some(change.changed)))
        }
        other => Err(format!("unknown op `{other}`; use status or request")),
    }
}

/// The JSON of `record`, with `requested` when given.
fn record_json(record: &GenerationRecord, requested: Option<bool>) -> Json {
    let next = record.next.as_ref().map_or(Json::Null, |next| {
        Json::object([
            ("generation", Json::Int(next.generation.into())),
            ("total", Json::Int(next.total.into())),
            (
                "requested_at",
                Json::Int(next.requested_at.as_unix_millis().into()),
            ),
            ("deadline", Json::Int(next.deadline.as_unix_millis().into())),
            ("ready_shards", Json::Int(next.ready_shards().into())),
        ])
    });
    let mut fields = vec![
        ("generation", Json::Int(record.generation.into())),
        ("total", Json::Int(record.total.into())),
        ("next", next),
    ];
    if let Some(requested) = requested {
        fields.push(("requested", Json::Bool(requested)));
    }
    Json::object(fields)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rda_base::time::Wall;
    use rda_rt::test::TestClock;
    use rda_store::Memory;

    use super::*;

    fn store() -> GenerationStore {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        GenerationStore::new(Arc::new(Memory::new(Arc::new(clock))))
    }

    fn text(json: &Json) -> String {
        let mut out = String::new();
        json.write(&mut out);
        out
    }

    #[tokio::test]
    async fn a_request_prepares_the_next_generation_once() {
        let store = store();
        let status = answer(&store, 2, Some("status"), None).await.unwrap();
        assert_eq!(text(&status), r#"{"generation":0,"total":2,"next":null}"#);
        let requested = text(&answer(&store, 2, Some("request"), Some("4")).await.unwrap());
        assert!(
            requested.starts_with(r#"{"generation":0,"total":2,"next":{"generation":1,"total":4,"#),
            "{requested}"
        );
        assert!(requested.ends_with(r#""ready_shards":0},"requested":true}"#));
        let again = answer(&store, 2, Some("request"), Some("6"))
            .await
            .unwrap_err();
        assert!(
            again.contains("generation 1 (4 shards) is being prepared"),
            "{again}"
        );
    }

    #[tokio::test]
    async fn bad_requests_are_explained() {
        let store = store();
        let same = answer(&store, 2, Some("request"), Some("2"))
            .await
            .unwrap_err();
        assert_eq!(same, "generation 0 runs 2 shards already");
        assert!(
            answer(&store, 2, Some("request"), None)
                .await
                .unwrap_err()
                .contains("needs `shards`")
        );
        assert!(
            answer(&store, 2, Some("request"), Some("0"))
                .await
                .unwrap_err()
                .contains("positive")
        );
        assert!(
            answer(&store, 2, Some("grow"), None)
                .await
                .unwrap_err()
                .contains("unknown op")
        );
        assert!(
            answer(&store, 2, None, None)
                .await
                .unwrap_err()
                .contains("no `op`")
        );
    }
}

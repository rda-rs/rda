//! The shard generation requests of `rda reshard`.
//!
//! Processes running shard ranges on a shared store reshard together
//! through the shard generation record in that store (see
//! `Sharding::without_resharding`). They ask for the next generation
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
//! | `force` | `"1"` to request without the session start check (`request`) |
//!
//! Every shard of the new generation identifies, so a `request` first reads
//! the bot's shared session start count (`SessionStartLedger`, which the
//! processes keep current from `GET /gateway/bot`) and refuses when the
//! remaining starts do not cover the new shard count plus the reserve (the
//! client's `session_start_reserve`, else `max(5, 2% of the new count)`),
//! or when no count is known. `force` or the client's
//! `allow_mass_identify` skips the check.
//!
//! Until a first reshard, no record is stored: generation 0 then runs the
//! shard count of the bot's own shard range (`Sharding::range`).
//!
//! The response is `{"format": 1, "ok": true, "result": ...}` or
//! `{"format": 1, "ok": false, "error": "..."}`. The result is the record:
//! `generation`, `total` and `next` (`null`, or the prepared generation's
//! `generation`, `total`, `requested_at` and `deadline` in Unix
//! milliseconds, and `ready_shards`), and for `request` whether the request
//! was written (`requested`).

use std::path::Path;

use rda_gateway::persist::generation::preparation_lead;
use rda_gateway::shard::identify::{default_reserve, describe_wait};
use rda_store::generation::{GenerationRecord, GenerationStore};
use rda_store::identify::SessionStartLedger;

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
                let starts = (request.get("force").map(String::as_str) != Some("1")
                    && !client.inner.settings.sharding.allow_mass_identify)
                    .then(|| StartCheck {
                        ledger: SessionStartLedger::new(std::sync::Arc::clone(store.kv())),
                        reserve: client.inner.settings.sharding.session_start_reserve,
                    });
                answer(
                    &generations,
                    initial,
                    request.get("op").map(String::as_str),
                    request.get("shards").map(String::as_str),
                    starts.as_ref(),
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

/// The session start check of a `request`.
struct StartCheck {
    /// The bot's shared session start count.
    ledger: SessionStartLedger,
    /// The client's configured reserve, if any.
    reserve: Option<u32>,
}

impl StartCheck {
    /// Whether `total` new shards may identify.
    ///
    /// # Errors
    ///
    /// Why not, saying how to go ahead anyway.
    async fn allows(&self, total: u32) -> std::result::Result<(), String> {
        let count = self
            .ledger
            .load()
            .await
            .map_err(|error| format!("cannot read the shared session start count: {error}"))?;
        let Some(count) = count else {
            return Err(format!(
                "the bot's shared session start count is unknown (no process has read Discord's \
                 limit since it last reset), so the {total} identifies of the new shards cannot \
                 be checked; start a process of the bot first, or pass --force"
            ));
        };
        // discord: discord-api-docs developers/events/gateway.mdx,
        // "Session Start Limit Object": every new shard identifies and uses
        // one of the `remaining` starts.
        let reserve = self.reserve.unwrap_or_else(|| default_reserve(total));
        let needed = total.saturating_add(reserve);
        if count.remaining >= needed {
            return Ok(());
        }
        Err(format!(
            "{total} new shards would each use a session start, and {} of {} are left (the limit \
             resets in {}); with the reserve of {reserve} for single shards that is not enough. \
             Wait until it resets, or pass --force",
            count.remaining,
            count.total,
            describe_wait(count.reset_after)
        ))
    }
}

/// Runs one request against `store`; generation 0 has `initial` shards.
/// A `request` first passes `starts`, when given.
async fn answer(
    store: &GenerationStore,
    initial: u32,
    op: Option<&str>,
    shards: Option<&str>,
    starts: Option<&StartCheck>,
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
            if let Some(starts) = starts {
                starts.allows(total).await?;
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
    use std::time::Duration;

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
        let status = answer(&store, 2, Some("status"), None, None).await.unwrap();
        assert_eq!(text(&status), r#"{"generation":0,"total":2,"next":null}"#);
        let requested = text(
            &answer(&store, 2, Some("request"), Some("4"), None)
                .await
                .unwrap(),
        );
        assert!(
            requested.starts_with(r#"{"generation":0,"total":2,"next":{"generation":1,"total":4,"#),
            "{requested}"
        );
        assert!(requested.ends_with(r#""ready_shards":0},"requested":true}"#));
        let again = answer(&store, 2, Some("request"), Some("6"), None)
            .await
            .unwrap_err();
        assert!(
            again.contains("generation 1 (4 shards) is being prepared"),
            "{again}"
        );
    }

    #[tokio::test]
    async fn a_request_needs_enough_session_starts() {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let kv: Arc<Memory> = Arc::new(Memory::new(Arc::new(clock)));
        let store = GenerationStore::new(Arc::clone(&kv) as Arc<dyn rda_store::kv::Kv>);
        let check = |reserve| StartCheck {
            ledger: SessionStartLedger::new(Arc::clone(&kv) as Arc<dyn rda_store::kv::Kv>),
            reserve,
        };
        let default = check(None);
        let smaller = check(Some(4));

        let unknown = answer(&store, 2, Some("request"), Some("8"), Some(&default))
            .await
            .unwrap_err();
        assert!(unknown.contains("count is unknown"), "{unknown}");
        assert!(unknown.contains("--force"), "{unknown}");

        // 8 new shards plus the default reserve of 5 need 13 starts.
        default
            .ledger
            .record(12, 1000, Duration::from_secs(2 * 3600))
            .await
            .unwrap();
        let short = answer(&store, 2, Some("request"), Some("8"), Some(&default))
            .await
            .unwrap_err();
        assert!(
            short.contains("8 new shards") && short.contains("12 of 1000 are left"),
            "{short}"
        );
        assert!(
            short.contains("resets in 2 h") && short.contains("--force"),
            "{short}"
        );
        // A smaller configured reserve fits.
        let fits = answer(&store, 2, Some("request"), Some("8"), Some(&smaller))
            .await
            .unwrap();
        let fits = text(&fits);
        assert!(fits.ends_with(r#""requested":true}"#), "{fits}");
    }

    #[tokio::test]
    async fn bad_requests_are_explained() {
        let store = store();
        let same = answer(&store, 2, Some("request"), Some("2"), None)
            .await
            .unwrap_err();
        assert_eq!(same, "generation 0 runs 2 shards already");
        assert!(
            answer(&store, 2, Some("request"), None, None)
                .await
                .unwrap_err()
                .contains("needs `shards`")
        );
        assert!(
            answer(&store, 2, Some("request"), Some("0"), None)
                .await
                .unwrap_err()
                .contains("positive")
        );
        assert!(
            answer(&store, 2, Some("grow"), None, None)
                .await
                .unwrap_err()
                .contains("unknown op")
        );
        assert!(
            answer(&store, 2, None, None, None)
                .await
                .unwrap_err()
                .contains("no `op`")
        );
    }
}

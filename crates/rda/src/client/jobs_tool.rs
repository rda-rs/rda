//! The job management requests of `rda jobs`.
//!
//! The command-line tool cannot open the bot's store itself: the store's
//! backend, address, key prefix or schema, the bot's queues and the saved
//! job format are all part of the bot's own code. So the tool runs the
//! bot's binary with [`JOBS_REQUEST_ENV`] naming a request file and
//! [`JOBS_RESPONSE_ENV`] naming the file to answer in. [`Client::run`]
//! and its variants then answer the request through the client's
//! [`Jobs`] and return without connecting to Discord.
//!
//! The request is a JSON object whose values are all strings:
//!
//! | key | meaning |
//! |---|---|
//! | `format` | `"1"` |
//! | `op` | `stats`, `list`, `dead`, `inspect`, `retry`, `retry_all`, `cancel`, `delete`, `purge` |
//! | `queue`, `name` | filters of `stats` (`queue` only), `list` and `dead`; `name` also of `retry_all` |
//! | `state` | `scheduled`, `due` or `running` (`list`) |
//! | `after`, `limit` | paging of `list` and `dead` |
//! | `id` | the job of `inspect`, `retry`, `cancel` and `delete` |
//! | `older_than_secs` | the age of the dead jobs `purge` deletes |
//! | `died_within_secs` | `retry_all` puts back only the dead jobs that died this recently |
//! | `from_start` | `"1"` makes `retry` forget the job's checkpoint |
//! | `shards` | the bot's shard count, for shard-affine queues |
//!
//! The response is `{"format": 1, "ok": true, "result": ...}` or
//! `{"format": 1, "ok": false, "error": "..."}`. Times are Unix
//! milliseconds; payloads and checkpoints are their JSON text.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

use rda_model::timestamp::Timestamp;
use rda_store::queue::AttemptError;

use super::Client;
use crate::context::timestamp;
use crate::error::{Error, Result};
use crate::jobs::{
    DeadJob, Enqueued, JobFilter, JobId, JobPage, JobState, JobStats, Jobs, QueuedJob,
};

/// The environment variable naming the request file of `rda jobs`.
pub(crate) const JOBS_REQUEST_ENV: &str = "RDA_JOBS_REQUEST";

/// The environment variable naming the file the answer is written to.
pub(crate) const JOBS_RESPONSE_ENV: &str = "RDA_JOBS_RESPONSE";

/// The version of the request and response format.
const FORMAT: u32 = 1;

/// Answers the request named by [`JOBS_REQUEST_ENV`], if it is set.
/// Returns `None` when it is not, so the caller runs as usual.
pub(crate) async fn answer_if_requested(client: &Client) -> Option<Result> {
    let request = std::env::var_os(JOBS_REQUEST_ENV)?;
    let Some(response) = std::env::var_os(JOBS_RESPONSE_ENV) else {
        return Some(Err(Error::internal(format!(
            "{JOBS_REQUEST_ENV} is set but {JOBS_RESPONSE_ENV} is not; \
             set both, or neither to run the bot"
        ))));
    };
    let jobs = client.inner.router.states().get::<Jobs>().ok();
    let outcome = match read_request(Path::new(&request)) {
        Ok(request) => match jobs {
            Some(jobs) => answer(&jobs, &request).await,
            None => Err("the bot has no jobs: its client builder does not call `jobs(..)`".into()),
        },
        Err(error) => Err(error),
    };
    let text = render(outcome);
    Some(
        std::fs::write(&response, text)
            .map_err(|error| {
                Error::internal(format!(
                    "cannot write the jobs response to {} ({JOBS_RESPONSE_ENV}): {error}",
                    Path::new(&response).display()
                ))
            })
            .inspect(|()| tracing::info!("answered a jobs request; not connecting")),
    )
}

/// Reads and parses the request file.
pub(super) fn read_request(path: &Path) -> std::result::Result<BTreeMap<String, String>, String> {
    let mut bytes = std::fs::read(path)
        .map_err(|error| format!("cannot read the request {}: {error}", path.display()))?;
    let request: BTreeMap<String, String> = rda_model::json::from_slice(&mut bytes)
        .map_err(|error| format!("the request is not a JSON object of strings: {error}"))?;
    match request.get("format").map(String::as_str) {
        Some("1") => Ok(request),
        Some(other) => Err(format!(
            "the request has format {other}, this bot reads format {FORMAT}; \
             use the rda tool of the bot's RDA version"
        )),
        None => Err("the request has no `format`".to_owned()),
    }
}

/// The response text for `outcome`.
pub(super) fn render(outcome: std::result::Result<Json, String>) -> String {
    let mut fields = vec![("format", Json::Int(FORMAT.into()))];
    match outcome {
        Ok(result) => fields.extend([("ok", Json::Bool(true)), ("result", result)]),
        Err(error) => fields.extend([("ok", Json::Bool(false)), ("error", Json::Str(error))]),
    }
    let mut out = String::new();
    Json::object(fields).write(&mut out);
    out.push('\n');
    out
}

/// Runs one request against `jobs`.
async fn answer(
    jobs: &Jobs,
    request: &BTreeMap<String, String>,
) -> std::result::Result<Json, String> {
    let get = |key: &str| request.get(key).map(String::as_str);
    if let Some(shards) = get("shards") {
        let shards = shards
            .parse()
            .map_err(|_| format!("`shards` is not a number: {shards}"))?;
        if jobs.shard_total() == 0 {
            jobs.set_shard_total(shards);
            if jobs.is_shard_affine()
                && let Err(error) = jobs.recall_shard_parts().await
            {
                tracing::warn!(%error, "could not read the highest shard count; jobs of former shards are not shown");
            }
        }
    }
    if let Err(error) = jobs.recall_queues(false).await {
        tracing::warn!(%error, "could not read the names of former queues; their jobs are not shown");
    }
    let id = || -> std::result::Result<JobId, String> {
        let id = get("id").ok_or("the request needs an `id`")?;
        id.parse()
            .map(JobId)
            .map_err(|_| format!("`id` is not a job ID: {id}"))
    };
    let store_error = |error: Error| error.to_string();
    let op = get("op").ok_or("the request has no `op`")?;
    Ok(match op {
        "stats" => stats(jobs, get("queue")).await.map_err(store_error)?,
        "list" => {
            let page = jobs.list(&filter(request)?).await.map_err(store_error)?;
            page_json(page, queued_json)
        }
        "dead" => {
            let page = jobs.list_dead(&filter(request)?).await;
            page_json(page.map_err(store_error)?, dead_json)
        }
        "inspect" => {
            let id = id()?;
            // Pages are ordered by ID, so the first job after `id - 1` is
            // the job itself if it exists.
            let probe = JobFilter::new().limit(1);
            let probe = match id.0.checked_sub(1) {
                Some(before) => probe.after(JobId(before)),
                None => probe,
            };
            let queued = jobs.list(&probe).await.map_err(store_error)?;
            let dead = jobs.list_dead(&probe).await.map_err(store_error)?;
            let queued = queued.items.into_iter().find(|job| job.id == id);
            let dead = dead.items.into_iter().find(|job| job.id == id);
            Json::object([
                ("job", queued.map_or(Json::Null, queued_json)),
                ("dead", dead.map_or(Json::Null, dead_json)),
            ])
        }
        "retry" => match match get("from_start") {
            Some("1") => jobs.restart_dead(id()?).await,
            _ => jobs.retry_dead(id()?).await,
        }
        .map_err(store_error)?
        {
            Some(Enqueued::Existing(other)) => Json::object([
                ("retried", Json::Bool(false)),
                ("held_by", Json::Int(other.0.into())),
            ]),
            Some(_) => Json::object([("retried", Json::Bool(true))]),
            None => Json::object([("retried", Json::Bool(false))]),
        },
        "retry_all" => {
            // Only the jobs that died within this many seconds, if given.
            let mut filter = JobFilter::new();
            if let Some(age) = get("died_within_secs") {
                let age = age
                    .parse()
                    .map_err(|_| format!("`died_within_secs` is not a number: {age}"))?;
                let since = jobs.store_now().saturating_sub(Duration::from_secs(age));
                filter = filter.died_since(timestamp(since));
            }
            if let Some(name) = get("name") {
                filter = filter.name(name);
            }
            let count = jobs.retry_all_dead(&filter).await.map_err(store_error)?;
            Json::object([("retried", Json::Int(count.into()))])
        }
        "cancel" => {
            let cancelled = jobs.cancel(id()?).await.map_err(store_error)?;
            Json::object([("cancelled", Json::Bool(cancelled))])
        }
        "delete" => {
            let deleted = jobs.delete_dead(id()?).await.map_err(store_error)?;
            Json::object([("deleted", Json::Bool(deleted))])
        }
        "purge" => {
            let age = get("older_than_secs").ok_or("`purge` needs `older_than_secs`")?;
            let age = age
                .parse()
                .map_err(|_| format!("`older_than_secs` is not a number: {age}"))?;
            let purged = jobs
                .purge_dead(Duration::from_secs(age))
                .await
                .map_err(store_error)?;
            Json::object([("purged", Json::Int(purged.into()))])
        }
        other => return Err(format!("unknown jobs operation `{other}`")),
    })
}

/// The [`JobFilter`] of a `list` or `dead` request.
fn filter(request: &BTreeMap<String, String>) -> std::result::Result<JobFilter, String> {
    let mut filter = JobFilter::new();
    if let Some(queue) = request.get("queue") {
        filter = filter.queue(queue.clone());
    }
    if let Some(name) = request.get("name") {
        filter = filter.name(name.clone());
    }
    if let Some(state) = request.get("state") {
        filter = filter.state(match state.as_str() {
            "scheduled" => JobState::Scheduled,
            "due" => JobState::Due,
            "running" => JobState::Running,
            other => {
                return Err(format!(
                    "unknown job state `{other}`; use scheduled, due or running"
                ));
            }
        });
    }
    if let Some(after) = request.get("after") {
        let after = after
            .parse()
            .map_err(|_| format!("`after` is not a job ID: {after}"))?;
        filter = filter.after(JobId(after));
    }
    if let Some(limit) = request.get("limit") {
        let limit = limit
            .parse()
            .map_err(|_| format!("`limit` is not a number: {limit}"))?;
        filter = filter.limit(limit);
    }
    Ok(filter)
}

/// The counts of every queue (or of `only`), and their sum.
async fn stats(jobs: &Jobs, only: Option<&str>) -> Result<Json> {
    let retired = jobs.retired_queues();
    let names: Vec<&str> = match only {
        Some(queue) => vec![queue],
        None => jobs
            .queue_names()
            .into_iter()
            .chain(retired.iter().map(String::as_str))
            .collect(),
    };
    let mut queues = Vec::new();
    for name in names {
        let stats = jobs.queue_stats(name).await?;
        queues.push(stats_json(Some(name), &stats));
    }
    let total = match only {
        Some(_) => Json::Null,
        None => stats_json(None, &jobs.stats().await?),
    };
    Ok(Json::object([
        ("queues", Json::Array(queues)),
        ("total", total),
        ("shard_affine", Json::Bool(jobs.is_shard_affine())),
        ("shards", Json::Int(jobs.shard_total().into())),
    ]))
}

fn stats_json(queue: Option<&str>, stats: &JobStats) -> Json {
    let mut fields = Vec::new();
    if let Some(queue) = queue {
        fields.push(("queue", Json::Str(queue.to_owned())));
    }
    fields.extend([
        ("scheduled", Json::Int(stats.scheduled.into())),
        ("due", Json::Int(stats.due.into())),
        ("running", Json::Int(stats.running.into())),
        ("dead", Json::Int(stats.dead.into())),
        (
            "oldest_due_lag_ms",
            stats.oldest_due_lag.map_or(Json::Null, |lag| {
                Json::Int(i128::try_from(lag.as_millis()).unwrap_or(i128::MAX))
            }),
        ),
    ]);
    Json::object(fields)
}

fn page_json<T>(page: JobPage<T>, item: impl Fn(T) -> Json) -> Json {
    Json::object([
        (
            "jobs",
            Json::Array(page.items.into_iter().map(item).collect()),
        ),
        (
            "next",
            page.next.map_or(Json::Null, |id| Json::Int(id.0.into())),
        ),
    ])
}

fn queued_json(job: QueuedJob) -> Json {
    let progress = job.progress().map_or(Json::Null, |progress| {
        Json::object([
            ("done", Json::Int(progress.done.into())),
            (
                "total",
                progress
                    .total
                    .map_or(Json::Null, |total| Json::Int(total.into())),
            ),
        ])
    });
    let state = match job.state {
        JobState::Scheduled => "scheduled",
        JobState::Due => "due",
        JobState::Running => "running",
    };
    Json::object([
        ("id", Json::Int(job.id.0.into())),
        ("name", job.name.map_or(Json::Null, Json::Str)),
        ("version", Json::Int(job.version.into())),
        ("payload", text(&job.payload)),
        ("attempt", Json::Int(job.attempt.into())),
        (
            "priority",
            Json::Str(format!("{:?}", job.priority).to_lowercase()),
        ),
        ("state", Json::Str(state.to_owned())),
        ("due_at_ms", time(job.due_at)),
        ("errors", errors_json(&job.errors)),
        (
            "checkpoint",
            job.checkpoint.as_deref().map_or(Json::Null, text),
        ),
        ("progress", progress),
    ])
}

fn dead_json(job: DeadJob) -> Json {
    Json::object([
        ("id", Json::Int(job.id.0.into())),
        ("name", job.name.map_or(Json::Null, Json::Str)),
        ("version", Json::Int(job.version.into())),
        ("payload", text(&job.payload)),
        ("attempt", Json::Int(job.attempt.into())),
        ("reason", Json::Str(job.reason.as_str().to_owned())),
        ("errors", errors_json(&job.errors)),
        ("died_at_ms", time(job.died_at)),
    ])
}

fn errors_json(errors: &[AttemptError]) -> Json {
    Json::Array(
        errors
            .iter()
            .map(|error| {
                Json::object([
                    ("attempt", Json::Int(error.attempt.into())),
                    ("at_ms", time(timestamp(error.at))),
                    ("message", Json::Str(error.message.to_string())),
                ])
            })
            .collect(),
    )
}

fn time(at: Timestamp) -> Json {
    Json::Int(at.as_unix_millis().into())
}

/// Saved bytes as text; bytes that are not UTF-8 are replaced.
fn text(bytes: &[u8]) -> Json {
    Json::Str(String::from_utf8_lossy(bytes).into_owned())
}

/// A JSON value, written by hand: the crate has no JSON writer for
/// untyped values.
#[derive(Debug)]
pub(super) enum Json {
    Null,
    Bool(bool),
    Int(i128),
    Str(String),
    Array(Vec<Json>),
    Object(Vec<(&'static str, Json)>),
}

impl Json {
    pub(super) fn object(fields: impl IntoIterator<Item = (&'static str, Json)>) -> Self {
        Self::Object(fields.into_iter().collect())
    }

    pub(super) fn write(&self, out: &mut String) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Self::Int(value) => {
                let _ = write!(out, "{value}");
            }
            Self::Str(value) => write_str(out, value),
            Self::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    item.write(out);
                }
                out.push(']');
            }
            Self::Object(fields) => {
                out.push('{');
                for (index, (key, value)) in fields.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write_str(out, key);
                    out.push(':');
                    value.write(out);
                }
                out.push('}');
            }
        }
    }
}

/// Writes `text` as a JSON string.
fn write_str(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests;

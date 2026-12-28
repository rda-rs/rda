use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock as _, Wall, secs};
use rda_rt::test::TestClock;
use serde_json::Value;

use super::*;
use crate::jobs::{JobCtx, JobHandler, JobOptions};
use crate::store::Store;

const START: i64 = 1_800_000_000_000;

struct Remind;

impl JobHandler for Remind {
    type Payload = String;
    const NAME: &'static str = "remind";

    fn run(&self, _: JobCtx, _: String) -> BoxFuture<'static, Result> {
        Box::pin(async { Ok(()) })
    }
}

struct Mail;

impl JobHandler for Mail {
    type Payload = u32;
    const NAME: &'static str = "mail";

    fn options(&self) -> JobOptions {
        JobOptions::new().queue("mail")
    }

    fn run(&self, _: JobCtx, _: u32) -> BoxFuture<'static, Result> {
        Box::pin(async { Ok(()) })
    }
}

fn setup() -> (TestClock, Jobs) {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let jobs = Jobs::new(Store::in_memory_with_clock(Arc::new(clock.clone())))
        .register(Remind)
        .register(Mail);
    (clock, jobs)
}

/// Runs `pairs` as a request and parses the rendered response.
async fn ask(jobs: &Jobs, pairs: &[(&str, &str)]) -> Value {
    let request = pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    let text = render(answer(jobs, &request).await);
    serde_json::from_str(&text).expect("the response is JSON")
}

/// Claims every due job of the default queue and moves it to the dead set.
async fn bury_all(jobs: &Jobs) {
    let store = jobs.store().queues();
    let claimed = store
        .claim("rda:jobs", "test", 100, secs(30))
        .await
        .unwrap();
    for job in &claimed {
        store
            .bury(job, "gave_up", Some("the \"server\" said no\n"))
            .await
            .unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn stats_count_each_queue_and_the_total() {
    let (_clock, jobs) = setup();
    jobs.enqueue_as::<Remind>("a".into()).await.unwrap();
    jobs.enqueue_as::<Mail>(7).after(secs(60)).await.unwrap();

    let response = ask(&jobs, &[("op", "stats")]).await;
    assert_eq!(response["format"], 1);
    assert_eq!(response["ok"], true);
    let result = &response["result"];
    assert_eq!(result["queues"][0]["queue"], "default");
    assert_eq!(result["queues"][0]["due"], 1);
    assert_eq!(result["queues"][1]["queue"], "mail");
    assert_eq!(result["queues"][1]["scheduled"], 1);
    assert_eq!(result["total"]["due"], 1);
    assert_eq!(result["total"]["scheduled"], 1);
    assert!(result["total"]["oldest_due_lag_ms"].is_u64());
    assert_eq!(result["shard_affine"], false);

    let one = ask(&jobs, &[("op", "stats"), ("queue", "mail")]).await;
    assert_eq!(one["result"]["queues"].as_array().unwrap().len(), 1);
    assert_eq!(one["result"]["total"], Value::Null);
}

#[tokio::test(start_paused = true)]
async fn list_pages_and_filters_jobs() {
    let (clock, jobs) = setup();
    for text in ["a", "b", "c"] {
        jobs.enqueue_as::<Remind>(text.into()).await.unwrap();
    }
    jobs.enqueue_as::<Mail>(1).after(secs(60)).await.unwrap();

    let first = ask(&jobs, &[("op", "list"), ("limit", "2")]).await;
    let items = first["result"]["jobs"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["name"], "remind");
    assert_eq!(items[0]["payload"], "\"a\"");
    assert_eq!(items[0]["state"], "due");
    assert_eq!(items[0]["priority"], "normal");
    assert_eq!(items[0]["due_at_ms"], START);
    let next = first["result"]["next"].as_u64().unwrap().to_string();
    let rest = ask(&jobs, &[("op", "list"), ("after", &next)]).await;
    assert_eq!(rest["result"]["jobs"].as_array().unwrap().len(), 2);
    assert_eq!(rest["result"]["next"], Value::Null);

    let scheduled = ask(&jobs, &[("op", "list"), ("state", "scheduled")]).await;
    let scheduled = scheduled["result"]["jobs"].as_array().unwrap();
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0]["name"], "mail");
    let mail = ask(&jobs, &[("op", "list"), ("queue", "mail")]).await;
    assert_eq!(mail["result"]["jobs"].as_array().unwrap().len(), 1);

    clock.advance(secs(61)).await;
    let due = ask(&jobs, &[("op", "list"), ("name", "mail"), ("state", "due")]).await;
    assert_eq!(due["result"]["jobs"][0]["payload"], "1");
}

#[tokio::test(start_paused = true)]
async fn dead_jobs_are_inspected_retried_and_deleted() {
    let (clock, jobs) = setup();
    let first = jobs.enqueue_as::<Remind>("a".into()).await.unwrap().id();
    let second = jobs.enqueue_as::<Remind>("b".into()).await.unwrap().id();
    bury_all(&jobs).await;

    let dead = ask(&jobs, &[("op", "dead")]).await;
    let items = dead["result"]["jobs"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["reason"], "gave_up");
    assert_eq!(items[0]["errors"][0]["message"], "the \"server\" said no\n");

    let id = first.0.to_string();
    let inspected = ask(&jobs, &[("op", "inspect"), ("id", &id)]).await;
    assert_eq!(inspected["result"]["job"], Value::Null);
    assert_eq!(inspected["result"]["dead"]["id"], first.0);

    let retried = ask(&jobs, &[("op", "retry"), ("id", &id), ("from_start", "1")]).await;
    assert_eq!(retried["result"]["retried"], true);
    let inspected = ask(&jobs, &[("op", "inspect"), ("id", &id)]).await;
    assert_eq!(inspected["result"]["job"]["state"], "due");
    assert_eq!(inspected["result"]["dead"], Value::Null);
    let again = ask(&jobs, &[("op", "retry"), ("id", &id)]).await;
    assert_eq!(again["result"]["retried"], false);

    let cancelled = ask(&jobs, &[("op", "cancel"), ("id", &id)]).await;
    assert_eq!(cancelled["result"]["cancelled"], true);

    let other = second.0.to_string();
    let deleted = ask(&jobs, &[("op", "delete"), ("id", &other)]).await;
    assert_eq!(deleted["result"]["deleted"], true);
    let deleted = ask(&jobs, &[("op", "delete"), ("id", &other)]).await;
    assert_eq!(deleted["result"]["deleted"], false);

    jobs.enqueue_as::<Remind>("c".into()).await.unwrap();
    bury_all(&jobs).await;
    let retried = ask(&jobs, &[("op", "retry_all"), ("name", "remind")]).await;
    assert_eq!(retried["result"]["retried"], 1);

    bury_all(&jobs).await;
    clock.advance(secs(120)).await;
    let kept = ask(&jobs, &[("op", "purge"), ("older_than_secs", "3600")]).await;
    assert_eq!(kept["result"]["purged"], 0);
    let purged = ask(&jobs, &[("op", "purge"), ("older_than_secs", "60")]).await;
    assert_eq!(purged["result"]["purged"], 1);
    assert_eq!(jobs.stats().await.unwrap().dead, 0);
}

#[tokio::test(start_paused = true)]
async fn bad_requests_are_explained() {
    let (_clock, jobs) = setup();
    for (pairs, message) in [
        (&[][..], "no `op`"),
        (&[("op", "launch")][..], "unknown jobs operation `launch`"),
        (&[("op", "retry")][..], "needs an `id`"),
        (&[("op", "cancel"), ("id", "x")][..], "not a job ID"),
        (
            &[("op", "list"), ("state", "dead")][..],
            "unknown job state",
        ),
        (
            &[("op", "list"), ("limit", "many")][..],
            "`limit` is not a number",
        ),
        (&[("op", "purge")][..], "needs `older_than_secs`"),
        (&[("op", "stats"), ("shards", "-1")][..], "`shards` is not"),
    ] {
        let response = ask(&jobs, pairs).await;
        assert_eq!(response["ok"], false, "{pairs:?}");
        let error = response["error"].as_str().unwrap();
        assert!(error.contains(message), "{pairs:?}: {error}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_shard_count_reaches_shard_affine_queues() {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let jobs = Jobs::new(Store::in_memory_with_clock(Arc::new(clock.clone())))
        .register(Remind)
        .shard_affine();
    jobs.set_shard_total(4);
    jobs.enqueue_as::<Remind>("a".into())
        .shard(3)
        .await
        .unwrap();
    // A fresh handle, as in a tool run: the shard count is not known yet.
    let fresh = Jobs::new(jobs.store().clone())
        .register(Remind)
        .shard_affine();
    let unknown = ask(&fresh, &[("op", "stats")]).await;
    assert_eq!(unknown["result"]["total"]["due"], 0);
    let known = ask(&fresh, &[("op", "stats"), ("shards", "4")]).await;
    assert_eq!(known["result"]["total"]["due"], 1);
    assert_eq!(known["result"]["shards"], 4);
    let _ = clock.wall();
}

#[test]
fn requests_are_read_with_their_format() {
    let dir = std::env::temp_dir().join(format!("rda-jobs-tool-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("request.json");
    for (text, outcome) in [
        (r#"{"format":"1","op":"stats"}"#, Ok("stats")),
        (r#"{"format":"2","op":"stats"}"#, Err("has format 2")),
        (r#"{"op":"stats"}"#, Err("no `format`")),
        (r#"{"format":1}"#, Err("not a JSON object of strings")),
    ] {
        std::fs::write(&path, text).unwrap();
        match (read_request(&path), outcome) {
            (Ok(request), Ok(op)) => assert_eq!(request["op"], op),
            (Err(error), Err(message)) => assert!(error.contains(message), "{error}"),
            (other, _) => panic!("{text}: {other:?}"),
        }
    }
    let missing = read_request(&dir.join("missing.json")).unwrap_err();
    assert!(missing.contains("cannot read the request"), "{missing}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn strings_are_escaped() {
    let mut out = String::new();
    Json::Str("a\"b\\c\n\u{1}é".to_owned()).write(&mut out);
    assert_eq!(out, r#""a\"b\\c\n\u0001é""#);
    let parsed: String = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed, "a\"b\\c\n\u{1}é");
}

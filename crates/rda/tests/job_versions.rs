//! `#[job]` payload versions (`version`, `migrate_from`) and `unique = args`,
//! end to end through the store and a worker on a test clock.

#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]

use std::sync::{Arc, Mutex};

use rda::Result;
use rda::interaction::ctx::State;
use rda::jobs::{DeadReason, Enqueued, Job, JobCtx, JobHandler, Jobs};
use rda::store::Store;
use rda_base::time::{Clock, Wall, secs};
use rda_rt::test::TestClock;
use rda_store::queue::NewJob;
use serde::{Deserialize, Serialize};

/// The first page of the dead jobs.
async fn dead_jobs(jobs: &Jobs) -> Vec<rda::jobs::DeadJob> {
    let page = jobs.list_dead(&rda::jobs::JobFilter::new()).await;
    page.unwrap().items
}

/// What the jobs below saw, in order.
static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The first payload form: a bare name.
#[derive(Serialize, Deserialize)]
struct GreetingV1(String);

/// The second form: the name in a struct.
#[derive(Serialize, Deserialize)]
struct GreetingV2 {
    name: String,
}

/// The current form, with a language.
#[derive(Serialize, Deserialize)]
struct Greeting {
    name: String,
    language: String,
}

impl From<GreetingV1> for GreetingV2 {
    fn from(old: GreetingV1) -> Self {
        Self { name: old.0 }
    }
}

impl From<GreetingV2> for Greeting {
    fn from(old: GreetingV2) -> Self {
        Self {
            name: old.name,
            language: "de".into(),
        }
    }
}

/// Greets someone.
#[rda::job(version = 3, migrate_from = [GreetingV1, GreetingV2])]
async fn greet(_ctx: JobCtx, Job(greeting): Job<Greeting>) -> Result {
    let line = format!("{}:{}", greeting.language, greeting.name);
    SEEN.lock().unwrap().push(line);
    Ok(())
}

/// Counts something; equal payloads are enqueued once.
#[rda::job(name = "count", unique = args)]
async fn count(ctx: JobCtx, Job(what): Job<String>, State(prefix): State<&'static str>) -> Result {
    use rda::context::Context;

    assert_eq!(Context::now(&ctx), ctx.now());
    SEEN.lock().unwrap().push(format!("{prefix}:{what}"));
    Ok(())
}

fn setup() -> (TestClock, Jobs) {
    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
    let jobs = Jobs::new(store).register(greet).register(count);
    (clock, jobs)
}

/// Saves a job as an older (or newer) build would have.
async fn save_raw(jobs: &Jobs, json: &str) {
    let job = NewJob::new(json.as_bytes().to_vec());
    jobs.store()
        .queues()
        .enqueue("rda:jobs", job)
        .await
        .unwrap();
}

async fn run_for(clock: &TestClock, jobs: &Jobs, seconds: u64) {
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let worker = tokio::spawn(jobs.worker(test_http()).state("count").run(async move {
        let _ = stopped.await;
    }));
    clock.sleep(secs(seconds)).await;
    stop.send(()).unwrap();
    worker.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn older_payload_versions_are_migrated_and_newer_ones_wait() {
    assert_eq!(<greet as JobHandler>::VERSION, 3);
    let (clock, jobs) = setup();
    save_raw(&jobs, r#"{"k":"greet","v":1,"a":"Ada"}"#).await;
    save_raw(&jobs, r#"{"k":"greet","v":2,"a":{"name":"Grace"}}"#).await;
    jobs.enqueue(
        greet,
        Greeting {
            name: "Linus".into(),
            language: "en".into(),
        },
    )
    .await
    .unwrap();
    save_raw(&jobs, r#"{"k":"greet","v":4,"a":{"future":true}}"#).await;
    run_for(&clock, &jobs, 5).await;

    let mut seen: Vec<String> = SEEN
        .lock()
        .unwrap()
        .drain(..)
        .filter(|line| !line.starts_with("count:"))
        .collect();
    seen.sort();
    assert_eq!(seen, ["de:Ada", "de:Grace", "en:Linus"]);
    let queued = jobs.store().queues().list("rda:jobs", 10).await.unwrap();
    assert_eq!(queued.len(), 1, "the job of a newer version waits");
    assert_eq!(queued[0].attempt, 0, "without using an attempt");
    assert!(dead_jobs(&jobs).await.is_empty());

    // A payload that does not parse as its version's type is dead.
    save_raw(&jobs, r#"{"k":"greet","v":1,"a":7}"#).await;
    run_for(&clock, &jobs, 5).await;
    let too_old = dead_jobs(&jobs).await;
    assert_eq!(too_old.len(), 1);
    assert_eq!(too_old[0].reason, DeadReason::Undecodable);
    assert_eq!(too_old[0].version, 1);
}

#[tokio::test(start_paused = true)]
async fn unique_args_deduplicates_equal_payloads() {
    let (_clock, jobs) = setup();
    let first = jobs.enqueue(count, "apples".into()).await.unwrap();
    let again = jobs.enqueue(count, "apples".into()).await.unwrap();
    let other = jobs.enqueue(count, "pears".into()).await.unwrap();
    assert!(matches!(first, Enqueued::Created(_)));
    assert_eq!(again, Enqueued::Existing(first.id()));
    assert!(matches!(other, Enqueued::Created(id) if id != first.id()));
    let keyed = jobs
        .enqueue(count, "apples".into())
        .unique("explicit")
        .await
        .unwrap();
    assert!(
        matches!(keyed, Enqueued::Created(_)),
        "an explicit key takes precedence"
    );
}

/// A REST client for jobs that never reach Discord.
fn test_http() -> rda::http::client::Http {
    rda::http::client::Http::new(rda::model::secret::Token::new("token").unwrap())
}

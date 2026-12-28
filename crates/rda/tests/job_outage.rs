//! Jobs whose requests cannot reach Discord: an outage costs no attempts,
//! and jobs run once it is over.

#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]

use std::sync::{Arc, Mutex};

use rda::Result;
use rda::ext::ChannelIdExt as _;
use rda::jobs::{DeadReason, Job, JobCtx, JobHandler, Jobs};
use rda::prelude::ChannelId;
use rda::store::Store;
use rda::tasks::{TaskCtx, TaskErrorCtx, TaskOccurrences, TaskOptions, TaskScope, Tasks};
use rda_base::time::{Clock, Wall, hours, mins};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_http::transport::TransportErrorKind;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const START: i64 = 1_800_000_000_000;
const MESSAGES: &str = "/channels/{channel_id}/messages";
const CHANNEL: &str = "/channels/{channel_id}";

/// The first page of the dead jobs.
async fn dead_jobs(jobs: &Jobs) -> Vec<rda::jobs::DeadJob> {
    let page = jobs.list_dead(&rda::jobs::JobFilter::new()).await;
    page.unwrap().items
}

/// Sends a message, like a reminder.
#[rda::job(max_attempts = 5)]
async fn remind(ctx: JobCtx, Job(channel): Job<ChannelId>) -> Result {
    channel.send(ctx.http(), "Reminder!").await?;
    Ok(())
}

/// Deletes a channel.
#[rda::job(max_attempts = 5)]
async fn clean(ctx: JobCtx, Job(channel): Job<ChannelId>) -> Result {
    ctx.http().api().delete_channel(channel).await?;
    Ok(())
}

struct Setup {
    clock: TestClock,
    discord: MockDiscord,
    http: Http,
    jobs: Jobs,
}

fn setup() -> Setup {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let discord = MockDiscord::new();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    let jobs = Jobs::new(Store::in_memory_with_clock(Arc::new(clock.clone())))
        .register(remind)
        .register(clean)
        .register(look)
        .register(notify);
    Setup {
        clock,
        discord,
        http,
        jobs,
    }
}

impl Setup {
    async fn enqueue<J: JobHandler<Payload = ChannelId>>(&self, job: J) {
        let channel = ChannelId::new(5).unwrap();
        self.jobs.enqueue(job, channel).await.unwrap();
    }

    fn start(&self) {
        drop(tokio::spawn(
            self.jobs
                .worker(self.http.clone())
                .run(std::future::pending()),
        ));
    }

    fn fail(&self, method: Method, template: &'static str, response: MockResponse) {
        self.discord.respond_always(method, template, response);
    }
}

fn refused() -> MockResponse {
    MockResponse::transport_error(TransportErrorKind::Connect)
}

fn created() -> MockResponse {
    MockResponse::json(
        200,
        r#"{"id": "9", "channel_id": "5", "type": 0, "content": "Reminder!",
            "author": {"id": "1", "username": "bot", "discriminator": "0", "avatar": null},
            "mentions": [], "mention_roles": [], "attachments": [], "embeds": [],
            "pinned": false, "mention_everyone": false, "tts": false, "flags": 0,
            "timestamp": "2026-01-02T03:04:05.678+00:00", "edited_timestamp": null,
            "components": []}"#,
    )
}

#[tokio::test(start_paused = true)]
async fn a_reminder_outlives_an_hour_without_a_connection() {
    let s = setup();
    s.fail(Method::Post, MESSAGES, refused());
    s.enqueue(remind).await;
    s.start();
    s.clock.sleep(hours(1)).await;
    assert!(dead_jobs(&s.jobs).await.is_empty());
    let tries = s.discord.calls_to(Method::Post, MESSAGES).len();
    // Each run sends its request up to three times.
    assert!(tries < 120, "the runs slow down: {tries}");

    s.fail(Method::Post, MESSAGES, created());
    s.clock.sleep(mins(6)).await;
    assert_eq!(
        s.discord.calls_to(Method::Post, MESSAGES).len(),
        tries + 1,
        "it runs once, soon after the outage"
    );
    assert!(dead_jobs(&s.jobs).await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn server_errors_cost_attempts() {
    let s = setup();
    let down = MockResponse::error(503, 0, "down");
    s.fail(Method::Post, MESSAGES, down.clone());
    s.fail(Method::Delete, CHANNEL, down);
    s.enqueue(remind).await;
    s.enqueue(clean).await;
    s.start();
    s.clock.sleep(hours(1)).await;
    let dead = dead_jobs(&s.jobs).await;
    assert_eq!(dead.len(), 2, "Discord got the requests: {dead:?}");
    assert!(
        dead.iter()
            .all(|job| job.reason == DeadReason::AttemptsExhausted)
    );
    // Each of the five attempts sends the request, and repeats it up to twice
    // while the retry budget lasts.
    let calls = s.discord.calls_to(Method::Post, MESSAGES).len();
    assert!((6..=15).contains(&calls), "{calls}");
}

/// Reads a channel.
#[rda::job(max_attempts = 5)]
async fn look(ctx: JobCtx, Job(channel): Job<ChannelId>) -> Result {
    ctx.http().api().get_channel(channel).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_answer_repeats_nothing() {
    let s = setup();
    let odd = MockResponse::json(200, r#"{"id": "not an ID"}"#);
    s.fail(Method::Post, MESSAGES, odd.clone());
    s.fail(Method::Get, CHANNEL, odd);
    s.enqueue(remind).await;
    s.enqueue(look).await;
    s.start();
    s.clock.sleep(hours(1)).await;
    assert_eq!(
        s.discord.calls_to(Method::Post, MESSAGES).len(),
        1,
        "the message was sent"
    );
    assert_eq!(
        s.discord.calls_to(Method::Get, CHANNEL).len(),
        5,
        "reading again does no harm"
    );
    let mut dead = dead_jobs(&s.jobs).await;
    dead.sort_by_key(|job| job.attempt);
    let ends: Vec<_> = dead
        .iter()
        .map(|job| (job.name.as_deref().unwrap(), job.attempt, &job.reason))
        .collect();
    assert_eq!(
        ends,
        [
            ("remind", 1, &DeadReason::AnswerUnreadable),
            ("look", 5, &DeadReason::AttemptsExhausted),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_answer_is_reported_by_a_cluster_task() {
    let s = setup();
    let odd = MockResponse::json(200, r#"{"id": "not an ID"}"#);
    s.fail(Method::Post, MESSAGES, odd);
    let reported = Arc::new(Mutex::new(Vec::new()));
    let noted = Arc::clone(&reported);
    let options = TaskOptions::every(mins(60)).scope(TaskScope::Cluster);
    let tasks = Tasks::new()
        .add("announce", options, |ctx: TaskCtx| async move {
            let channel = ChannelId::new(5).unwrap();
            channel.send(ctx.http(), "Hello!").await?;
            Ok(())
        })
        .on_error(move |failed: TaskErrorCtx| {
            let line = format!("{}: {}", failed.task(), failed.error());
            noted.lock().unwrap().push(line);
            async { Ok(()) }
        });
    let jobs = Jobs::new(Store::in_memory_with_clock(Arc::new(s.clock.clone())))
        .register(tasks.occurrences());
    jobs.enqueue_as::<TaskOccurrences>(("announce".into(), START, 0))
        .await
        .unwrap();
    drop(tokio::spawn(
        jobs.worker(s.http.clone()).run(std::future::pending()),
    ));
    s.clock.sleep(mins(30)).await;
    assert_eq!(s.discord.calls_to(Method::Post, MESSAGES).len(), 1);
    let reported = reported.lock().unwrap();
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert!(reported[0].starts_with("announce: "), "{reported:?}");
}

#[tokio::test(start_paused = true)]
async fn a_rate_limit_is_waited_out_without_an_attempt() {
    let s = setup();
    let limited = MockResponse::rate_limited(mins(20));
    s.fail(Method::Post, MESSAGES, limited);
    s.enqueue(remind).await;
    s.start();
    s.clock.sleep(mins(19)).await;
    assert!(dead_jobs(&s.jobs).await.is_empty());
    let sent = s.discord.calls_to(Method::Post, MESSAGES).len();
    assert!(sent <= 2, "no try before the limit ends: {sent}");
    s.fail(Method::Post, MESSAGES, created());
    s.clock.sleep(mins(10)).await;
    assert_eq!(s.discord.calls_to(Method::Post, MESSAGES).len(), sent + 1);
}

/// Like [`remind`], but gives an outage up sooner.
#[rda::job(max_attempts = 5, outage_limit = mins(30))]
async fn notify(ctx: JobCtx, Job(channel): Job<ChannelId>) -> Result {
    channel.send(ctx.http(), "Soon!").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_outage_beyond_the_limit_ends_the_job() {
    let s = setup();
    s.fail(Method::Post, MESSAGES, refused());
    s.enqueue(notify).await;
    s.enqueue(remind).await;
    s.start();
    s.clock.sleep(mins(29)).await;
    assert!(dead_jobs(&s.jobs).await.is_empty());
    s.clock.sleep(mins(12)).await;
    let dead = dead_jobs(&s.jobs).await;
    assert_eq!(dead.len(), 1, "the other job waits up to a day");
    assert_eq!(dead[0].name.as_deref(), Some("notify"));
    assert_eq!(dead[0].reason, DeadReason::AttemptsExhausted);
    let errors: Vec<_> = dead[0].errors.iter().map(|error| &*error.message).collect();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("could not be reached")),
        "{errors:?}"
    );

    s.clock.sleep(hours(24)).await;
    assert_eq!(dead_jobs(&s.jobs).await.len(), 2);
}

//! The automatic defer of interactions that were already old on arrival,
//! with the clock skew estimate on a test clock.

use std::sync::Arc;

use bytes::Bytes;
use rda::interaction::{Interaction, InteractionWorker, WorkerConfig};
use rda::skew::ClockSkewTracker;
use rda_base::skew::ClockSkew;
use rda_base::time::{Clock, Wall, millis, secs};
use rda_gateway::shard::interaction::InteractionFrame;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::InteractionId;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";

/// The test's local wall time at its start.
const NOW: i64 = 1_800_000_000_000;

struct Setup {
    discord: MockDiscord,
    clock: TestClock,
    worker: InteractionWorker,
}

/// A worker on a test clock whose handler never answers, sharing `skew`.
fn setup(clock: TestClock, skew: &ClockSkewTracker) -> Setup {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let shared: Arc<dyn Clock> = Arc::new(clock.clone());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&runtime, Arc::clone(&shared))
        .unwrap();
    let mut config = WorkerConfig::default();
    config.clock_skew = Some(skew.clone());
    let handler_clock = clock.clone();
    let worker = InteractionWorker::new(
        http,
        move |interaction: Interaction| {
            let clock = handler_clock.clone();
            async move {
                // Slow: only the automatic defer answers in time.
                clock.sleep(secs(10)).await;
                drop(interaction);
            }
        },
        shared,
        tracker,
        config,
    );
    Setup {
        discord,
        clock,
        worker,
    }
}

/// A command interaction Discord created at `created` (Unix ms).
fn command(clock: &TestClock, created: i64) -> InteractionFrame {
    let id = InteractionId::from_created_at(Wall::from_unix_millis(created)).unwrap();
    let frame = format!(
        r#"{{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{{"id":"{id}","application_id":"3",
        "type":2,"token":"tok","channel_id":"6","data":{{"id":"1","name":"stats","type":1}},
        "version":1}}}}"#
    );
    InteractionFrame::new(0, Bytes::from(frame), clock.mono(), None)
}

/// The automatic defers sent so far, once every task that can run has
/// run (the defer goes through the REST client's own task).
async fn defers(discord: &MockDiscord) -> usize {
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    discord
        .calls_to(Method::Post, CALLBACK)
        .iter()
        .filter(|call| &call.body[..] == br#"{"type":5}"#)
        .count()
}

#[tokio::test(start_paused = true)]
async fn an_interaction_that_aged_before_arriving_is_deferred_earlier() {
    let clock = TestClock::new(Wall::from_unix_millis(NOW));
    let skew = ClockSkewTracker::new(Arc::new(clock.clone()));
    // A live message created 100 ms before it arrived: the skew estimate
    // (clock offset plus delivery latency) is 100 ms.
    skew.record(0, clock.mono(), Wall::from_unix_millis(NOW - 100));
    assert_eq!(skew.valid(), Some(ClockSkew::from_millis(100)));
    let Setup {
        discord,
        clock,
        worker,
    } = setup(clock, &skew);

    // Created 1.1 s before it arrived: 1 s old on arrival after the
    // skew, so 1.5 s are left before the plain 2.5 s deadline.
    worker.accept(command(&clock, NOW - 1100));
    clock.advance(millis(1400)).await;
    assert_eq!(defers(&discord).await, 0, "not deferred before 1.5 s");
    clock.advance(millis(200)).await;
    assert_eq!(defers(&discord).await, 1, "deferred at 1.5 s");
    // The interaction's own sample does not lower the minimum.
    assert_eq!(skew.estimate(), Some(ClockSkew::from_millis(100)));
}

#[tokio::test(start_paused = true)]
async fn an_interaction_older_than_the_window_is_deferred_at_once() {
    let clock = TestClock::new(Wall::from_unix_millis(NOW));
    let skew = ClockSkewTracker::new(Arc::new(clock.clone()));
    skew.record(0, clock.mono(), Wall::from_unix_millis(NOW));
    let Setup {
        discord,
        clock,
        worker,
    } = setup(clock, &skew);

    // Arrived 4 s after Discord created it (a backlog after a resume):
    // deferred after the 50 ms minimum.
    worker.accept(command(&clock, NOW - 4000));
    clock.advance(millis(40)).await;
    assert_eq!(defers(&discord).await, 0);
    clock.advance(millis(20)).await;
    assert_eq!(defers(&discord).await, 1);
}

#[tokio::test(start_paused = true)]
async fn with_an_invalid_skew_the_plain_rule_applies_and_a_warning_is_given_once() {
    let clock = TestClock::new(Wall::from_unix_millis(NOW));
    let skew = ClockSkewTracker::new(Arc::new(clock.clone()));
    // The local clock is 3 s ahead of Discord's: over the 2 s limit.
    skew.record(0, clock.mono(), Wall::from_unix_millis(NOW - 3000));
    assert_eq!(skew.estimate(), Some(ClockSkew::from_millis(3000)));
    assert_eq!(skew.valid(), None);
    let warning = skew.take_warning().expect("the warning");
    assert_eq!(
        warning.to_string(),
        "system clock is off from Discord by +3.000 s; enable NTP"
    );
    assert!(skew.take_warning().is_none(), "only once");
    let Setup {
        discord,
        clock,
        worker,
    } = setup(clock, &skew);

    // Looks 3.5 s old by the local clock, but the skew cannot be trusted:
    // the interaction is never dropped and is deferred at 2.5 s.
    worker.accept(command(&clock, NOW - 3500));
    clock.advance(millis(2400)).await;
    assert_eq!(defers(&discord).await, 0, "not deferred early");
    clock.advance(millis(200)).await;
    assert_eq!(defers(&discord).await, 1, "deferred at 2.5 s");
    assert_eq!(worker.stats().handled, 1);
    assert!(skew.take_warning().is_none(), "still only once");
}

#[tokio::test(start_paused = true)]
async fn without_any_sample_the_worker_estimates_from_interactions_alone() {
    let clock = TestClock::new(Wall::from_unix_millis(NOW));
    let skew = ClockSkewTracker::new(Arc::new(clock.clone()));
    let Setup {
        discord,
        clock,
        worker,
    } = setup(clock, &skew);

    // The first interaction is its own minimum: 0 s old, plain 2.5 s.
    worker.accept(command(&clock, NOW - 1200));
    assert_eq!(skew.estimate(), Some(ClockSkew::from_millis(1200)));
    clock.advance(millis(2400)).await;
    assert_eq!(defers(&discord).await, 0);
    clock.advance(millis(200)).await;
    assert_eq!(defers(&discord).await, 1);
}

//! `interaction::InteractionWorker` with frames as a shard would send them.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rda::interaction::{Interaction, InteractionWorker, WorkerConfig};
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};
use rda_gateway::shard::interaction::{InteractionFrame, channel};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::interaction::InteractionType;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";

fn frame(clock: &dyn Clock, data: &str) -> InteractionFrame {
    let frame = format!(r#"{{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{data}}}"#);
    InteractionFrame::new(0, Bytes::from(frame), clock.mono(), None)
}

fn worker(
    discord: &MockDiscord,
    handler: impl Fn(Interaction) -> BoxFuture<'static, ()> + Send + Sync + 'static,
) -> (InteractionWorker, Arc<dyn Clock>) {
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let worker = InteractionWorker::new(
        http,
        handler,
        Arc::clone(&clock),
        tracker,
        WorkerConfig::default(),
    );
    (worker, clock)
}

const COMMAND: &str = r#"{"id":"7","application_id":"3","type":2,"token":"tok","guild_id":"5",
    "channel_id":"6","data":{"id":"1","name":"ping","type":1},"version":1}"#;

#[tokio::test(start_paused = true)]
async fn a_command_reaches_the_handler_with_its_core_and_a_slow_one_is_deferred() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (worker, clock) = worker(&discord, {
        let seen = Arc::clone(&seen);
        move |interaction: Interaction| {
            seen.lock().unwrap().push(interaction.core.clone());
            Box::pin(async move {
                // Slow: the worker defers for it at 2.5 s.
                RealClock::new().sleep(Duration::from_secs(5)).await;
                drop(interaction);
            })
        }
    });
    let (sender, receiver) = channel(8);
    drop(sender);
    let cancel = rda_rt::tokio::Cancellation::new();
    let run = tokio::spawn({
        let worker = worker.clone();
        let cancel = cancel.clone();
        async move { worker.run(receiver, cancel).await }
    });
    worker.accept(frame(&*clock, COMMAND));
    RealClock::new().sleep(Duration::from_secs(3)).await;
    let core = seen.lock().unwrap()[0].clone();
    assert_eq!(core.kind, InteractionType::ApplicationCommand);
    assert_eq!(core.name.as_deref(), Some("ping"));
    assert_eq!(core.guild_id.map(|id| id.get()), Some(5));
    let calls = discord.calls_to(Method::Post, CALLBACK);
    assert_eq!(calls.len(), 1);
    assert_eq!(&calls[0].body[..], br#"{"type":5}"#);
    assert_eq!(worker.stats().handled, 1);
    cancel.cancel();
    run.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn malformed_and_unknown_interactions_are_counted_not_handled() {
    let discord = MockDiscord::new();
    let (worker, clock) = worker(&discord, |_| Box::pin(async {}));
    worker.accept(frame(&*clock, r#"{"id":"7","type":2}"#));
    worker.accept(frame(
        &*clock,
        r#"{"id":"7","application_id":"3","type":99,"token":"tok"}"#,
    ));
    let stats = worker.stats();
    assert_eq!(
        (stats.malformed, stats.unknown_kind, stats.handled),
        (1, 1, 0)
    );
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_panicking_handler_is_counted_and_the_user_gets_an_ephemeral_error() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let (worker, clock) = worker(&discord, |_| Box::pin(async { panic!("handler bug") }));
    worker.accept(frame(&*clock, COMMAND));
    RealClock::new().sleep(Duration::from_secs(3)).await;
    assert_eq!(worker.stats().panics, 1);
    let calls = discord.calls_to(Method::Post, CALLBACK);
    assert_eq!(calls.len(), 1, "one answer, not a defer as well");
    let body = String::from_utf8(calls[0].body.to_vec()).unwrap();
    assert!(
        body.contains(r#""flags":64"#) && body.contains(r#""type":4"#),
        "{body}"
    );
}

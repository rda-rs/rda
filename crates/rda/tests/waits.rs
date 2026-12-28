//! Waits started from a handler's context: modals opened with
//! `Ctx::modal` and component waits.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rda::__private::{InteractionWorker, WorkerConfig};
use rda::interaction::IncomingInteraction;
use rda::interaction::ctx::Ctx;
use rda::interaction::modal::ModalCtx;
use rda::interaction::router::Router;
use rda_base::time::{Clock, Wall};
use rda_gateway::shard::interaction::InteractionFrame;
use rda_gateway::waiter::Registry;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";

/// A frame of interaction `id` by `user`, with `body` as its type-specific
/// fields.
fn frame(clock: &dyn Clock, id: u64, user: u64, body: &str) -> InteractionFrame {
    let frame = format!(
        r#"{{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{{"id":"{id}","application_id":"3",
        "token":"tok{id}","channel_id":"10","user":{{"id":"{user}","username":"u","discriminator":"0"}},{body}}}}}"#
    );
    InteractionFrame::new(0, Bytes::from(frame), clock.mono(), None)
}

fn command(clock: &dyn Clock, id: u64, name: &str) -> InteractionFrame {
    frame(
        clock,
        id,
        42,
        &format!(r#""type":2,"data":{{"id":"4","name":"{name}","type":1}}"#),
    )
}

/// A submission of the modal with `custom_id`, its text input `subject`
/// holding `subject` if given.
fn submission(
    clock: &dyn Clock,
    id: u64,
    custom_id: &str,
    subject: Option<&str>,
) -> InteractionFrame {
    let components = subject.map_or(String::new(), |subject| {
        format!(
            r#"{{"type":1,"components":[{{"type":4,"custom_id":"subject","value":"{subject}"}}]}}"#
        )
    });
    frame(
        clock,
        id,
        42,
        &format!(r#""type":5,"data":{{"custom_id":"{custom_id}","components":[{components}]}}"#),
    )
}

#[derive(rda::Modal)]
#[modal(title = "Feedback")]
struct Feedback {
    #[input(label = "Subject")]
    subject: String,
}

/// A shared value of the router.
struct Greeting(&'static str);

struct Setup {
    discord: MockDiscord,
    worker: InteractionWorker,
    clock: Arc<dyn Clock>,
}

fn setup(router: impl FnOnce(Router) -> Router) -> Setup {
    setup_with(router, |_| {})
}

fn setup_with(
    router: impl FnOnce(Router) -> Router,
    change: impl FnOnce(&mut WorkerConfig),
) -> Setup {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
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
    let mut config = WorkerConfig::default();
    config.auto_defer = false;
    config.waiters = Some(Registry::new(Arc::clone(&clock)));
    change(&mut config);
    let router = router(Router::new(Arc::clone(&clock)));
    let worker = InteractionWorker::new(http, router, Arc::clone(&clock), tracker, config);
    Setup {
        discord,
        worker,
        clock,
    }
}

impl Setup {
    /// The bodies of the callbacks sent to interaction `id`.
    fn answers(&self, id: u64) -> Vec<String> {
        let path = format!("/interactions/{id}/tok{id}/callback");
        self.discord
            .calls_to(Method::Post, CALLBACK)
            .iter()
            .filter(|call| call.path_and_query.contains(&path))
            .map(|call| String::from_utf8(call.body.to_vec()).unwrap())
            .collect()
    }
}

async fn settle() {
    RealClock::new().sleep(Duration::from_millis(10)).await;
}

type Outcome = Arc<Mutex<Option<rda::Result<(String, &'static str)>>>>;

/// A router whose `feedback` command opens `Feedback` with `Ctx::modal`
/// and records what came back.
fn modal_router(outcome: &Outcome) -> impl FnOnce(Router) -> Router {
    let outcome = Arc::clone(outcome);
    move |router: Router| {
        router.state(Greeting("Hello")).command(
            "feedback",
            move |interaction: IncomingInteraction| {
                let outcome = Arc::clone(&outcome);
                async move {
                    let ctx = Ctx::new(interaction)?;
                    let result = ctx.modal::<Feedback>().await.and_then(
                        |(form, submitted): (Feedback, ModalCtx)| {
                            let greeting = submitted.state::<Greeting>()?;
                            let greeting: &Greeting = &greeting;
                            Ok((form.subject, greeting.0))
                        },
                    );
                    let failed = result.is_err();
                    *outcome.lock().unwrap() = Some(result);
                    if failed {
                        return Err(rda::Error::internal("the modal failed"));
                    }
                    Ok(())
                }
            },
        )
    }
}

#[tokio::test(start_paused = true)]
async fn a_modal_opened_from_a_context_shares_the_handlers_values() {
    let outcome = Outcome::default();
    let setup = setup(modal_router(&outcome));
    let clock = Arc::clone(&setup.clock);
    setup.worker.accept(command(&*clock, 8, "feedback"));
    settle().await;
    assert!(
        setup.answers(8)[0].contains(r#""type":9"#),
        "the modal opened"
    );
    setup
        .worker
        .accept(submission(&*clock, 11, "rda:modal:8", Some("Hi")));
    settle().await;
    let (subject, greeting) = outcome.lock().unwrap().take().unwrap().unwrap();
    assert_eq!((subject.as_str(), greeting), ("Hi", "Hello"));
}

#[tokio::test(start_paused = true)]
async fn a_submission_that_does_not_read_is_still_answered() {
    let outcome = Outcome::default();
    let setup = setup(modal_router(&outcome));
    let clock = Arc::clone(&setup.clock);
    setup.worker.accept(command(&*clock, 8, "feedback"));
    settle().await;
    // The required `subject` is missing.
    setup
        .worker
        .accept(submission(&*clock, 11, "rda:modal:8", None));
    settle().await;
    assert!(outcome.lock().unwrap().take().unwrap().is_err());
    let answers = setup.answers(11);
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert!(
        answers[0].contains("Something went wrong") && answers[0].contains(r#""flags":64"#),
        "{}",
        answers[0]
    );
}

fn click(clock: &dyn Clock, id: u64, user: u64, custom_id: &str) -> InteractionFrame {
    frame(
        clock,
        id,
        user,
        &format!(
            r#""type":3,"message":{{"id":"9"}},"data":{{"custom_id":"{custom_id}","component_type":2}}"#
        ),
    )
}

#[tokio::test(start_paused = true)]
async fn a_command_that_waits_for_a_click_keeps_no_other_from_running() {
    let ran = Arc::new(Mutex::new(Vec::new()));
    let setup = setup_with(
        {
            let ran = Arc::clone(&ran);
            move |router: Router| {
                let asked = Arc::clone(&ran);
                router
                    .command("ask", move |interaction: IncomingInteraction| {
                        let ran = Arc::clone(&asked);
                        async move {
                            let ctx = Ctx::new(interaction)?;
                            let click = ctx
                                .wait_for_component("ask-yes")
                                .timeout(Duration::from_secs(60))
                                .await?;
                            ran.lock().unwrap().push(if click.is_some() {
                                "clicked"
                            } else {
                                "nobody"
                            });
                            Ok(())
                        }
                    })
                    .command("slow", move |_: IncomingInteraction| {
                        let ran = Arc::clone(&ran);
                        async move {
                            ran.lock().unwrap().push("slow");
                            RealClock::new().sleep(Duration::from_secs(30)).await;
                            Ok(())
                        }
                    })
            }
        },
        |config| config.max_concurrent = std::num::NonZeroUsize::MIN,
    );
    let clock = Arc::clone(&setup.clock);
    setup.worker.accept(command(&*clock, 8, "ask"));
    settle().await;
    setup.worker.accept(command(&*clock, 9, "slow"));
    setup.worker.accept(command(&*clock, 10, "slow"));
    settle().await;
    assert_eq!(
        *ran.lock().unwrap(),
        ["slow"],
        "the waiting command gave its place back, and there is only one"
    );
    // The command goes on although the place is taken again.
    setup.worker.accept(click(&*clock, 12, 42, "ask-yes"));
    settle().await;
    assert_eq!(*ran.lock().unwrap(), ["slow", "clicked"]);
}

#[tokio::test(start_paused = true)]
async fn a_wait_takes_no_click_before_its_user_filter_is_set() {
    use rda_model::id::UserId;

    let proceed = Arc::new(tokio::sync::Notify::new());
    let clicked_by = Arc::new(Mutex::new(None));
    let setup = setup({
        let proceed = Arc::clone(&proceed);
        let clicked_by = Arc::clone(&clicked_by);
        move |router: Router| {
            router.command("ask", move |interaction: IncomingInteraction| {
                let proceed = Arc::clone(&proceed);
                let clicked_by = Arc::clone(&clicked_by);
                async move {
                    let ctx = Ctx::new(interaction)?;
                    let wait = ctx.wait_for_component("ask-yes");
                    // A click can arrive while the wait is still being
                    // built.
                    proceed.notified().await;
                    let click = wait
                        .user(UserId::new(42).unwrap())
                        .timeout(Duration::from_secs(60))
                        .await?;
                    *clicked_by.lock().unwrap() = click.map(|click| click.user_id().get());
                    Ok(())
                }
            })
        }
    });
    let clock = Arc::clone(&setup.clock);
    setup.worker.accept(command(&*clock, 8, "ask"));
    settle().await;
    setup.worker.accept(click(&*clock, 12, 7, "ask-yes"));
    settle().await;
    assert_eq!(
        setup.answers(12).len(),
        1,
        "someone else's click went on to the handlers"
    );
    proceed.notify_one();
    settle().await;
    setup.worker.accept(click(&*clock, 13, 42, "ask-yes"));
    settle().await;
    assert_eq!(*clicked_by.lock().unwrap(), Some(42));
}

type Log = Arc<Mutex<Vec<String>>>;

fn note(log: &Log, text: impl Into<String>) {
    log.lock().unwrap().push(text.into());
}

#[tokio::test(start_paused = true)]
async fn the_idle_time_of_clicks_runs_on_in_a_select_loop() {
    let log = Log::default();
    let setup = setup({
        let log = Arc::clone(&log);
        move |router: Router| {
            router.command("ask", move |interaction: IncomingInteraction| {
                let log = Arc::clone(&log);
                async move {
                    let ctx = Ctx::new(interaction)?;
                    let clock = RealClock::new();
                    let mut clicks = ctx
                        .collect_components("ask-yes")
                        .idle(Duration::from_secs(10))
                        .stream()?;
                    loop {
                        tokio::select! {
                            biased;
                            click = clicks.next() => {
                                if click.is_none() {
                                    break;
                                }
                                note(&log, "click");
                            }
                            () = clock.sleep(Duration::from_secs(4)) => note(&log, "tick"),
                        }
                    }
                    note(&log, format!("{:?}", clicks.end_reason()));
                    Ok(())
                }
            })
        }
    });
    let clock = Arc::clone(&setup.clock);
    setup.worker.accept(command(&*clock, 8, "ask"));
    settle().await;
    setup.worker.accept(click(&*clock, 12, 42, "ask-yes"));
    clock.sleep(Duration::from_secs(60)).await;
    assert_eq!(
        *log.lock().unwrap(),
        ["click", "tick", "tick", "Some(Idle)"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_click_that_came_while_the_handler_was_busy_is_given() {
    let log = Log::default();
    let setup = setup({
        let log = Arc::clone(&log);
        move |router: Router| {
            router.command("ask", move |interaction: IncomingInteraction| {
                let log = Arc::clone(&log);
                async move {
                    let ctx = Ctx::new(interaction)?;
                    let clock = RealClock::new();
                    let mut clicks = ctx
                        .collect_components("ask-yes")
                        .idle(Duration::from_secs(10))
                        .stream()?;
                    // Longer than the idle time.
                    clock.sleep(Duration::from_secs(15)).await;
                    let first = clicks.next().await.is_some();
                    let given = clock.mono();
                    let second = clicks.next().await.is_some();
                    note(&log, format!("given: {first}, {second}"));
                    let waited = clock.mono().saturating_duration_since(given);
                    note(&log, format!("{:?}", clicks.end_reason()));
                    note(&log, format!("after {} s", waited.as_secs()));
                    Ok(())
                }
            })
        }
    });
    let clock = Arc::clone(&setup.clock);
    setup.worker.accept(command(&*clock, 8, "ask"));
    // The idle time is over, but the handler has not looked yet.
    clock.sleep(Duration::from_secs(12)).await;
    setup.worker.accept(click(&*clock, 12, 42, "ask-yes"));
    clock.sleep(Duration::from_secs(60)).await;
    assert_eq!(
        *log.lock().unwrap(),
        ["given: true, false", "Some(Idle)", "after 10 s"]
    );
}

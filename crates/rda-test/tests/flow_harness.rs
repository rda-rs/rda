//! Flows driven end to end with `FlowHarness`: restarts on a store file,
//! deploys that change a flow, lost records, the time to live, double
//! answers and select prompts.

#![cfg(feature = "flows")]

use rda_model::interaction::InteractionCallbackType;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda::flow::{Flow, FlowBuilder, FlowDef, FlowStatus};
use rda::interaction::ctx::{Ctx, State};
use rda::interaction::router::Router;
use rda::store::Store;
use rda_base::time::mins;
use rda_http::builders::component::{Select, SelectOption};
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_store::{Expect, LocalStore};
use rda_test::bot::TestOutcome;
use rda_test::flow::FlowHarness;

const EXPIRED: &str = "This menu expired.";

/// What the order flow did, across bot processes.
#[derive(Default)]
struct Effects {
    /// Every step the body reached, live or replayed, in order.
    reached: Mutex<Vec<String>>,
    /// How often the `reserve` and `charge` work ran.
    reserved: AtomicU32,
    charged: AtomicU32,
}

impl Effects {
    fn reach(&self, step: &str, flow: &Flow) {
        let replay = if flow.is_replay() { " (replay)" } else { "" };
        self.reached.lock().unwrap().push(format!("{step}{replay}"));
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.reached.lock().unwrap())
    }
}

/// An order: a size from a select, a reservation, a confirmation and a
/// charge.
fn order(version: u32, ttl: Duration) -> FlowDef {
    FlowBuilder::new("order", version)
        .idle(mins(5))
        .ttl(ttl)
        .run(async |flow: Flow| {
            let effects = flow.state::<Arc<Effects>>()?;
            effects.reach("size", &flow);
            let size = flow
                .ask("size", |ui| {
                    ui.content("Which size?");
                    ui.select("size", |id| {
                        Select::string(id).options([
                            SelectOption::new("Small", "s"),
                            SelectOption::new("Large", "l"),
                        ])
                    });
                })
                .await?;
            let size = size.values.join(",");
            effects.reach("reserve", &flow);
            let reservation: u32 = flow
                .once("reserve", async || {
                    Ok(effects.reserved.fetch_add(1, Ordering::SeqCst) + 1)
                })
                .await?;
            effects.reach("confirm", &flow);
            if !flow
                .confirm("confirm", format!("Order {reservation}: buy {size}?"))
                .await?
            {
                return flow.finish("Cancelled.").await;
            }
            effects.reach("charge", &flow);
            flow.once("charge", async || {
                effects.charged.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .await?;
            flow.finish(format!("Order {reservation} ({size}) placed."))
                .await
        })
}

/// The order flow of the running bot, which a restart may replace.
#[derive(Clone)]
struct Current(FlowDef);

/// Starts an order
#[rda::command]
async fn start_order(ctx: Ctx, State(current): State<Current>) -> rda::Result {
    ctx.start_flow(&current.0).await
}

/// The routes of a bot whose order flow is `flow`.
fn routes(
    effects: &Arc<Effects>,
    flow: FlowDef,
) -> impl Fn(Router) -> Router + Send + Sync + 'static {
    let effects = Arc::clone(effects);
    move |router: Router| {
        router
            .state(Arc::clone(&effects))
            .state(Current(flow.clone()))
            .flows(flow.clone())
            .register(start_order)
    }
}

fn harness() -> (FlowHarness, Arc<Effects>) {
    let effects = Arc::<Effects>::default();
    let harness = FlowHarness::new(routes(&effects, order(1, mins(60))));
    (harness, effects)
}

/// Whether `outcome` tells the user the flow expired.
fn says_expired(outcome: &TestOutcome) -> bool {
    outcome
        .replies()
        .any(|reply| reply.content() == Some(EXPIRED))
}

/// A fresh directory for a store file.
fn store_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("rda-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Opens the store file at `path` on `clock`.
fn open(path: &std::path::Path, clock: &TestClock) -> Store {
    let clock: Arc<dyn rda_base::time::Clock> = Arc::new(clock.clone());
    let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
    let backend = LocalStore::open(path, Arc::clone(&clock), runtime).expect("the store opens");
    Store::new(backend, clock)
}

#[tokio::test(start_paused = true)]
async fn the_whole_flow_runs_and_records_every_step() {
    let (harness, effects) = harness();
    let started = harness.start("start_order").send().await;
    started.assert_replied_with("Which size?");
    assert_eq!(effects.take(), ["size"]);

    let sized = harness.select(&started, "size", &["l"]).send().await;
    let prompt = sized.reply().unwrap();
    assert_eq!(
        prompt.callback_type(),
        Some(InteractionCallbackType::UpdateMessage)
    );
    assert_eq!(prompt.content(), Some("Order 1: buy l?"));
    assert_eq!(
        effects.take(),
        ["size (replay)", "reserve", "confirm"],
        "the answered select is replayed, the reservation runs"
    );

    let done = harness.click(&sized, "Yes").send().await;
    done.assert_replied_with("Order 1 (l) placed.");
    assert_eq!(
        effects.take(),
        [
            "size (replay)",
            "reserve (replay)",
            "confirm (replay)",
            "charge"
        ]
    );
    assert_eq!(effects.reserved.load(Ordering::SeqCst), 1);
    assert_eq!(effects.charged.load(Ordering::SeqCst), 1);
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.status, FlowStatus::Finished);
    assert_eq!(state.steps, ["size", "reserve", "confirm", "charge"]);
    assert_eq!(
        state.owner.map(|user| user.get()),
        Some(rda_test::bot::DEFAULT_USER_ID)
    );
}

#[tokio::test(start_paused = true)]
async fn a_restart_on_a_store_file_replays_without_running_steps_again() {
    let dir = store_dir("flow-restart");
    let path = dir.join("store.redb");
    let effects = Arc::<Effects>::default();
    let clock = TestClock::new(rda_test::flow::START);
    let mut harness = FlowHarness::with_store(
        clock.clone(),
        open(&path, &clock),
        routes(&effects, order(1, mins(60))),
    );
    let started = harness.start("start_order").send().await;
    let sized = harness.select(&started, "size", &["s"]).send().await;
    effects.take();

    // The process ends and a new one opens the same file.
    harness.restart_on(|clock| open(&path, clock));
    let done = harness.click(&sized, "yes").send().await;
    done.assert_replied_with("Order 1 (s) placed.");
    assert_eq!(
        effects.take(),
        [
            "size (replay)",
            "reserve (replay)",
            "confirm (replay)",
            "charge"
        ]
    );
    assert_eq!(effects.reserved.load(Ordering::SeqCst), 1);
    assert_eq!(effects.charged.load(Ordering::SeqCst), 1);

    // Once more, after the flow finished: the record says so.
    harness.restart_on(|clock| open(&path, clock));
    let again = harness.click(&sized, "yes").send().await;
    assert!(says_expired(&again));
    assert_eq!(effects.charged.load(Ordering::SeqCst), 1);
    drop(harness);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(start_paused = true)]
async fn a_deploy_with_a_raised_version_ends_running_instances() {
    let (mut harness, effects) = harness();
    let started = harness.start("start_order").send().await;
    harness.restart_with(routes(&effects, order(2, mins(60))));
    let answered = harness.select(&started, "size", &["s"]).send().await;
    assert!(says_expired(&answered));
    let state = harness.instance(&started).await.unwrap();
    assert_eq!((state.status, state.version), (FlowStatus::Failed, 1));
    assert_eq!(effects.reserved.load(Ordering::SeqCst), 0);

    // New instances run the new version.
    let fresh = harness.start("start_order").send().await;
    assert_eq!(harness.instance(&fresh).await.unwrap().version, 2);
}

#[tokio::test(start_paused = true)]
async fn an_answer_to_an_instance_without_a_record_is_told_it_expired() {
    let (harness, effects) = harness();
    let started = harness.start("start_order").send().await;
    let id = harness.instance_id(&started).unwrap();
    let removed = harness
        .store()
        .kv()
        .delete(&format!("rda:flow:{id}"), Expect::Any)
        .await
        .unwrap();
    assert!(removed, "the record is where flows keep it");
    assert_eq!(harness.instance(&started).await, None);

    let answered = harness.select(&started, "size", &["s"]).send().await;
    assert!(says_expired(&answered));
    // Its components are removed, as for any flow that is over.
    assert_eq!(
        answered.reply().unwrap().callback_type(),
        Some(InteractionCallbackType::UpdateMessage)
    );
    assert_eq!(effects.take(), ["size"], "the body did not run again");
}

#[tokio::test(start_paused = true)]
async fn the_flow_ends_at_its_time_to_live_even_within_the_idle_time() {
    let effects = Arc::<Effects>::default();
    let harness = FlowHarness::new(routes(&effects, order(1, mins(3))));
    let started = harness.start("start_order").send().await;
    let sized = harness.select(&started, "size", &["s"]).send().await;
    assert_eq!(sized.reply().unwrap().content(), Some("Order 1: buy s?"));

    // Within the five idle minutes of the prompt, past the three of the
    // flow.
    harness.advance(Duration::from_secs(4 * 60)).await;
    let late = harness.click(&sized, "yes").send().await;
    assert!(says_expired(&late));
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.status, FlowStatus::TimedOut);
    assert_eq!(effects.charged.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_double_click_on_a_prompt_runs_the_next_step_once() {
    let (harness, effects) = harness();
    let started = harness.start("start_order").send().await;
    let sized = harness.select(&started, "size", &["s"]).send().await;
    let first = harness.click(&sized, "yes").send().await;
    first.assert_replied_with("Order 1 (s) placed.");
    // The second click of a double click, on the same prompt.
    let second = harness.click(&sized, "yes").send().await;
    assert!(says_expired(&second));
    // The select answered once too: a second choice on the first prompt.
    let late_choice = harness.select(&started, "size", &["l"]).send().await;
    assert!(says_expired(&late_choice));
    assert_eq!(effects.reserved.load(Ordering::SeqCst), 1);
    assert_eq!(effects.charged.load(Ordering::SeqCst), 1);
}

/// A flow whose work never comes back the first time, like that of a
/// process that dies in the middle of it.
fn hanging() -> FlowDef {
    FlowBuilder::new("order", 1)
        .idle(mins(5))
        .ttl(mins(60))
        .run(async |flow: Flow| {
            let effects = flow.state::<Arc<Effects>>()?;
            if !flow.confirm("confirm", "Buy it?").await? {
                return flow.finish("Cancelled.").await;
            }
            flow.once("charge", async || {
                if effects.charged.fetch_add(1, Ordering::SeqCst) == 0 {
                    std::future::pending::<()>().await;
                }
                Ok(())
            })
            .await?;
            flow.finish("Bought.").await
        })
}

#[tokio::test(start_paused = true)]
async fn a_click_goes_on_with_a_flow_whose_process_died() {
    // The second process works longer than a hold lasts before it dies.
    for worked in [1, 100] {
        let effects = Arc::<Effects>::default();
        let mut harness = FlowHarness::new(routes(&effects, hanging()));
        let started = harness.start("start_order").send().await;
        let died = tokio::time::timeout(
            Duration::from_secs(worked),
            harness.click(&started, "yes").send(),
        );
        assert!(died.await.is_err(), "the work hangs");
        assert_eq!(effects.charged.load(Ordering::SeqCst), 1);
        harness.restart();

        // Another process may still be at it: nothing runs twice.
        let early = harness.click(&started, "yes").send().await;
        assert_eq!(
            early.responses()[0].callback_type(),
            Some(InteractionCallbackType::DeferredUpdateMessage)
        );
        assert_eq!(effects.charged.load(Ordering::SeqCst), 1);
        harness.advance(mins(2)).await;
        // The recorded answer counts, not the button clicked now.
        let done = harness.click(&started, "no").send().await;
        done.assert_replied_with("Bought.");
        assert_eq!(effects.charged.load(Ordering::SeqCst), 2);
    }
}

/// The job that ends an unanswered prompt also comes due when the prompt
/// was answered and the work after it is still going.
#[tokio::test(start_paused = true)]
async fn a_timeout_job_leaves_an_answered_prompt_alone() {
    let effects = Arc::<Effects>::default();
    let mut harness = FlowHarness::new(routes(&effects, hanging()));
    let started = harness.start("start_order").send().await;
    let died = tokio::time::timeout(
        Duration::from_secs(1),
        harness.click(&started, "yes").send(),
    );
    assert!(died.await.is_err(), "the work hangs");
    harness.restart();
    harness.advance(mins(6)).await;
    harness.run_due_jobs().await;
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.status, FlowStatus::Running);
    let done = harness.click(&started, "yes").send().await;
    done.assert_replied_with("Bought.");
}

#[tokio::test(start_paused = true)]
async fn an_older_prompt_of_a_running_flow_is_acknowledged_and_ignored() {
    let (harness, effects) = harness();
    let started = harness.start("start_order").send().await;
    let sized = harness.select(&started, "size", &["s"]).send().await;
    // The first prompt again while the flow waits for the second.
    let stale = harness.select(&started, "size", &["l"]).send().await;
    assert_eq!(stale.responses().len(), 1);
    assert_eq!(
        stale.responses()[0].callback_type(),
        Some(InteractionCallbackType::DeferredUpdateMessage)
    );
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.waiting_for.as_deref(), Some("confirm"));
    assert_eq!(state.steps, ["size", "reserve"]);
    // The flow goes on from the second prompt.
    let done = harness.click(&sized, "no").send().await;
    done.assert_replied_with("Cancelled.");
    assert_eq!(effects.reserved.load(Ordering::SeqCst), 1);
    assert_eq!(effects.charged.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn a_timeout_job_after_a_restart_ends_the_flow() {
    let (mut harness, _) = harness();
    let started = harness.start("start_order").send().await;
    harness.restart();
    harness.advance(Duration::from_secs(6 * 60)).await;
    let report = harness.run_due_jobs().await;
    assert_eq!(report.handled, 1);
    let state = harness.instance(&started).await.unwrap();
    assert_eq!(state.status, FlowStatus::TimedOut);
}

/// The message `check` fails the test with.
fn failure(check: impl FnOnce()) -> String {
    let check = std::panic::AssertUnwindSafe(check);
    let failed = std::panic::catch_unwind(check).unwrap_err();
    *failed.downcast::<String>().unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_wrong_answer_says_what_the_prompt_shows() {
    let (harness, _) = harness();
    let started = harness.start("start_order").send().await;
    // It is there, but nobody can click a select.
    let message = failure(|| drop(harness.click(&started, "size")));
    assert_eq!(
        message,
        r#"the prompt has no flow button "size"; it shows the select "size""#
    );
    let message = failure(|| drop(harness.submit(&started, &[])));
    assert!(message.contains("Which size?"), "{message}");
    let sized = harness.select(&started, "size", &["s"]).send().await;
    let message = failure(|| drop(harness.select(&sized, "size", &["l"])));
    assert!(message.contains(r#"the button "yes" ("Yes")"#), "{message}");
}

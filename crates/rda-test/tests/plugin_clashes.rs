//! What a plugin registers stays the plugin's: clashes between plugins name
//! both, and Views, flows, tasks and panics keep to the plugin they come
//! from.

#![cfg(all(feature = "gateway", feature = "cache"))]

#[path = "support/logs.rs"]
mod logs;

use std::sync::{Arc, Mutex};

use rda::client::{BuildError, Client, ClientBuilder};
use rda::plugin::{PluginToggles, Toggle};
use rda::prelude::*;
use rda::tasks::{TaskErrorCtx, TaskOptions, Tasks};
use rda_base::time::{Clock, Wall};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_test::bot::TestOutcome;
use rda_test::client::TestClient;
use serde::{Deserialize, Serialize};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

const GUILD: u64 = 500;

fn builder() -> ClientBuilder {
    Client::builder(Token::new("test.token").unwrap())
}

fn problems(result: std::result::Result<Client, BuildError>) -> Vec<String> {
    result
        .expect_err("the setup is invalid")
        .problems()
        .to_vec()
}

fn store() -> Store {
    let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    Store::in_memory_with_clock(clock)
}

/// A plugin named `name` that is set up by `build`.
struct Named<F>(&'static str, F);

/// A [`Named`]; the bound tells the compiler what the closure takes.
fn named<F: FnOnce(&mut App<'_>) + Send + 'static>(name: &'static str, build: F) -> Named<F> {
    Named(name, build)
}

impl<F: FnOnce(&mut App<'_>) + Send + 'static> Plugin for Named<F> {
    fn name(&self) -> &'static str {
        self.0
    }

    fn build(self, app: &mut App<'_>) -> Result {
        (self.1)(app);
        Ok(())
    }
}

/// Keeps the text of every log line and span of this thread.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

struct Text(String);

impl Visit for Text {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }
}

impl Subscriber for Log {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, span: &Attributes<'_>) -> Id {
        let mut text = Text(format!("span {}", span.metadata().name()));
        span.record(&mut text);
        self.0.lock().unwrap().push(text.0);
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut text = Text(event.metadata().level().to_string());
        event.record(&mut text);
        self.0.lock().unwrap().push(text.0);
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

impl Log {
    fn has(&self, parts: &[&str]) -> bool {
        let lines = self.0.lock().unwrap();
        lines
            .iter()
            .any(|line| parts.iter().all(|part| line.contains(part)))
    }
}

/// Shows the statistics
#[command]
async fn stats(ctx: Ctx) -> Result {
    ctx.reply("Statistics").await?;
    Ok(())
}

mod other {
    use super::*;

    /// Shows other statistics
    #[command]
    pub async fn stats(ctx: Ctx) -> Result {
        ctx.reply("Other statistics").await?;
        Ok(())
    }

    #[component("page:{page}")]
    pub async fn open(_ctx: ComponentCtx, page: u32) -> Result {
        let _ = page;
        Ok(())
    }
}

#[component("page:{page}")]
async fn open(_ctx: ComponentCtx, page: u32) -> Result {
    let _ = page;
    Ok(())
}

#[test]
fn a_clash_names_the_plugins() {
    let found = problems(
        builder()
            .plugin(named("levels", |app| {
                app.commands(stats).components(open);
            }))
            .plugin(named("economy", |app| {
                app.commands(other::stats).components(other::open);
            }))
            .build(),
    );
    assert_eq!(found.len(), 2, "{found:?}");
    for (problem, what) in found.iter().zip(["`stats`", "`page:"]) {
        assert!(problem.contains(what), "{problem}");
        assert!(problem.contains("the plugin `levels`"), "{problem}");
        assert!(problem.contains("the plugin `economy`"), "{problem}");
    }

    // Only the bot's own code: nobody to name.
    let own = problems(builder().commands((stats, other::stats)).build());
    assert!(!own[0].contains("registered by"), "{}", own[0]);
}

#[derive(Serialize, Deserialize)]
struct Clean {}

#[rda::job]
async fn clean(_: JobCtx, Job(_): Job<Clean>) -> Result {
    Ok(())
}

mod second {
    use super::*;

    #[derive(Serialize, Deserialize)]
    pub(super) struct Clean {}

    #[rda::job]
    pub(super) async fn clean(_: JobCtx, Job(_): Job<Clean>) -> Result {
        Ok(())
    }
}

#[test]
fn two_jobs_of_one_name_are_a_build_error() {
    let found = problems(
        builder()
            .store(store())
            .plugin(named("backup", |app| {
                app.jobs(clean);
            }))
            .plugin(named("tickets", |app| {
                app.jobs(second::clean);
            }))
            .build(),
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("two jobs are named"), "{}", found[0]);
    assert!(found[0].contains("the plugin `backup`"), "{}", found[0]);
    assert!(found[0].contains("the plugin `tickets`"), "{}", found[0]);
}

#[test]
fn a_toggleable_plugin_without_a_store_is_a_build_error() {
    let found = problems(
        builder()
            .plugin(named("music", |app| {
                app.toggleable(Toggle::On);
            }))
            .build(),
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("`music`"), "{}", found[0]);
    assert!(found[0].contains("store"), "{}", found[0]);
}

#[test]
fn toggleable_closures_that_share_a_name_are_a_build_error() {
    let toggled = |app: &mut App<'_>| {
        app.toggleable(Toggle::On);
        Ok(())
    };
    let again = |app: &mut App<'_>| {
        app.toggleable(Toggle::On);
        Ok(())
    };
    let bot = || builder().store(store());
    let found = problems(bot().plugin_fn(toggled).plugin_fn(again).build());
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("switch them together"), "{}", found[0]);
    assert!(bot().plugin_fn(toggled).build().is_ok());
}

struct Limits(u32);

#[test]
fn replacing_the_state_of_another_plugin_is_logged() {
    let log = Log::default();
    let _guard = logs::set_default(log.clone());
    let levels = || {
        named("levels", |app: &mut App<'_>| {
            app.state(Limits(1));
        })
    };
    // The bot may replace what a plugin set.
    builder().plugin(levels()).state(Limits(3)).build().unwrap();
    assert!(!log.has(&["WARN", "Limits"]));

    let client = builder()
        .plugin(levels())
        .plugin(named("economy", |app| {
            app.state(Limits(2));
        }))
        .build();
    assert!(client.is_ok());
    assert!(log.has(&["WARN", "Limits", "`levels`", "`economy`"]));
    assert_eq!(Limits(2).0, 2);
}

/// A View with a button that fails and one that panics.
struct Shaky;

#[view]
impl Shaky {
    fn render(&self, ui: &mut Ui<Self>) {
        ui.content("Press");
        ui.button("Fail", Self::fail).button("Panic", Self::burst);
    }

    #[action]
    async fn fail(&mut self, _ctx: ComponentCtx) -> Result {
        Err(Error::internal("the click failed"))
    }

    #[action]
    async fn burst(&mut self, _ctx: ComponentCtx) -> Result {
        panic!("the click panicked")
    }
}

/// Opens the View
#[command]
async fn shaky(ctx: Ctx) -> Result {
    ctx.reply_view(Shaky).await?;
    Ok(())
}

/// The custom ID of the button at `index` of the message in `outcome`.
fn button(outcome: &TestOutcome, index: usize) -> String {
    let message = outcome.reply().and_then(|reply| reply.message()).unwrap();
    message
        .pointer(&format!("/components/0/components/{index}/custom_id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("no button {index} in {message}"))
        .to_owned()
}

fn said(outcome: &TestOutcome, text: &str) -> bool {
    outcome
        .responses()
        .iter()
        .any(|response| response.content().is_some_and(|said| said.contains(text)))
}

/// A bot with the View in a toggleable plugin.
async fn shaky_bot(store: Store) -> TestClient {
    TestClient::start(|client| {
        client.store(store).plugin(named("fun", |app| {
            app.toggleable(Toggle::On)
                .commands(shaky)
                .on_error(async |ctx: ErrorCtx| {
                    if ctx.error().is_user() {
                        return Err(ctx.into_error());
                    }
                    ctx.reply("The fun is over.").await?;
                    Ok(())
                });
        }))
    })
    .await
}

#[rda::test]
async fn a_view_keeps_the_error_handler_of_its_plugin() {
    let bot = shaky_bot(store()).await;
    let view = bot.slash("shaky").guild(GUILD).send().await;
    let failed = bot.click(&button(&view, 0), 900).guild(GUILD).send().await;
    assert!(said(&failed, "The fun is over."), "{failed:?}");
    let panicked = bot.click(&button(&view, 1), 900).guild(GUILD).send().await;
    assert!(said(&panicked, "The fun is over."), "{panicked:?}");
}

#[rda::test]
async fn a_view_stops_with_its_plugin() {
    let store = store();
    let bot = shaky_bot(store.clone()).await;
    let view = bot.slash("shaky").guild(GUILD).send().await;
    PluginToggles::new(&store)
        .set("fun", GuildId::new(GUILD).unwrap(), false)
        .await
        .unwrap();
    let click = bot.click(&button(&view, 0), 900).guild(GUILD).send().await;
    assert!(said(&click, "turned off in this server"), "{click:?}");
}

/// Always panics
#[command]
async fn broken(_ctx: Ctx) -> Result {
    panic!("the subcommand is broken")
}

/// The staff's commands
#[group(subcommands(broken, stats))]
struct staff;

#[rda::test]
async fn a_broken_subcommand_does_not_close_its_group() {
    let bot = TestClient::start(|client| client.commands(staff)).await;
    for _ in 0..25 {
        bot.subcommand("staff", &["broken"]).send().await;
    }
    let refused = bot.subcommand("staff", &["broken"]).send().await;
    assert!(said(&refused, "temporarily unavailable"), "{refused:?}");
    let works = bot.subcommand("staff", &["stats"]).send().await;
    works.assert_replied_with("Statistics");
}

#[rda::test]
async fn logs_name_the_whole_command() {
    let log = Log::default();
    let _guard = logs::set_default(log.clone());
    let bot = TestClient::start(|client| client.commands(staff)).await;
    bot.subcommand("staff", &["broken"]).send().await;
    assert!(
        log.has(&["span handler", "staff broken"]),
        "{:?}",
        log.0.lock().unwrap()
    );
}

#[rda::test]
async fn a_plugins_tasks_keep_their_error_handler() {
    type Failed = Arc<Mutex<Vec<(&'static str, String)>>>;

    fn failing(name: &'static str, by: &'static str) -> Tasks {
        let rarely = TaskOptions::every(hours(24)).start_after(hours(24));
        Tasks::new()
            .add(name, rarely, async |_: TaskCtx| {
                Err(Error::internal("the run failed"))
            })
            .on_error(move |run: TaskErrorCtx| async move {
                let failed = run.ctx().state::<Failed>()?;
                failed.lock().unwrap().push((by, run.task().to_owned()));
                Ok(())
            })
    }

    let failed = Failed::default();
    let state = Arc::clone(&failed);
    let bot = TestClient::start(|client| {
        client
            .state(state)
            .tasks(failing("digest", "bot"))
            .plugin(named("backup", |app| {
                app.tasks(failing("copy", "backup"));
            }))
    })
    .await;
    bot.run_task("digest").await;
    bot.run_task("copy").await;
    let failed = failed.lock().unwrap().clone();
    assert_eq!(
        failed,
        [("bot", "digest".to_owned()), ("backup", "copy".to_owned())]
    );
}

#[test]
fn a_shared_grace_of_a_plugin_is_logged() {
    let log = Log::default();
    let _guard = logs::set_default(log.clone());
    let client = builder()
        .tasks(Tasks::new())
        .plugin(named("backup", |app| {
            app.tasks(Tasks::new().shutdown_grace(Duration::from_secs(90)));
        }))
        .build();
    assert!(client.is_ok());
    assert!(log.has(&["WARN", "`backup`", "shutdown_grace"]));
}

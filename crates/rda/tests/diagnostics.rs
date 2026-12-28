//! What the log says when an interaction goes wrong: which lines there
//! are, at which level, and how often.

mod logs;

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rda::__private::{InteractionWorker, WorkerConfig};
use rda::error::ResultExt as _;
use rda::interaction::IncomingInteraction;
use rda::interaction::router::Router;
use rda::{Error, Result};
use rda_base::time::{Clock, Wall};
use rda_gateway::shard::interaction::InteractionFrame;
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};
use tracing::field::{Field, Visit};
use tracing::span;
use tracing::{Event, Level, Metadata, Subscriber};

const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";

/// Collects RDA's log lines as `(level, fields)`.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<(Level, String)>>>);

struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let _ = write!(self.0, "{}={value:?} ", field.name());
    }
}

impl Subscriber for Log {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.target().starts_with("rda::")
    }
    fn new_span(&self, _: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }
    fn record(&self, _: &span::Id, _: &span::Record<'_>) {}
    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        let line = (*event.metadata().level(), fields.0);
        self.0.lock().unwrap().push(line);
    }
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}

impl Log {
    /// The lines at `level` that contain `text`.
    fn lines(&self, level: Level, text: &str) -> Vec<String> {
        let lines = self.0.lock().unwrap();
        lines
            .iter()
            .filter(|(at, line)| *at == level && line.contains(text))
            .map(|(_, line)| line.clone())
            .collect()
    }
}

struct Setup {
    discord: MockDiscord,
    worker: InteractionWorker,
    clock: Arc<dyn Clock>,
    log: Log,
    _logging: tracing::subscriber::DefaultGuard,
}

/// A worker whose first answers Discord answers with `callback`.
fn setup(callback: MockResponse, router: impl FnOnce(Router) -> Router) -> Setup {
    let log = Log::default();
    let logging = logs::set_default(log.clone());
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, callback);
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
    let router = router(Router::new(Arc::clone(&clock)));
    let worker = InteractionWorker::new(http, router, Arc::clone(&clock), tracker, config);
    Setup {
        discord,
        worker,
        clock,
        log,
        _logging: logging,
    }
}

impl Setup {
    async fn send(&self, body: &str) {
        let frame = format!(
            r#"{{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{{"id":"8","application_id":"3",
            "token":"tok","user":{{"id":"42","username":"u","discriminator":"0"}},{body}}}}}"#
        );
        self.worker.accept(InteractionFrame::new(
            0,
            Bytes::from(frame),
            self.clock.mono(),
            None,
        ));
        RealClock::new().sleep(Duration::from_secs(5)).await;
    }

    async fn command(&self, name: &str) {
        self.send(&format!(
            r#""type":2,"data":{{"id":"4","name":"{name}","type":1}}"#
        ))
        .await;
    }

    async fn click(&self, custom_id: &str) {
        self.send(&format!(
            r#""type":3,"message":{{"id":"9"}},"data":{{"custom_id":"{custom_id}","component_type":2}}"#
        ))
        .await;
    }
}

async fn ping(interaction: IncomingInteraction) -> Result {
    let responder = &interaction.responder;
    responder.reply(Reply::new().content("Pong!")).await?;
    Ok(())
}

async fn silent(_: IncomingInteraction) -> Result {
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_first_answer_that_is_too_late_is_a_warning_once_per_handler() {
    let late = async |interaction: IncomingInteraction| {
        RealClock::new().sleep(Duration::from_secs(4)).await;
        ping(interaction).await
    };
    let unknown = MockResponse::error(404, 10062, "Unknown interaction");
    let setup = setup(unknown, |router| router.command("report", late));
    setup.command("report").await;
    setup.command("report").await;
    let warnings = setup.log.lines(Level::WARN, "too late");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    for part in [
        "report",
        "4.0 s",
        "spawn_blocking",
        "/e/interaction-expired",
    ] {
        assert!(warnings[0].contains(part), "{part}: {warnings:?}");
    }
    assert_eq!(setup.log.lines(Level::DEBUG, "too late").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_second_copy_of_the_bot_is_noticed() {
    let taken = MockResponse::error(400, 40060, "Interaction has already been acknowledged.");
    let setup = setup(taken, |router| {
        router.command("ping", ping).command("other", ping)
    });
    setup.command("ping").await;
    setup.command("other").await;
    let warnings = setup.log.lines(Level::WARN, "second copy");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
}

#[tokio::test(start_paused = true)]
async fn a_missing_handler_is_named_once() {
    let setup = setup(MockResponse::no_content(), |router| {
        router.command("ping", ping)
    });
    for _ in 0..2 {
        setup.command("nope").await;
        setup.click("vote:private").await;
    }
    setup.click("rda:confirm:1").await;
    let commands = setup.log.lines(Level::WARN, "`nope`");
    assert_eq!(commands.len(), 1, "{commands:?}");
    assert!(commands[0].contains(".commands(..)"), "{commands:?}");
    let clicks = setup.log.lines(Level::INFO, "`vote`");
    assert_eq!(clicks.len(), 1, "{clicks:?}");
    assert!(clicks[0].contains(".components(..)"), "{clicks:?}");
    let everything = setup.log.0.lock().unwrap().clone();
    for (_, line) in everything {
        assert!(!line.contains("private"), "{line}");
        assert!(!line.contains("rda:confirm"), "{line}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_handler_that_does_not_answer_is_named_once() {
    let setup = setup(MockResponse::no_content(), |router| {
        router.command("silent", silent)
    });
    setup.command("silent").await;
    setup.command("silent").await;
    let warnings = setup.log.lines(Level::WARN, "without answering");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("silent"), "{warnings:?}");
}

#[tokio::test(start_paused = true)]
async fn the_cause_of_a_user_error_is_in_the_log_only() {
    let save = async |_: IncomingInteraction| -> Result {
        Err(std::io::Error::other("disk full")).user_context("The list could not be saved.")
    };
    let setup = setup(MockResponse::no_content(), |router| {
        router.command("save", save)
    });
    setup.command("save").await;
    let lines = setup.log.lines(Level::INFO, "could not be saved");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("disk full"), "{lines:?}");
    let shown = setup.discord.calls_to(Method::Post, CALLBACK)[0]
        .json()
        .to_string();
    assert!(!shown.contains("disk full"), "{shown}");
}

#[tokio::test(start_paused = true)]
async fn an_error_message_that_is_too_long_is_cut_and_shown() {
    let long = async |_: IncomingInteraction| -> Result { Err(Error::user("ü".repeat(3000))) };
    let setup = setup(MockResponse::no_content(), |router| {
        router.command("long", long)
    });
    setup.command("long").await;
    let calls = setup.discord.calls_to(Method::Post, CALLBACK);
    assert_eq!(calls.len(), 1, "the user sees something");
    let content = calls[0].json()["data"]["content"].clone();
    let content = content.as_str().unwrap();
    assert_eq!(content.chars().count(), 2000);
    assert!(content.starts_with("❌ ü") && content.ends_with('…'));
}

#[tokio::test(start_paused = true)]
async fn an_error_message_that_cannot_be_sent_is_logged() {
    let refuse = async |_: IncomingInteraction| -> Result { Err(Error::user("No.")) };
    let refused = MockResponse::error(400, 50035, "Invalid Form Body");
    let setup = setup(refused, |router| router.command("refuse", refuse));
    setup.command("refuse").await;
    let warnings = setup.log.lines(Level::WARN, "could not be sent");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("50035"), "{warnings:?}");
}

#[tokio::test(start_paused = true)]
async fn an_error_message_that_comes_too_late_gives_one_warning() {
    let refuse = async |_: IncomingInteraction| -> Result { Err(Error::user("No.")) };
    let unknown = MockResponse::error(404, 10062, "Unknown interaction");
    let setup = setup(unknown, |router| router.command("refuse", refuse));
    setup.command("refuse").await;
    assert_eq!(setup.log.lines(Level::WARN, "too late").len(), 1);
    let mut warnings = setup.log.lines(Level::WARN, "");
    // The interaction of the test is years old.
    warnings.retain(|line| !line.contains("system clock is off"));
    assert_eq!(warnings.len(), 1, "{warnings:?}");
}

#[tokio::test(start_paused = true)]
async fn a_handler_switched_off_after_panics_is_logged() {
    let crash = async |_: IncomingInteraction| -> Result { panic!("no row for {}", "user 7") };
    let setup = setup(MockResponse::no_content(), |router| {
        router.command("crash", crash)
    });
    for _ in 0..20 {
        // Within the minute that counts.
        setup.worker.accept(InteractionFrame::new(
            0,
            Bytes::from_static(
                br#"{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{"id":"8","application_id":"3",
                "token":"tok","user":{"id":"42","username":"u","discriminator":"0"},
                "type":2,"data":{"id":"4","name":"crash","type":1}}}"#,
            ),
            setup.clock.mono(),
            None,
        ));
        RealClock::new().sleep(Duration::from_millis(10)).await;
    }
    let panics = setup.log.lines(Level::WARN, "no row for user 7");
    assert_eq!(panics.len(), 20, "each panic says what it said");
    let off = setup.log.lines(Level::WARN, "switched off for 30 s");
    assert_eq!(off.len(), 1, "{off:?}");
    RealClock::new().sleep(Duration::from_secs(31)).await;
    setup.command("crash").await;
    assert_eq!(setup.log.lines(Level::INFO, "switched on again").len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_failing_subcommand_is_named_in_full() {
    let fail = async |_: IncomingInteraction| -> Result { Err(Error::internal("bug")) };
    let setup = setup(MockResponse::no_content(), |router| {
        router.command("mod", fail)
    });
    setup
        .send(
            r#""type":2,"data":{"id":"4","name":"mod","type":1,"options":[
            {"name":"warn","type":2,"options":[{"name":"add","type":1,"options":[]}]}]}"#,
        )
        .await;
    let warnings = setup.log.lines(Level::WARN, "the handler failed");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].contains(r#"handler="mod warn add""#),
        "{warnings:?}"
    );
}

mod missing_states {
    use rda::client::Client;
    use rda::event::Ready;
    use rda::interaction::component::ComponentCtx;
    use rda::interaction::ctx::{Ctx, State};
    use rda::interaction::modal::ModalCtx;
    use rda::interaction::view::Ui;
    use rda::plugin::{App, Plugin};

    use super::*;

    struct Db;
    struct Mailer;

    /// Opens the panel
    #[rda::command]
    async fn panel(ctx: Ctx, db: State<Db>, limit: Option<State<u32>>) -> Result {
        let _ = (ctx, db, limit);
        Ok(())
    }

    /// Sends a mail
    #[rda::command]
    async fn mail(ctx: Ctx, State(mailer): State<Mailer>, text: String) -> Result {
        let _ = (ctx, mailer, text);
        Ok(())
    }

    /// Tools for the staff
    #[rda::group(subcommands(mail))]
    struct staff;

    #[rda::component("page:{number}")]
    async fn page(ctx: ComponentCtx, number: u8, db: State<Db>) -> Result {
        let _ = (ctx, number, db);
        Ok(())
    }

    #[rda::modal("jump:{number}")]
    async fn jump(ctx: ModalCtx, number: u8, db: State<Db>) -> Result {
        let _ = (ctx, number, db);
        Ok(())
    }

    async fn on_ready(_: Ready, _: State<Db>) -> Result {
        Ok(())
    }

    /// Provides the database, registered after the handlers.
    struct Database;

    impl Plugin for Database {
        fn build(self, app: &mut App) -> Result {
            app.state(Db);
            Ok(())
        }
    }

    fn token() -> Token {
        Token::new("abc.def").unwrap()
    }

    #[test]
    fn a_state_that_nothing_provides_is_a_warning_at_build() {
        let log = Log::default();
        let _logging = crate::logs::set_default(log.clone());
        let _client = Client::builder(token())
            .commands((panel, staff))
            .components(page)
            .on(on_ready)
            .build()
            .expect("the bot can still start");
        let warnings = log.lines(Level::WARN, "cannot run");
        assert_eq!(warnings.len(), 4, "{warnings:?}");
        for (handler, state) in [
            ("the command `/panel`", "::Db`"),
            ("the command `/staff mail`", "::Mailer`"),
            ("the component `page:`", "::Db`"),
            ("the `Ready` handler", "::Db`"),
        ] {
            assert!(
                warnings
                    .iter()
                    .any(|line| line.contains(handler) && line.contains(state)),
                "{handler}: {warnings:?}"
            );
        }
    }

    #[derive(serde::Serialize, serde::Deserialize)]
    struct Poll;

    #[rda::view(persistent, remove_on_expiry)]
    impl Poll {
        fn render(&self, ui: &mut Ui<Self>) {
            ui.content("Which one?");
        }

        #[action]
        async fn pick(&mut self, _ctx: ComponentCtx) -> Result {
            Ok(())
        }
    }

    #[test]
    fn a_view_that_cannot_remove_its_components_is_a_warning_at_build() {
        let log = Log::default();
        let _logging = crate::logs::set_default(log.clone());
        let key = rda_rt::crypto::SigningKey::new('A', &[7; 32]).unwrap();
        let signer = rda_rt::crypto::CustomIdSigner::new(key, Arc::new(RealClock::new()));
        let _client = Client::builder(token())
            .view::<Poll>()
            .custom_id_signer(signer)
            .build()
            .expect("the bot can still start");
        let warnings = log.lines(Level::WARN, "`remove_on_expiry`");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(warnings[0].contains("::Poll`"), "{warnings:?}");
        assert!(warnings[0].contains("store(..)"), "{warnings:?}");
    }

    #[cfg(feature = "http-mode")]
    #[test]
    fn a_bot_over_http_warns_too() {
        let log = Log::default();
        let _logging = crate::logs::set_default(log.clone());
        let key = rda_rt::crypto::PublicKey::from_hex(&"ab".repeat(32)).unwrap();
        let _bot = rda::http_mode::HttpBot::builder(key)
            .commands(panel)
            .modals(jump)
            .build()
            .unwrap();
        let warnings = log.lines(Level::WARN, "cannot run");
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert!(warnings[0].contains("`/panel`"), "{warnings:?}");
        assert!(warnings[1].contains("the modal `jump:`"), "{warnings:?}");
    }

    #[test]
    fn a_state_that_a_later_plugin_provides_is_no_warning() {
        let log = Log::default();
        let _logging = crate::logs::set_default(log.clone());
        let _client = Client::builder(token())
            .commands((panel, staff))
            .components(page)
            .on(on_ready)
            .plugin(Database)
            .state(Mailer)
            .build()
            .unwrap();
        let warnings = log.lines(Level::WARN, "cannot run");
        assert!(warnings.is_empty(), "{warnings:?}");
    }
}

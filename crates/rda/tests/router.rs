//! The interaction router: routing, error presentation and the panic
//! breaker.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rda::__private::{InteractionWorker, WorkerConfig};
use rda::interaction::IncomingInteraction;
use rda::interaction::router::{ErrorCtx, Router};
use rda::{Result, bail};
use rda_base::metrics::{self, Registry};
use rda_base::time::{Clock, Wall};
use rda_gateway::shard::interaction::InteractionFrame;
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";

fn command(clock: &dyn Clock, name: &str) -> InteractionFrame {
    frame(
        clock,
        &format!(r#""type":2,"data":{{"id":"4","name":"{name}","type":1}}"#),
    )
}

fn click(clock: &dyn Clock, custom_id: &str) -> InteractionFrame {
    frame(
        clock,
        &format!(
            r#""type":3,"message":{{"id":"9"}},"data":{{"custom_id":"{custom_id}","component_type":2}}"#
        ),
    )
}

fn frame(clock: &dyn Clock, body: &str) -> InteractionFrame {
    let frame = format!(
        r#"{{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{{"id":"8","application_id":"3",
        "token":"tok","user":{{"id":"42","username":"u","discriminator":"0"}},{body}}}}}"#
    );
    InteractionFrame::new(0, Bytes::from(frame), clock.mono(), None)
}

async fn ban(_: IncomingInteraction) -> Result {
    bail!("You can't ban yourself.")
}

async fn parse(_: IncomingInteraction) -> Result {
    let number: u32 = "x".parse()?;
    let _ = number;
    Ok(())
}

async fn crash(_: IncomingInteraction) -> Result {
    panic!("handler bug");
}

async fn silent(_: IncomingInteraction) -> Result {
    Ok(())
}

async fn vote(interaction: IncomingInteraction) -> Result {
    let choice = interaction.core.custom_id.clone().unwrap_or_default();
    interaction
        .responder
        .reply(Reply::new().content(format!("voted {choice}")))
        .await?;
    Ok(())
}

struct Setup {
    discord: MockDiscord,
    worker: InteractionWorker,
    clock: Arc<dyn Clock>,
    metrics: Arc<Registry>,
}

fn setup(router: impl FnOnce(Router) -> Router) -> Setup {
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
    let metrics = Arc::new(Registry::new());
    assert!(http.attach_metrics(Arc::clone(&metrics) as _));
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let mut config = WorkerConfig::default();
    config.auto_defer = false;
    let router = router(Router::new(Arc::clone(&clock)));
    let worker = InteractionWorker::new(http, router, Arc::clone(&clock), tracker, config);
    Setup {
        discord,
        worker,
        clock,
        metrics,
    }
}

impl Setup {
    async fn send(&self, frame: InteractionFrame) -> String {
        let before = self.discord.calls_to(Method::Post, CALLBACK).len();
        self.worker.accept(frame);
        RealClock::new().sleep(Duration::from_millis(10)).await;
        let calls = self.discord.calls_to(Method::Post, CALLBACK);
        assert_eq!(calls.len(), before + 1, "one answer");
        String::from_utf8(calls[before].body.to_vec()).unwrap()
    }
}

#[tokio::test(start_paused = true)]
async fn errors_are_presented_by_kind() {
    let setup = setup(|router| {
        router
            .command("ban", ban)
            .command("parse", parse)
            .command("silent", silent)
            .component("vote:", vote)
            .component("vote:special", silent)
    });
    let clock = Arc::clone(&setup.clock);

    let user = setup.send(command(&*clock, "ban")).await;
    assert!(
        user.contains("❌ You can't ban yourself.") && user.contains(r#""flags":64"#),
        "{user}"
    );
    let internal = setup.send(command(&*clock, "parse")).await;
    assert!(
        internal.contains("Something went wrong (ref `"),
        "{internal}"
    );
    assert!(
        !internal.contains("invalid digit"),
        "no internal details: {internal}"
    );
    let missing = setup.send(command(&*clock, "silent")).await;
    assert!(missing.contains("nothing to show"), "{missing}");
    let unknown = setup.send(command(&*clock, "nope")).await;
    assert!(unknown.contains("isn't available"), "{unknown}");
    let voted = setup.send(click(&*clock, "vote:yes")).await;
    assert!(voted.contains("voted vote:yes"), "{voted}");
    let special = setup.send(click(&*clock, "vote:special")).await;
    assert!(
        special.contains("nothing to show"),
        "longest prefix wins: {special}"
    );
}

#[tokio::test(start_paused = true)]
async fn the_error_handler_can_answer_or_propagate() {
    let setup = setup(|router| {
        router
            .command("ban", ban)
            .command("parse", parse)
            .on_error(|ctx: ErrorCtx| async move {
                if ctx.error().is_user() {
                    return ctx.propagate();
                }
                let _ = ctx.reply(Reply::new().content("custom")).await;
                Ok(())
            })
    });
    let clock = Arc::clone(&setup.clock);
    assert!(setup.send(command(&*clock, "ban")).await.contains("❌"));
    assert!(
        setup
            .send(command(&*clock, "parse"))
            .await
            .contains("custom")
    );
}

#[tokio::test(start_paused = true)]
async fn an_error_handler_that_only_logs_leaves_nobody_waiting() {
    async fn deferred(interaction: IncomingInteraction) -> Result {
        interaction.responder.defer(true).await?;
        parse(interaction).await
    }
    let setup = setup(|router| {
        router
            .command("parse", parse)
            .command("deferred", deferred)
            .component("vote:", parse)
            .on_error(|_: ErrorCtx| async { Ok(()) })
    });
    let edited = MockResponse::json(200, r#"{"id": "9", "channel_id": "10"}"#);
    setup
        .discord
        .respond_always(Method::Patch, ORIGINAL, edited);
    let clock = Arc::clone(&setup.clock);

    let at_once = setup.send(command(&*clock, "parse")).await;
    assert!(at_once.contains("Something went wrong"), "{at_once}");
    let clicked = setup.send(click(&*clock, "vote:yes")).await;
    assert!(clicked.contains("Something went wrong"), "{clicked}");

    let placeholder = setup.send(command(&*clock, "deferred")).await;
    assert!(placeholder.contains(r#""type":5"#), "{placeholder}");
    let edits = setup.discord.calls_to(Method::Patch, ORIGINAL);
    assert_eq!(edits.len(), 1, "the placeholder is filled");
    let edit = String::from_utf8(edits[0].body.to_vec()).unwrap();
    assert!(edit.contains("Something went wrong"), "{edit}");
}

#[tokio::test(start_paused = true)]
async fn a_crashing_handler_is_switched_off_for_a_while() {
    let setup = setup(|router| router.command("crash", crash));
    let clock = Arc::clone(&setup.clock);
    let circuit = || {
        setup
            .metrics
            .value(metrics::HANDLER_CIRCUIT_OPEN, &["crash"])
    };
    for _ in 0..19 {
        let answer = setup.send(command(&*clock, "crash")).await;
        assert!(answer.contains("Something went wrong"), "{answer}");
    }
    assert_eq!(circuit(), None, "never open yet");
    let answer = setup.send(command(&*clock, "crash")).await;
    assert!(answer.contains("Something went wrong"), "{answer}");
    assert_eq!(circuit(), Some(1.0), "the 20th panic opens it");
    let off = setup.send(command(&*clock, "crash")).await;
    assert!(off.contains("temporarily unavailable"), "{off}");
    RealClock::new().sleep(Duration::from_secs(31)).await;
    let again = setup.send(command(&*clock, "crash")).await;
    assert!(
        again.contains("Something went wrong"),
        "back on after the cooldown: {again}"
    );
    assert_eq!(circuit(), Some(0.0), "closed again");
}

/// A registered command that answers with `answer`.
struct Answering(rda_model::command::CommandSpec, &'static str);

impl rda::interaction::command::Command for Answering {
    fn spec(&self) -> rda_model::command::CommandSpec {
        self.0.clone()
    }

    fn call(&self, interaction: IncomingInteraction) -> rda_base::rt::BoxFuture<'static, Result> {
        let answer = self.1;
        Box::pin(async move {
            interaction
                .responder
                .reply(Reply::new().content(answer))
                .await?;
            Ok(())
        })
    }
}

fn command_of_type(clock: &dyn Clock, name: &str, kind: u8) -> InteractionFrame {
    frame(
        clock,
        &format!(r#""type":2,"data":{{"id":"4","name":"{name}","type":{kind}}}"#),
    )
}

#[tokio::test(start_paused = true)]
async fn commands_of_different_kinds_share_a_name() {
    use rda_model::command::CommandSpec;

    let setup = setup(|router| {
        router
            .register(Answering(CommandSpec::slash("info", "Shows info"), "slash"))
            .register(Answering(CommandSpec::user("info"), "user menu"))
            .register(Answering(CommandSpec::message("info"), "message menu"))
    });
    let clock = Arc::clone(&setup.clock);
    let slash = setup.send(command_of_type(&*clock, "info", 1)).await;
    assert!(slash.contains(r#""content":"slash""#), "{slash}");
    let user = setup.send(command_of_type(&*clock, "info", 2)).await;
    assert!(user.contains(r#""content":"user menu""#), "{user}");
    let message = setup.send(command_of_type(&*clock, "info", 3)).await;
    assert!(message.contains(r#""content":"message menu""#), "{message}");
}

#[tokio::test(start_paused = true)]
async fn a_handler_by_name_takes_every_kind() {
    let setup = setup(|router| router.command("vote", vote));
    let clock = Arc::clone(&setup.clock);
    for kind in [1, 2, 3] {
        let answer = setup.send(command_of_type(&*clock, "vote", kind)).await;
        assert!(answer.contains("voted"), "kind {kind}: {answer}");
    }
}

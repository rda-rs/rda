//! Middleware at the command, component and outgoing points, driven
//! through `TestBot`.

use std::sync::{Arc, Mutex};

use rda::interaction::Interaction;
use rda::interaction::component::ComponentCtx;
use rda::interaction::ctx::Ctx;
use rda::interaction::router::ErrorCtx;
use rda::middleware::{self, Middleware, Next, point};
use rda::{Error, Result};
use rda_http::builders::Reply;
use rda_test::bot::TestBot;

type Log = Arc<Mutex<Vec<String>>>;

fn entries(log: &Log) -> Vec<String> {
    log.lock().unwrap().clone()
}

/// A command middleware that logs around the rest of the chain.
fn around(log: &Log, name: &'static str) -> impl Middleware<point::Command> {
    let log = Arc::clone(log);
    middleware::command(move |ctx: Ctx, next: Next<point::Command>| {
        let log = Arc::clone(&log);
        async move {
            log.lock().unwrap().push(format!("{name} before"));
            let result = next.run(ctx).await;
            log.lock().unwrap().push(format!("{name} after"));
            result
        }
    })
}

/// A route handler that logs and replies `text`.
fn answer(
    log: &Log,
    text: &'static str,
) -> impl Fn(Interaction) -> rda_base::rt::BoxFuture<'static, Result> + Send + Sync + 'static {
    let log = Arc::clone(log);
    move |interaction: Interaction| {
        let log = Arc::clone(&log);
        Box::pin(async move {
            log.lock().unwrap().push("handler".to_owned());
            interaction
                .responder
                .reply(Reply::new().content(text))
                .await?;
            Ok(())
        })
    }
}

async fn deny(_: Ctx) -> Result {
    Err(Error::user("Only moderators can do that."))
}

/// Shows the server's info
#[rda::command(check = deny)]
async fn info(ctx: Ctx) -> Result {
    ctx.reply("Server info").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn command_middleware_run_in_order_around_the_handler() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .middleware(around(&log, "first"))
            .middleware(around(&log, "second"))
            .command("ping", answer(&log, "Pong!"))
            .component("vote:", answer(&log, "Vote counted"))
    });

    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
    assert_eq!(
        entries(&log),
        [
            "first before",
            "second before",
            "handler",
            "second after",
            "first after"
        ]
    );

    log.lock().unwrap().clear();
    let out = bot.click("vote:yes", 77).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Vote counted"));
    assert_eq!(entries(&log), ["handler"], "clicks are not commands");
}

#[tokio::test(start_paused = true)]
async fn a_command_middleware_can_reject_a_use() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .middleware(around(&log, "outer"))
            .middleware(middleware::command(async |ctx: Ctx, next| {
                if ctx.user_id().get() == 666 {
                    return Err(Error::user("Commands are paused for you."));
                }
                next.run(ctx).await
            }))
            .command("ping", answer(&log, "Pong!"))
    });

    let out = bot.slash("ping").user(666).send().await;
    let reply = out.reply().unwrap();
    assert_eq!(reply.content(), Some("❌ Commands are paused for you."));
    assert!(reply.ephemeral());
    assert_eq!(
        entries(&log),
        ["outer before", "outer after"],
        "the handler did not run"
    );

    log.lock().unwrap().clear();
    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
    assert_eq!(entries(&log), ["outer before", "handler", "outer after"]);
}

#[tokio::test(start_paused = true)]
async fn command_middleware_run_outside_the_command_checks() {
    let log = Log::default();
    let bot = TestBot::new(|router| router.middleware(around(&log, "outer")).register(info));

    let out = bot.slash("info").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ Only moderators can do that.")
    );
    assert_eq!(entries(&log), ["outer before", "outer after"]);
}

/// A component middleware with configuration, as its own type.
struct Locked {
    suffix: &'static str,
    log: Log,
}

impl Middleware<point::Component> for Locked {
    async fn call(&self, ctx: ComponentCtx, next: Next<point::Component>) -> Result {
        self.log
            .lock()
            .unwrap()
            .push(format!("clicked {}", ctx.custom_id()));
        if ctx.custom_id().ends_with(self.suffix) {
            // Stops quietly, without an answer.
            return Ok(());
        }
        next.run(ctx).await
    }
}

#[tokio::test(start_paused = true)]
async fn component_middleware_see_and_can_stop_clicks() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .middleware(Locked {
                suffix: ":locked",
                log: Arc::clone(&log),
            })
            .component("vote:", answer(&log, "Vote counted"))
            .command("ping", answer(&log, "Pong!"))
    });

    let out = bot.click("vote:yes", 77).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Vote counted"));
    assert_eq!(entries(&log), ["clicked vote:yes", "handler"]);

    log.lock().unwrap().clear();
    let out = bot.click("vote:locked", 77).send().await;
    assert_eq!(entries(&log), ["clicked vote:locked"], "no handler");
    let reply = out.reply().unwrap();
    assert!(
        reply.ephemeral(),
        "the unanswered click gets the short note"
    );
    assert_ne!(reply.content(), Some("Vote counted"));

    log.lock().unwrap().clear();
    let _ = bot.slash("ping").send().await;
    assert_eq!(entries(&log), ["handler"], "commands are not clicks");
}

#[tokio::test(start_paused = true)]
async fn outgoing_middleware_change_replies_in_order() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .middleware(middleware::outgoing(async |reply: Reply, next| {
                next.run(reply.content("from the first")).await
            }))
            .middleware(middleware::outgoing(async |reply: Reply, next| {
                // Runs after the first one: its change wins.
                next.run(reply.content("from the second").ephemeral()).await
            }))
            .command("ping", answer(&log, "Pong!"))
    });

    let out = bot.slash("ping").send().await;
    let reply = out.reply().unwrap();
    assert_eq!(reply.content(), Some("from the second"));
    assert!(reply.ephemeral());
}

#[tokio::test(start_paused = true)]
async fn an_outgoing_middleware_can_stop_a_reply() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .middleware(middleware::outgoing(async |reply: Reply, next| {
                if reply == Reply::new().content("secret") {
                    return Err(Error::user("That message can't be sent."));
                }
                next.run(reply).await
            }))
            .command("leak", answer(&log, "secret"))
            .command("ping", answer(&log, "Pong!"))
    });

    // The handler's reply is stopped; its error, a user error, gets the
    // default answer, which passes.
    let out = bot.slash("leak").send().await;
    assert_eq!(out.responses().len(), 1);
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ That message can't be sent.")
    );

    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
}

/// Waits longer than any limit below.
#[rda::command]
async fn slow(ctx: Ctx) -> rda::Result {
    let clock = std::sync::Arc::clone(ctx.http().clock());
    clock.sleep(std::time::Duration::from_secs(60)).await;
    ctx.reply("done").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_timeout_middleware_stops_slow_commands() {
    use rda::middleware::{LogCommands, Timeout};

    let kinds = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&kinds);
    let bot = TestBot::new(move |router| {
        router
            .middleware(LogCommands)
            .middleware(Timeout(std::time::Duration::from_secs(2)))
            .on_error(move |error: ErrorCtx| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock()
                        .unwrap()
                        .push(format!("{:?}", error.error().kind()));
                    error.propagate()
                }
            })
            .register(slow)
    });
    let out = bot.slash("slow").send().await;
    let content = out.reply().unwrap().content().unwrap().to_owned();
    assert!(content.contains("Something went wrong"), "{content}");
    let kinds = kinds.lock().unwrap();
    assert_eq!(kinds.len(), 1);
    assert!(kinds[0].starts_with("Timeout"), "{kinds:?}");
}

//! Error handlers and middleware per scope, and handler timeouts reaching
//! the error handlers, driven through `TestBot`.

use std::sync::{Arc, Mutex};

use rda::error::ErrorKind;
use rda::interaction::Interaction;
use rda::interaction::ctx::Ctx;
use rda::interaction::router::{ErrorCtx, ErrorHandler};
use rda::interaction::scope::Scope;
use rda::middleware::{self, Middleware, Next, point};
use rda::{Error, Result};
use rda_http::builders::Reply;
use rda_test::bot::TestBot;

type Log = Arc<Mutex<Vec<String>>>;

fn entries(log: &Log) -> Vec<String> {
    log.lock().unwrap().clone()
}

/// A handler that never finishes on its own.
async fn stuck(_: Interaction) -> Result {
    std::future::pending::<()>().await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_timed_out_handler_reaches_the_error_handler() {
    let log = Log::default();
    let seen = Arc::clone(&log);
    let bot = TestBot::new(move |router| {
        router
            .command("export", stuck)
            .on_error(move |ctx: ErrorCtx| {
                let seen = Arc::clone(&seen);
                async move {
                    if let ErrorKind::Timeout { limit } = ctx.error().kind() {
                        seen.lock()
                            .unwrap()
                            .push(format!("timeout after {limit:?}"));
                        ctx.responder()
                            .reply(Reply::new().content("The export took too long."))
                            .await?;
                        return Ok(());
                    }
                    ctx.propagate()
                }
            })
    });

    let out = bot.slash("export").send().await;
    assert_eq!(entries(&log), ["timeout after 840s"]);
    let last = out.replies().last().unwrap();
    assert_eq!(last.content(), Some("The export took too long."));
}

#[tokio::test(start_paused = true)]
async fn a_timeout_without_an_error_handler_gets_the_default_answer() {
    let bot = TestBot::new(|router| router.command("export", stuck));
    let out = bot.slash("export").send().await;
    let last = out.replies().last().unwrap();
    assert!(
        last.content().unwrap().starts_with("Something went wrong"),
        "{:?}",
        last.content()
    );
}

async fn failing(_: Interaction) -> Result {
    Err(Error::user("Not now."))
}

#[tokio::test(start_paused = true)]
async fn a_panicking_error_handler_falls_back_to_the_default_answer() {
    let bot = TestBot::new(|router| {
        router
            .command("report", failing)
            .command("ping", async |interaction: Interaction| {
                interaction
                    .responder
                    .reply(Reply::new().content("Pong!"))
                    .await?;
                Ok(())
            })
            .on_error(async |_: ErrorCtx| -> Result { panic!("error handler bug") })
    });

    let out = bot.slash("report").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("❌ Not now."));
    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
}

#[tokio::test(start_paused = true)]
async fn an_error_handler_failing_by_itself_leaves_the_original_error() {
    let bot = TestBot::new(|router| {
        router
            .command("report", failing)
            .on_error(async |_: ErrorCtx| Err(Error::internal("the log store is down")))
    });

    let out = bot.slash("report").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("❌ Not now."));
}

/// An error handler that logs `name` and hands the error on.
fn passing(log: &Log, name: &'static str) -> impl ErrorHandler {
    let log = Arc::clone(log);
    move |ctx: ErrorCtx| {
        let log = Arc::clone(&log);
        async move {
            let message = ctx.error().user_message().unwrap_or("?").to_owned();
            log.lock().unwrap().push(format!("{name}: {message}"));
            ctx.propagate()
        }
    }
}

/// An error handler that logs `name` and answers `text`.
fn answering(log: &Log, name: &'static str, text: &'static str) -> impl ErrorHandler {
    let log = Arc::clone(log);
    move |ctx: ErrorCtx| {
        let log = Arc::clone(&log);
        async move {
            log.lock().unwrap().push(name.to_owned());
            ctx.responder().reply(Reply::new().content(text)).await?;
            Ok(())
        }
    }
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

#[tokio::test(start_paused = true)]
async fn a_scoped_error_handler_covers_the_scope_only() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .scoped(
                Scope::new().on_error(answering(&log, "plugin", "Reports are offline.")),
                |router| router.command("report", failing),
            )
            .command("ping", failing)
    });

    let out = bot.slash("report").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Reports are offline."));
    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("❌ Not now."));
    assert_eq!(entries(&log), ["plugin"]);
}

#[tokio::test(start_paused = true)]
async fn nested_scopes_wrap_middleware_and_errors_in_order() {
    let log = Log::default();
    let outer = Scope::new()
        .middleware(around(&log, "outer"))
        .on_error(passing(&log, "outer"));
    let inner = Scope::new()
        .middleware(around(&log, "inner"))
        .on_error(passing(&log, "inner"));
    let bot = TestBot::new(|router| {
        router
            .middleware(around(&log, "global"))
            .on_error(passing(&log, "global"))
            .scoped(outer, |router| {
                router.scoped(inner, |router| router.command("report", failing))
            })
    });

    let out = bot.slash("report").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("❌ Not now."));
    assert_eq!(
        entries(&log),
        [
            "global before",
            "outer before",
            "inner before",
            "inner after",
            "outer after",
            "global after",
            "inner: Not now.",
            "outer: Not now.",
            "global: Not now.",
        ]
    );
}

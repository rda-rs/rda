//! Error handlers and middleware per scope, and handler timeouts reaching
//! the error handlers, driven through `TestBot`.

use std::sync::{Arc, Mutex};

use rda::error::ErrorKind;
use rda::interaction::Interaction;
use rda::interaction::router::ErrorCtx;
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

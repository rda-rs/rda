//! Middleware driven through `TestBot`.

use std::sync::{Arc, Mutex};

use rda::interaction::Interaction;
use rda::middleware;
use rda::{Error, Result};
use rda_http::builders::Reply;
use rda_test::bot::TestBot;

type Log = Arc<Mutex<Vec<String>>>;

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

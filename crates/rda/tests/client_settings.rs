//! Settings of `ClientBuilder` that show only in a running bot.
#![cfg(all(
    feature = "gateway",
    feature = "framework",
    not(target_arch = "wasm32")
))]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda::error::ErrorKind;
use rda::interaction::router::ErrorCtx;
use rda::prelude::*;
use rda_test::client::TestClient;

/// Waits longer than any limit below
#[command]
async fn slow(ctx: Ctx) -> Result {
    let clock = Arc::clone(ctx.http().clock());
    clock.sleep(Duration::from_secs(3600)).await;
    ctx.reply("done").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_command_is_stopped_at_the_limit_of_the_builder() {
    for (set, wanted) in [(None, 14 * 60), (Some(120), 120)] {
        let limits = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&limits);
        let bot = TestClient::start(move |client| {
            let client = client.commands(slow).on_error(move |failed: ErrorCtx| {
                if let ErrorKind::HandlerTimeout { limit, .. } = failed.error().kind() {
                    seen.lock().unwrap().push(*limit);
                }
                async move { failed.propagate() }
            });
            match set {
                Some(limit) => client.interaction_timeout(Duration::from_secs(limit)),
                None => client,
            }
        })
        .await;
        bot.slash("slow").deliver();
        bot.advance(Duration::from_secs(wanted + 1)).await;
        assert_eq!(*limits.lock().unwrap(), [Duration::from_secs(wanted)]);
        bot.stop().await;
    }
}

//! `#[rda::test]`: async tests on a paused clock.

#![cfg(feature = "gateway")]

use std::time::Duration;

use rda::interaction::ctx::Ctx;
use rda_base::time::Clock as _;
use rda_rt::tokio::RealClock;
use rda_test::bot::TestBot;

/// Answers with a pong
#[rda::command]
async fn ping(ctx: Ctx) -> rda::Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

#[rda::test]
async fn a_test_runs_on_a_paused_clock() {
    let clock = RealClock::new();
    let start = clock.mono();
    // An hour passes at once: the clock moves only when every task waits.
    clock.sleep(Duration::from_secs(3600)).await;
    assert_eq!(clock.mono() - start, Duration::from_secs(3600));
}

#[rda::test]
async fn a_test_can_return_a_result() -> rda::Result {
    let bot = TestBot::new(|router| router.register(ping));
    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
    Ok(())
}

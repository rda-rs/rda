//! `ctx.blobs()` in a handler: large data beside the bot's store.

#![cfg(feature = "gateway")]

use std::sync::Arc;

use rda::prelude::*;
use rda_base::time::Wall;
use rda_rt::test::TestClock;
use rda_test::bot::TestBot;

/// Saves a note
#[command]
async fn save(ctx: Ctx, name: String, text: String) -> Result {
    ctx.blobs()?.put(&name, text).await?;
    ctx.reply("Saved").await?;
    Ok(())
}

/// Shows a note, or why it cannot be read
#[command]
async fn show(ctx: Ctx, name: String) -> Result {
    let read = async { Ok::<_, Error>(ctx.blobs()?.get(&name).await?) };
    let text = match read.await {
        Ok(Some(bytes)) => String::from_utf8_lossy(&bytes).into_owned(),
        Ok(None) => "Nothing there.".to_owned(),
        Err(error) => error.to_string(),
    };
    ctx.reply(text).await?;
    Ok(())
}

fn clock() -> Arc<TestClock> {
    Arc::new(TestClock::new(Wall::from_unix_millis(0)))
}

#[tokio::test(start_paused = true)]
async fn handlers_share_the_blobs_of_the_store() {
    let store = Store::in_memory_with_clock(clock());
    let shared = store.clone();
    let bot = TestBot::new(move |router| router.state(shared).register(save).register(show));
    assert_eq!(shown(&bot, "notes/1.txt").await, "Nothing there.");
    bot.slash("save")
        .option("name", "notes/1.txt")
        .option("text", "Hallo")
        .send()
        .await;
    assert_eq!(shown(&bot, "notes/1.txt").await, "Hallo");
    let info = store.blobs().unwrap().info("notes/1.txt").await.unwrap();
    assert_eq!(info.unwrap().size, 5);

    // A name from a member cannot lead out of the store.
    let refused = shown(&bot, "../bot.redb").await;
    assert!(refused.contains("cannot name a blob"), "{refused}");
}

#[tokio::test(start_paused = true)]
async fn a_bot_without_a_place_for_blobs_is_told_what_to_do() {
    let bot = TestBot::new(|router| router.register(show));
    let error = shown(&bot, "a").await;
    assert!(error.contains("ClientBuilder::store"), "{error}");

    let custom = Store::new(rda_store::Memory::new(clock()), clock());
    let bot = TestBot::new(move |router| router.state(custom).register(show));
    let error = shown(&bot, "a").await;
    assert!(error.contains("blobs_in"), "{error}");
}

/// What `/show` answers.
async fn shown(bot: &TestBot, name: &str) -> String {
    let out = bot.slash("show").option("name", name).send().await;
    out.reply().unwrap().content().unwrap().to_owned()
}

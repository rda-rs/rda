//! Per-guild settings on the in-memory store.

#![cfg(feature = "gateway")]

use std::sync::Arc;

use rda::config::{ConfigSection, GuildConfig};
use rda::interaction::ctx::Ctx;
use rda::store::Store;
use rda_base::time::{Clock, Wall};
use rda_model::id::GuildId;
use rda_rt::test::TestClock;
use rda_test::bot::TestBot;

const GUILD: u64 = 500;

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Greeting {
    text: String,
    #[serde(default)]
    count: u32,
}

impl ConfigSection for Greeting {
    const NAME: &'static str = "greeting";
}

fn store() -> Store {
    let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    Store::memory(clock)
}

/// Sets the greeting
#[rda::command]
async fn set_greeting(ctx: Ctx, mut config: GuildConfig<Greeting>, text: String) -> rda::Result {
    config
        .update(|greeting| {
            greeting.text = text.clone();
            greeting.count += 1;
        })
        .await?;
    ctx.reply("Saved").await?;
    Ok(())
}

/// Shows the greeting
#[rda::command]
async fn show_greeting(ctx: Ctx, config: GuildConfig<Greeting>) -> rda::Result {
    ctx.reply(format!("{} ({})", config.text, config.count))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn commands_read_and_write_their_guilds_settings() {
    let store = store();
    let shared = store.clone();
    let bot = TestBot::new(move |router| {
        router
            .state(shared)
            .register(set_greeting)
            .register(show_greeting)
    });

    let out = bot.slash("show_greeting").guild(GUILD).send().await;
    assert_eq!(out.reply().unwrap().content(), Some(" (0)"), "the default");

    bot.slash("set_greeting")
        .option("text", "Hallo")
        .guild(GUILD)
        .send()
        .await;
    let out = bot.slash("show_greeting").guild(GUILD).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Hallo (1)"));

    // Another guild has its own settings.
    let out = bot.slash("show_greeting").guild(GUILD + 1).send().await;
    assert_eq!(out.reply().unwrap().content(), Some(" (0)"));

    // Outside a guild the command refuses.
    let out = bot.slash("show_greeting").send().await;
    assert!(out.reply().unwrap().content().unwrap().starts_with("❌"));

    // The value is in the store, not only in the cache.
    let loaded = GuildConfig::<Greeting>::load(
        &store.clone().cache_for(std::time::Duration::ZERO),
        GuildId::new(GUILD).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(loaded.text, "Hallo");
}

#[tokio::test(start_paused = true)]
async fn concurrent_updates_keep_both_changes() {
    let store = store();
    let guild = GuildId::new(GUILD).unwrap();
    let mut first = GuildConfig::<Greeting>::load(&store, guild).await.unwrap();
    let mut second = GuildConfig::<Greeting>::load(&store, guild).await.unwrap();

    first.update(|greeting| greeting.count += 1).await.unwrap();
    // `second` still holds the old version: its save conflicts, and the
    // change runs again on the newer value.
    let mut runs = 0;
    second
        .update(|greeting| {
            runs += 1;
            greeting.count += 10;
        })
        .await
        .unwrap();
    assert_eq!(runs, 2);
    assert_eq!(second.count, 11);

    second.reset().await.unwrap();
    let fresh = GuildConfig::<Greeting>::load(&store, guild).await.unwrap();
    assert_eq!(*fresh, Greeting::default());
}

#[tokio::test(start_paused = true)]
async fn a_missing_store_is_reported() {
    let bot = TestBot::new(|router| router.register(show_greeting));
    let out = bot.slash("show_greeting").guild(GUILD).send().await;
    assert!(
        out.reply()
            .unwrap()
            .content()
            .unwrap()
            .starts_with("Something went wrong"),
        "an internal error, not shown in detail"
    );
}

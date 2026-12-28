//! Per-guild settings on the in-memory store.

#![cfg(feature = "gateway")]

use std::sync::Arc;

use rda::config::{ConfigSection, GuildConfig, GuildConfigs, SavedConfigs};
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
    Store::in_memory_with_clock(clock)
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
    // `second` still holds the old version: its change runs on the newer
    // value all the same.
    let mut runs = 0;
    second
        .update(|greeting| {
            runs += 1;
            greeting.count += 10;
        })
        .await
        .unwrap();
    assert_eq!(runs, 1, "on the newest value at once");
    assert_eq!(second.count, 11);

    second.reset().await.unwrap();
    let fresh = GuildConfig::<Greeting>::load(&store, guild).await.unwrap();
    assert_eq!(*fresh, Greeting::default());
}

/// [`Greeting`] as a newer build has it: with a field more.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct NewGreeting {
    text: String,
    #[serde(default)]
    count: u32,
    #[serde(default)]
    channels: Vec<u64>,
}

impl ConfigSection for NewGreeting {
    const NAME: &'static str = "greeting";
}

#[tokio::test(start_paused = true)]
async fn an_older_build_keeps_the_fields_it_does_not_know() {
    let store = store();
    let guild = GuildId::new(GUILD).unwrap();
    // A process of the old build has the settings in its cache already.
    let mut old = GuildConfig::<Greeting>::load(&store, guild).await.unwrap();
    let fresh = |store: &Store| store.clone().cache_for(std::time::Duration::ZERO);
    let mut new = GuildConfig::<NewGreeting>::load(&fresh(&store), guild)
        .await
        .unwrap();
    new.update(|greeting| {
        greeting.text = "Hallo".to_owned();
        greeting.channels = vec![7, 8];
    })
    .await
    .unwrap();

    old.update(|greeting| greeting.count = 3).await.unwrap();
    assert_eq!(old.text, "Hallo");
    let read = GuildConfig::<NewGreeting>::load(&fresh(&store), guild)
        .await
        .unwrap();
    assert_eq!(
        *read,
        NewGreeting {
            text: "Hallo".to_owned(),
            count: 3,
            channels: vec![7, 8]
        }
    );
}

/// Settings whose stored form left something out, and an older name of a
/// field.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Log {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    channel: Option<u64>,
    #[serde(default, alias = "muted")]
    quiet: std::collections::HashSet<u64>,
}

impl ConfigSection for Log {
    const NAME: &'static str = "log";
}

#[tokio::test(start_paused = true)]
async fn an_update_removes_what_the_type_itself_drops_or_renames() {
    let store = store();
    let guild = GuildId::new(GUILD).unwrap();
    let key = format!("rda:config:log:{GUILD}");
    let stored = br#"{"channel":5,"muted":[1,2,3,4,5,6,7,8,9],"later":{"a":1}}"#.to_vec();
    let kv = store.kv();
    kv.put(&key, stored, None, rda_store::Expect::Absent)
        .await
        .unwrap();
    let mut log = GuildConfig::<Log>::load(&store, guild).await.unwrap();
    log.update(|log| {
        log.channel = None;
        log.quiet.insert(10);
    })
    .await
    .unwrap();
    let bytes = kv.get(&key).await.unwrap().unwrap().value;
    let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json.get("channel"), None, "a cleared option stays cleared");
    assert_eq!(
        json.get("muted"),
        None,
        "the old name would read as a duplicate"
    );
    assert_eq!(json["quiet"].as_array().unwrap().len(), 10);
    assert_eq!(json["later"], serde_json::json!({"a": 1}));
}

/// Settings that had another name and another type for their channel.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Logging {
    channels: Vec<u64>,
}

impl ConfigSection for Logging {
    const NAME: &'static str = "logging";
    const FORMER_NAMES: &'static [&'static str] = &["logs", "log"];

    fn migrate(stored: &rda::model::raw::RawValue) -> Option<Self> {
        let channel = stored.get("channel")?.to_typed().ok()?;
        Some(Self {
            channels: vec![channel],
        })
    }
}

#[tokio::test(start_paused = true)]
async fn settings_are_found_under_a_former_name_and_in_a_former_form() {
    let store = store();
    let guild = GuildId::new(GUILD).unwrap();
    let kv = store.kv();
    let (old, new) = (
        format!("rda:config:log:{GUILD}"),
        format!("rda:config:logging:{GUILD}"),
    );
    kv.put(
        &old,
        br#"{"channel":5}"#.to_vec(),
        None,
        rda_store::Expect::Absent,
    )
    .await
    .unwrap();
    let mut logging = GuildConfig::<Logging>::load(&store, guild).await.unwrap();
    assert_eq!(logging.channels, [5]);
    logging.update(|log| log.channels.push(6)).await.unwrap();
    assert!(kv.get(&new).await.unwrap().is_some());
    // An older build still finds what it saved.
    let before = GuildConfig::<Log>::load(&store, guild).await.unwrap();
    assert_eq!(before.channel, Some(5));
    let fresh = store.clone().cache_for(std::time::Duration::ZERO);
    let read = GuildConfig::<Logging>::load(&fresh, guild).await.unwrap();
    assert_eq!(read.channels, [5, 6]);

    logging.reset().await.unwrap();
    assert!(kv.get(&old).await.unwrap().is_none());
    let read = GuildConfig::<Logging>::load(&fresh, guild).await.unwrap();
    assert_eq!(*read, Logging::default());

    // What neither parses nor converts still fails to load.
    kv.put(
        &new,
        br#"{"channel":"x"}"#.to_vec(),
        None,
        rda_store::Expect::Any,
    )
    .await
    .unwrap();
    let error = GuildConfig::<Logging>::load(&fresh, guild)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("`logging` settings"), "{error}");
}

#[test]
fn saved_settings_are_taken_out_also_under_a_former_name() {
    let json = br#"{"log":{"channel":5},"other":{},"logs":{"channel":6}}"#;
    let mut saved = rda::config::SavedConfigs::from_json(json).unwrap();
    assert!(saved.remove::<Logging>());
    assert!(!saved.remove::<Logging>());
    assert_eq!(saved.names().collect::<Vec<_>>(), ["other"]);
}

async fn greet(store: &Store, guild: GuildId, text: &str) {
    let mut greeting = GuildConfig::<Greeting>::load(store, guild).await.unwrap();
    greeting
        .update(|greeting| greeting.text = text.to_owned())
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn all_settings_of_a_guild_move_together() {
    let store = store();
    let configs = GuildConfigs::new()
        .with::<Greeting>()
        .with::<Logging>()
        .with::<Greeting>();
    assert_eq!(configs.names().collect::<Vec<_>>(), ["greeting", "logging"]);
    let (one, two) = (GuildId::new(1).unwrap(), GuildId::new(2).unwrap());
    assert!(configs.export(&store, one).await.unwrap().is_empty());

    greet(&store, one, "Hello").await;
    // Saved under the former name, in the former form.
    let old = br#"{"channel":5}"#.to_vec();
    let kv = store.kv();
    kv.put("rda:config:log:1", old, None, rda_store::Expect::Absent)
        .await
        .unwrap();
    let saved = configs.export(&store, one).await.unwrap();
    assert_eq!(
        saved.to_json(),
        r#"{"greeting":{"text":"Hello","count":0},"logging":{"channel":5}}"#
    );
    assert_eq!(saved.get::<Greeting>().unwrap().unwrap().text, "Hello");
    assert_eq!(saved.get::<Logging>().unwrap().unwrap().channels, [5]);

    // Read before, so in the cache.
    greet(&store, two, "Bye").await;
    let read = SavedConfigs::from_json(saved.to_json().as_bytes()).unwrap();
    assert_eq!(read, saved);
    configs.import(&store, two, &read).await.unwrap();
    let greeting = GuildConfig::<Greeting>::load(&store, two).await.unwrap();
    assert_eq!(greeting.text, "Hello");
    let logging = GuildConfig::<Logging>::load(&store, two).await.unwrap();
    assert_eq!(logging.channels, [5]);

    assert_eq!(configs.delete(&store, one).await.unwrap(), 2);
    assert_eq!(configs.delete(&store, one).await.unwrap(), 0);
    assert!(configs.export(&store, one).await.unwrap().is_empty());
    let left = GuildConfig::<Greeting>::load(&store, one).await.unwrap();
    assert_eq!(*left, Greeting::default());
    assert_eq!(configs.export(&store, two).await.unwrap(), saved);
}

#[tokio::test(start_paused = true)]
async fn settings_that_cannot_be_read_are_not_imported() {
    let store = store();
    let configs = GuildConfigs::new().with::<Greeting>().with::<Logging>();
    let guild = GuildId::new(GUILD).unwrap();
    greet(&store, guild, "Hello").await;
    let before = configs.export(&store, guild).await.unwrap();
    for (json, part) in [
        (
            r#"{"greeting":{"text":"Bye"},"logging":{"channel":"x"}}"#,
            "`logging`",
        ),
        (r#"{"greeting":{"text":"Bye"},"music":{}}"#, "`music`"),
    ] {
        let saved = SavedConfigs::from_json(json.as_bytes()).unwrap();
        let error = configs.import(&store, guild, &saved).await.unwrap_err();
        assert!(error.is_user());
        assert!(error.to_string().contains(part), "{error}");
        assert_eq!(configs.export(&store, guild).await.unwrap(), before);
    }
    for json in ["[]", "hello", ""] {
        let error = SavedConfigs::from_json(json.as_bytes()).unwrap_err();
        assert!(error.is_user());
    }
}

#[tokio::test(start_paused = true)]
async fn a_backup_from_before_a_renaming_is_imported() {
    let store = store();
    let configs = GuildConfigs::new().with::<Logging>();
    let guild = GuildId::new(GUILD).unwrap();
    let old =
        SavedConfigs::from_json(br#"{"log":{"channels":[4]},"logs":{"channels":[5]}}"#).unwrap();
    configs.import(&store, guild, &old).await.unwrap();
    let logging = GuildConfig::<Logging>::load(&store, guild).await.unwrap();
    assert_eq!(logging.channels, [5], "the newest name wins");

    let mut saved = old;
    assert_eq!(saved.get::<Logging>().unwrap().unwrap().channels, [5]);
    saved.set(&Logging { channels: vec![6] }).unwrap();
    assert_eq!(saved.to_json(), r#"{"logging":{"channels":[6]}}"#);
}

#[test]
fn saved_settings_are_part_of_other_data() {
    let mut saved = SavedConfigs::default();
    let greeting = |text: &str| Greeting {
        text: text.to_owned(),
        count: 1,
    };
    saved.set(&greeting("a")).unwrap();
    saved.set(&greeting("b")).unwrap();
    let json = serde_json::to_string(&[&saved]).unwrap();
    assert_eq!(json, r#"[{"greeting":{"text":"b","count":1}}]"#);
    let read: Vec<SavedConfigs> = serde_json::from_str(&json).unwrap();
    assert_eq!(read, [saved]);
    assert!(serde_json::from_str::<SavedConfigs>("3").is_err());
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

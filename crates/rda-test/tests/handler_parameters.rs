//! What handlers can take and ask for: optional extractors, the values of
//! tasks, one chosen value, shared drawing of a panel, a saved message.

#![cfg(all(feature = "gateway", feature = "cache"))]

use rda_model::interaction::InteractionCallbackType;
use std::sync::{Arc, Mutex};

use rda::context::FromContext;
use rda::interaction::ctx::Extract;
use rda::plugin::PluginToggles;
use rda::prelude::*;
use rda::resolve::Resolver;
use rda::tasks::TaskCtx;
use rda_base::time::{Clock, Wall};
use rda_http::route::Method;
use rda_rt::test::TestClock;
use rda_store::Expect;
use rda_test::bot::TestBot;
use rda_test::client::{TestClient, TestGuild};
use rda_test::mock::MockResponse;
use serde_json::json;

const GUILD: u64 = 500;
const MEMBER: &str = "/guilds/{guild_id}/members/{user_id}";
const ROLE: &str = "/guilds/{guild_id}/roles/{role_id}";
const CHANNEL: &str = "/channels/{channel_id}";
const USER: &str = "/users/{user_id}";

fn store() -> Store {
    let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    Store::in_memory_with_clock(clock)
}

fn guild_id() -> GuildId {
    GuildId::new(GUILD).unwrap()
}

/// The answer to `invocation`.
macro_rules! answer {
    ($invocation:expr) => {{
        let out = $invocation.send().await;
        let text = out.reply().expect("an answer").content().unwrap_or("");
        text.to_owned()
    }};
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Panel {
    message: Option<MessageRef>,
}

impl ConfigSection for Panel {
    const NAME: &'static str = "panel";
}

/// Tells whether there are settings
#[command]
async fn settings(ctx: Ctx, panel: Option<GuildConfig<Panel>>) -> Result {
    let known = if panel.is_some() { "settings" } else { "none" };
    ctx.reply(known).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_optional_parameter_is_absent_but_never_hides_a_failure() {
    let kept = store();
    let shared = kept.clone();
    let bot = TestBot::new(move |router| router.state(shared).register(settings));
    assert_eq!(answer!(bot.slash("settings").guild(GUILD)), "settings");
    assert_eq!(answer!(bot.slash("settings")), "none", "a direct message");

    // Saved settings that cannot be read: not the same as no settings.
    kept.kv()
        .put(
            &format!("rda:config:panel:{}", GUILD + 1),
            b"[broken".to_vec(),
            None,
            Expect::Any,
        )
        .await
        .unwrap();
    let broken = answer!(bot.slash("settings").guild(GUILD + 1));
    assert!(broken.contains("Something went wrong"), "{broken}");

    let bare = TestBot::new(|router| router.register(settings));
    let without_store = answer!(bare.slash("settings").guild(GUILD));
    assert_eq!(without_store, "none");
}

/// An extractor that asks Discord.
struct Boss;

impl Extract for Boss {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        let boss = UserId::new(9).unwrap();
        ctx.resolve().member(guild_id(), boss).await?;
        Ok(Self)
    }
}

/// Tells whether the boss is here
#[command(name = "boss")]
async fn find_boss(ctx: Ctx, boss: Option<Boss>) -> Result {
    ctx.reply(if boss.is_some() { "here" } else { "gone" })
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_optional_lookup_is_absent_only_when_discord_says_so() {
    let bot = TestBot::new(|router| router.register(find_boss));
    let unknown = MockResponse::error(404, 10007, "Unknown Member");
    bot.discord().respond(Method::Get, MEMBER, unknown);
    assert_eq!(answer!(bot.slash("boss").guild(GUILD)), "gone");
    let outage = MockResponse::error(500, 0, "Internal Server Error");
    bot.discord().respond_always(Method::Get, MEMBER, outage);
    let text = answer!(bot.slash("boss").guild(GUILD));
    assert!(text.contains("Something went wrong"), "{text}");
}

/// Looks for one of everything
#[command]
async fn find(ctx: Ctx) -> Result {
    let resolver = ctx.resolve();
    let member = resolver.find_member(guild_id(), UserId::new(9).unwrap());
    let member = member.await?.is_some();
    let role = resolver.find_role(guild_id(), RoleId::new(9).unwrap());
    let role = role.await?.is_some();
    let channel = resolver.find_channel(ChannelId::new(9).unwrap());
    let channel = channel.await?.is_some();
    let user = resolver.find_user(UserId::new(9).unwrap()).await?.is_some();
    ctx.reply(format!("{member} {role} {channel} {user}"))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn finding_something_that_is_gone_is_no_error() {
    let bot = TestBot::new(|router| router.register(find));
    let gone = [
        (MEMBER, 10007, "Unknown Member"),
        (ROLE, 10011, "Unknown Role"),
        (CHANNEL, 10003, "Unknown Channel"),
        (USER, 10013, "Unknown User"),
    ];
    for (route, code, message) in gone {
        let answer = MockResponse::error(404, code, message);
        bot.discord().respond_always(Method::Get, route, answer);
    }
    assert_eq!(answer!(bot.slash("find")), "false false false false");

    // The bot is not in the server: that says nothing about the member.
    let elsewhere = MockResponse::error(404, 10004, "Unknown Guild");
    bot.discord().respond_always(Method::Get, MEMBER, elsewhere);
    let text = answer!(bot.slash("find"));
    assert!(text.contains("Something went wrong"), "{text}");
}

struct Db {
    name: &'static str,
}

/// A bundle of what the tasks need.
struct Services {
    db: State<Db>,
}

impl FromContext for Services {
    fn from_context(ctx: &impl Context) -> Result<Self> {
        Ok(Self { db: ctx.state()? })
    }
}

type Notes = Arc<Mutex<Vec<String>>>;

/// Takes everything a task can take
#[task(every = hours(1), start_after = hours(1))]
async fn report(
    ctx: TaskCtx,
    State(notes): State<Notes>,
    cache: Arc<Cache>,
    resolver: Resolver,
    http: Http,
    services: Services,
    none: Option<State<u8>>,
    some: Option<State<Db>>,
) -> Result {
    assert!(none.is_none() && some.is_some());
    let guild = guild_id();
    let _ = (http.api(), ctx.scheduled_for());
    assert!(Arc::ptr_eq(&cache, &ctx.cache()?));
    let role = resolver.role(guild, guild.everyone_role()).await?;
    let name = cache.guild_name(guild).unwrap_or_default();
    let note = format!("{name} {} {}", role.name, services.db.name);
    notes.lock().unwrap().push(note);
    Ok(())
}

#[rda::test]
async fn a_task_takes_the_values_other_handlers_take() {
    let notes = Notes::default();
    let state = Arc::clone(&notes);
    let guild = TestGuild::new(GUILD).name("Harbour");
    let bot = TestClient::start_in([guild], |client| {
        client.tasks(report).state(state).state(Db { name: "db" })
    })
    .await;
    bot.run_task("report").await;
    assert_eq!(*notes.lock().unwrap(), ["Harbour @everyone db"]);
    bot.stop().await;
}

/// Takes the bot's own parameter type, by message too
#[command(prefix)]
async fn which(ctx: Ctx, services: Services, none: Option<State<u8>>) -> Result {
    let text = format!("{} {}", services.db.name, none.is_none());
    ctx.reply(text).await?;
    Ok(())
}

async fn joined(
    join: GuildMemberAdd,
    services: Services,
    notes: State<Notes>,
    none: Option<State<u8>>,
    some: Option<State<Db>>,
) -> Result {
    let there = (none.is_some(), some.is_some());
    let note = format!("{} {} {there:?}", join.user.id, services.db.name);
    notes.lock().unwrap().push(note);
    Ok(())
}

#[rda::test]
async fn one_implementation_serves_every_handler() {
    let bot = TestBot::new(|router| router.register(which).state(Db { name: "db" }));
    assert_eq!(answer!(bot.slash("which")), "db true");

    let notes = Notes::default();
    let state = Arc::clone(&notes);
    let bot = TestClient::start_in([TestGuild::new(GUILD)], |client| {
        client.on(joined).state(state).state(Db { name: "db" })
    })
    .await;
    bot.member_join(GUILD, 7).await;
    assert_eq!(*notes.lock().unwrap(), ["7 db (false, true)"]);
    bot.stop().await;
}

/// Sets a timer
#[command]
async fn timer(
    ctx: Ctx,
    #[option(desc = "How long", min = secs(10), max = days(1))] length: Duration,
    #[option(desc = "How long before", max = mins(5))] warning: Option<Duration>,
) -> Result {
    let warning = warning.map_or(0, |time| time.as_secs());
    ctx.reply(format!("{} {warning}", length.as_secs())).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_duration_has_a_shortest_and_a_longest_value() {
    let bot = TestBot::new(|router| router.register(timer));
    let of = |length: &str| bot.slash("timer").option("length", length);
    assert_eq!(answer!(of("1d")), "86400 0");
    assert_eq!(answer!(of("10s").option("warning", "5m")), "10 300");
    let short = answer!(of("9s"));
    assert!(short.contains("`length` must be at least 10"), "{short}");
    let long = answer!(of("25h"));
    assert!(long.contains("`length` must be at most 1"), "{long}");
    let warning = answer!(of("1h").option("warning", "6m"));
    assert!(warning.contains("`warning` must be at most 5"), "{warning}");
}

/// Asks for the cache
#[command]
async fn cached(ctx: Ctx) -> Result {
    let wrong = ctx.state::<Cache>().err().map(|error| error.to_string());
    let missing = ctx.cache().err().map(|error| error.to_string());
    let text = format!("{}|{}", wrong.unwrap(), missing.unwrap());
    ctx.reply(text).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_missing_cache_says_what_to_do() {
    let bot = TestBot::new(|router| router.register(cached));
    let text = answer!(bot.slash("cached"));
    let (wrong, missing) = text.split_once('|').unwrap();
    assert!(wrong.contains("take an `Arc<Cache>` parameter"), "{wrong}");
    assert!(missing.contains("the cache is off"), "{missing}");
}

#[component("color")]
async fn choose_color(ctx: ComponentCtx, SelectedOne(color): SelectedOne<u8>) -> Result {
    show(&ctx, &color.to_string()).await
}

#[component("maybe")]
async fn maybe(ctx: ComponentCtx, color: Option<SelectedOne<u8>>) -> Result {
    let text = color.map_or("no color".to_owned(), |color| color.0.to_string());
    show(&ctx, &text).await
}

#[modal("custom")]
async fn custom(ctx: ModalCtx) -> Result {
    show(&ctx, "custom").await
}

/// Draws the panel for a menu and a form.
async fn show(ctx: &impl CanUpdate, color: &str) -> Result {
    let may = ctx.user_permissions().is_some();
    ctx.update(format!("{color} {may}")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn one_chosen_value_and_one_drawing_function() {
    let bot = TestBot::new(|router| {
        router
            .register_component(choose_color)
            .register_component(maybe)
            .register_modal(custom)
    });
    let here = Permissions::SEND_MESSAGES;
    let out = bot
        .select("color", 900, &["3"])
        .guild(GUILD)
        .member_permissions(here)
        .send()
        .await;
    assert_eq!(
        out.responses()[0].callback_type(),
        Some(InteractionCallbackType::UpdateMessage),
        "an update"
    );
    assert_eq!(out.reply().unwrap().content(), Some("3 true"));
    assert_eq!(answer!(bot.select("maybe", 900, &["4"])), "4 false");
    assert_eq!(answer!(bot.select("maybe", 900, &[])), "no color false");
    let nothing = answer!(bot.select("color", 900, &[]));
    assert_eq!(nothing, "❌ Choose something first.");
    let form = bot.submit("custom", &[]).on_message(900);
    assert_eq!(answer!(form), "custom false");
}

#[tokio::test]
async fn settings_remember_a_message() {
    let store = store();
    let channel = ChannelId::new(80_351_110_224_678_912).unwrap();
    let mut message = MessageRef::new(channel, MessageId::new(7).unwrap()).with_guild(guild_id());
    message.flags = Some(MessageFlags::SUPPRESS_EMBEDS);
    let mut panel = GuildConfig::<Panel>::load(&store, guild_id())
        .await
        .unwrap();
    panel
        .update(|panel| panel.message = Some(message))
        .await
        .unwrap();

    let fresh = store.clone().cache_for(Duration::ZERO);
    let panel = GuildConfig::<Panel>::load(&fresh, guild_id()).await;
    let read = panel.unwrap().message.unwrap();
    message.flags = None;
    assert_eq!(read, message, "the IDs are kept, the flags are not");

    let json = json!({"channel_id": "1", "id": "2", "added_later": [1, {}]});
    let read: MessageRef = serde_json::from_value(json).unwrap();
    assert_eq!((read.id.get(), read.guild_id), (2, None));
    let incomplete = serde_json::from_value::<MessageRef>(json!({"id": "2"}));
    let error = incomplete.unwrap_err().to_string();
    assert!(error.contains("channel_id"), "{error}");
}

struct Levels;

impl Plugin for Levels {
    fn name(&self) -> &'static str {
        "levels"
    }

    fn build(self, app: &mut App<'_>) -> Result {
        app.toggleable(Toggle::Off).on(
            async |message: MessageCreate, State(notes): State<Notes>, ctx: EventCtx| {
                let guild = message.guild_id.unwrap();
                let on = ctx.plugin_enabled::<Levels>(guild).await?;
                let unknown = ctx.plugin_enabled::<Fixed>(guild).await;
                let unknown = unknown.unwrap_err().to_string();
                notes.lock().unwrap().push(format!("{on} {unknown}"));
                Ok(())
            },
        );
        Ok(())
    }
}

/// A plugin that is always on.
struct Fixed;

impl Plugin for Fixed {
    fn build(self, _: &mut App<'_>) -> Result {
        Ok(())
    }
}

#[rda::test]
async fn an_event_asks_whether_its_plugin_is_on() {
    let notes = Notes::default();
    let state = Arc::clone(&notes);
    let store = store();
    let switches = PluginToggles::new(&store);
    let guild = TestGuild::new(GUILD).channel(20, "general");
    let bot = TestClient::start_in([guild], |client| {
        client
            .store(store)
            .state(state)
            .plugin(Levels)
            .plugin(Fixed)
    })
    .await;
    bot.say(GUILD, 20, 7, "hi").await;
    switches.set("levels", guild_id(), true).await.unwrap();
    bot.say(GUILD, 20, 7, "hi").await;
    let notes = notes.lock().unwrap().clone();
    assert!(notes[0].starts_with("false "), "{notes:?}");
    assert!(notes[1].starts_with("true "), "{notes:?}");
    assert!(notes[0].contains("App::toggleable"), "{notes:?}");
    bot.stop().await;
}

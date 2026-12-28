//! Plugins: registration through `App`, setup errors, duplicate names,
//! dependencies and intents, and a plugin command answered end to end.

#![cfg(feature = "gateway")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rda::client::{BuildError, Client, ClientBuilder};
use rda::event::{GuildMemberAdd, MessageCreate};
use rda::interaction::ctx::{Ctx, State};
use rda::interaction::router::ErrorCtx;
use rda::middleware::{self, Middleware, Next, point};
use rda::plugin::{App, Plugin};
use rda::{Error, Result};
use rda_base::time::{Clock, Wall};
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::gateway::Intents;
use rda_model::id::GuildId;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::FakeGateway;
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::sync::oneshot;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;
const GUILD_COMMANDS: &str = "/applications/{application_id}/guilds/{guild_id}/commands";
const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";

fn builder() -> ClientBuilder {
    Client::builder(Token::new("test.token").unwrap())
}

fn problems(result: std::result::Result<Client, BuildError>) -> Vec<String> {
    result
        .expect_err("the setup is invalid")
        .problems()
        .to_vec()
}

/// Leveling settings, shared with the commands as state.
struct Leveling {
    xp_per_message: u32,
}

/// Shows your rank
#[rda::command]
async fn rank(ctx: Ctx, State(leveling): State<Leveling>) -> Result {
    ctx.reply(format!(
        "Rank 1, earning {} XP per message",
        leveling.xp_per_message
    ))
    .await?;
    Ok(())
}

/// Shows the top members
#[rda::command]
async fn leaderboard(ctx: Ctx) -> Result {
    ctx.reply("Nobody yet").await?;
    Ok(())
}

impl Plugin for Leveling {
    fn build(self, app: &mut App<'_>) -> Result {
        app.state(self)
            .commands((rank, leaderboard))
            .on(async |_: MessageCreate| Ok(()));
        Ok(())
    }
}

/// A plugin that refuses its settings.
struct Economy {
    currency: &'static str,
}

impl Plugin for Economy {
    fn build(self, _: &mut App<'_>) -> Result {
        if self.currency.is_empty() {
            return Err(Error::user("the currency name is empty"));
        }
        Ok(())
    }
}

/// A plugin that needs `Economy`.
struct Shop;

impl Plugin for Shop {
    fn name(&self) -> &'static str {
        "shop"
    }

    fn build(self, app: &mut App<'_>) -> Result {
        assert_eq!(app.name(), "shop");
        app.depends_on::<Economy>();
        Ok(())
    }
}

/// A second plugin that claims the name `shop`.
struct Store;

impl Plugin for Store {
    fn name(&self) -> &'static str {
        "shop"
    }

    fn build(self, _: &mut App<'_>) -> Result {
        Ok(())
    }
}

#[test]
fn a_plugin_registers_commands_state_and_handler_intents() {
    let client = builder()
        .plugin(Leveling { xp_per_message: 5 })
        .build()
        .unwrap();
    let names: Vec<_> = client.commands().iter().map(|spec| spec.name()).collect();
    assert_eq!(names, ["rank", "leaderboard"]);
    assert!(
        client.intents().contains(Intents::GUILD_MESSAGES),
        "the plugin's handler adds its intents"
    );
}

#[test]
fn closures_are_plugins() {
    let client = builder()
        .plugin_fn(|app: &mut App<'_>| {
            app.commands(leaderboard);
            Ok(())
        })
        .plugin_fn(|app: &mut App<'_>| {
            app.listen::<GuildMemberAdd>();
            Ok(())
        })
        .build()
        .expect("two closures in one function are not duplicates");
    assert_eq!(client.commands().len(), 1);
    assert!(client.intents().contains(Intents::GUILD_MEMBERS));
}

#[test]
fn a_failed_plugin_setup_surfaces_from_build() {
    let found = problems(builder().plugin(Economy { currency: "" }).build());
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("plugins::Economy"), "{}", found[0]);
    assert!(
        found[0].contains("the currency name is empty"),
        "{}",
        found[0]
    );
    assert!(
        builder()
            .plugin(Economy { currency: "coins" })
            .build()
            .is_ok()
    );
}

#[test]
fn two_plugins_with_the_same_name_are_a_build_error() {
    let found = problems(
        builder()
            .plugin(Economy { currency: "coins" })
            .plugin(Shop)
            .plugin(Store)
            .build(),
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].contains("`shop` is added more than once"),
        "{}",
        found[0]
    );

    let twice = problems(
        builder()
            .plugin(Leveling { xp_per_message: 1 })
            .plugin(Leveling { xp_per_message: 2 })
            .build(),
    );
    assert!(
        twice
            .iter()
            .any(|problem| problem.contains("Leveling` is added more than once")),
        "{twice:?}"
    );
}

#[test]
fn a_missing_dependency_names_both_plugins() {
    let found = problems(builder().plugin(Shop).build());
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("`shop` depends on"), "{}", found[0]);
    assert!(found[0].contains("plugins::Economy"), "{}", found[0]);

    builder()
        .plugin(Shop)
        .plugin(Economy { currency: "coins" })
        .build()
        .expect("a dependency added later counts");
}

#[test]
fn plugin_intents_are_combined_and_survive_intents() {
    let client = builder()
        .plugin_fn(|app: &mut App<'_>| {
            app.intents(Intents::GUILD_MESSAGES);
            Ok(())
        })
        .plugin_fn(|app: &mut App<'_>| {
            app.intents(Intents::GUILD_MESSAGE_REACTIONS)
                .plugin_fn(|nested: &mut App<'_>| {
                    nested.intents(Intents::DIRECT_MESSAGES);
                    Ok(())
                });
            Ok(())
        })
        .intents(Intents::GUILDS)
        .build()
        .unwrap();
    assert_eq!(
        client.intents(),
        Intents::GUILDS
            | Intents::GUILD_MESSAGES
            | Intents::GUILD_MESSAGE_REACTIONS
            | Intents::DIRECT_MESSAGES
    );
}

#[test]
fn intents_can_be_left_out_whoever_asks() {
    let client = builder()
        .on(async |_: rda::event::MessageDelete| Ok(()))
        .plugin_fn(|app: &mut App<'_>| {
            app.intents(Intents::DIRECT_MESSAGES);
            Ok(())
        })
        .without_intents(Intents::DIRECT_MESSAGES)
        .build()
        .unwrap();
    assert!(client.intents().contains(Intents::GUILD_MESSAGES));
    assert!(!client.intents().contains(Intents::DIRECT_MESSAGES));
}

#[test]
fn plugins_may_give_their_tasks_the_same_name() {
    use rda::tasks::{TaskOptions, Tasks};

    struct Quotes;
    impl Plugin for Quotes {
        fn name(&self) -> &'static str {
            "a_name_that_is_much_too_long::to_stand::before_a_task::quotes"
        }
        fn build(self, app: &mut App<'_>) -> Result {
            app.tasks(forget());
            Ok(())
        }
    }
    fn forget() -> Tasks {
        let every = TaskOptions::every(Duration::from_secs(60));
        Tasks::new().add("forget", every, async |_| Ok(()))
    }
    let client = builder().tasks(forget()).plugin(Quotes).build().unwrap();
    let tasks = client.tasks();
    assert!(tasks.get("forget").is_some());
    assert!(
        tasks
            .get("to_stand::before_a_task::quotes:forget")
            .is_some()
    );
}

/// Runs `client` against a fake gateway and Discord, uses the slash
/// commands `names` one after the other as user 7, and returns the body
/// of each interaction's first callback.
async fn answers(client: Client, names: &[&str]) -> Vec<String> {
    answers_in(client, names, None).await
}

/// [`answers`], sent from guild `guild` when it is set.
async fn answers_in(client: Client, names: &[&str], guild: Option<u64>) -> Vec<String> {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond_always(Method::Get, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(Method::Put, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let bot_gateway = format!(
        r#"{{"url": "{}", "shards": 1, "session_start_limit":
            {{"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 1}}}}"#,
        gateway.url()
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, bot_gateway),
    );
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("test.token").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn({
        let client = client.clone();
        async move {
            rda::__private::serve_client(&client, http, tracker, async {
                let _ = stopped.await;
            })
            .await
        }
    });
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();

    let clock = RealClock::new();
    let user = r#"{"id": "7", "username": "tester", "discriminator": "0"}"#;
    let who = match guild {
        Some(guild) => format!(
            r#""guild_id": "{guild}", "member": {{"user": {user}, "roles": [],
            "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false, "flags": 0,
            "pending": false, "permissions": "0"}}"#
        ),
        None => format!(r#""user": {user}"#),
    };
    for (index, name) in names.iter().enumerate() {
        // `modal <custom ID>` submits a modal; anything else is a slash
        // command's name.
        let (kind, data) = match name.strip_prefix("modal ") {
            Some(custom_id) => (
                5,
                format!(r#"{{"custom_id": "{custom_id}", "components": []}}"#),
            ),
            None => (2, format!(r#"{{"id": "11", "name": "{name}", "type": 1}}"#)),
        };
        let interaction = format!(
            r#"{{"id": "{}", "application_id": "3", "type": {kind}, "token": "tok", "channel_id": "10",
            "version": 1, {who}, "data": {data}}}"#,
            50 + index
        );
        connection
            .dispatch("INTERACTION_CREATE", &interaction)
            .await
            .unwrap();
        timeout(LIMIT, async {
            while discord.calls_to(Method::Post, CALLBACK).len() <= index {
                clock.sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("`/{name}` is answered"));
    }
    let bodies = discord
        .calls_to(Method::Post, CALLBACK)
        .iter()
        .map(|call| String::from_utf8_lossy(&call.body).into_owned())
        .collect();

    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
    bodies
}

#[tokio::test]
async fn the_bot_answers_a_plugin_command() {
    let client = builder()
        .plugin(Leveling { xp_per_message: 5 })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();

    let bodies = answers(client, &["rank"]).await;
    assert!(
        bodies[0].contains("Rank 1, earning 5 XP per message"),
        "the command reads the plugin's state"
    );
}

/// Pays out daily coins
#[rda::command]
async fn daily(_ctx: Ctx) -> Result {
    Err(Error::internal("the bank is offline"))
}

/// Shows the weather
#[rda::command]
async fn weather(_ctx: Ctx) -> Result {
    Err(Error::internal("the forecast service is offline"))
}

/// A command middleware that counts the uses it sees in `seen`.
fn counting(seen: &Arc<AtomicUsize>) -> impl Middleware<point::Command> {
    let seen = Arc::clone(seen);
    middleware::command(move |ctx: Ctx, next: Next<point::Command>| {
        seen.fetch_add(1, Ordering::Relaxed);
        next.run(ctx)
    })
}

#[tokio::test]
async fn a_plugin_error_handler_and_middleware_cover_its_commands_only() {
    let seen = Arc::new(AtomicUsize::new(0));
    let plugin_seen = Arc::clone(&seen);
    let client = builder()
        .plugin_fn(move |app: &mut App<'_>| {
            app.commands(daily)
                .middleware(counting(&plugin_seen))
                .on_error(async |ctx: ErrorCtx| {
                    ctx.reply(Reply::new().content("The economy is closed today."))
                        .await?;
                    Ok(())
                });
            Ok(())
        })
        .commands(weather)
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();

    let bodies = answers(client, &["daily", "weather"]).await;
    assert!(
        bodies[0].contains("The economy is closed today."),
        "{}",
        bodies[0]
    );
    assert!(
        bodies[1].contains("Something went wrong"),
        "another command gets the default answer: {}",
        bodies[1]
    );
    assert_eq!(
        seen.load(Ordering::Relaxed),
        1,
        "the plugin's middleware ran for its own command only"
    );
}

/// Two plugins that need each other.
struct Chicken;
struct Egg;

impl Plugin for Chicken {
    fn name(&self) -> &'static str {
        "chicken"
    }

    fn build(self, app: &mut App<'_>) -> Result {
        app.depends_on::<Egg>();
        Ok(())
    }
}

impl Plugin for Egg {
    fn name(&self) -> &'static str {
        "egg"
    }

    fn build(self, app: &mut App<'_>) -> Result {
        app.depends_on::<Chicken>();
        Ok(())
    }
}

#[test]
fn circular_dependencies_are_refused() {
    let error = builder().plugin(Chicken).plugin(Egg).build().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("depend on each other in a circle (chicken → egg → chicken)"),
        "{error}"
    );
}

/// Plays music
#[rda::command]
async fn play(ctx: Ctx) -> Result {
    ctx.reply("Playing").await?;
    Ok(())
}

/// Saves the submitted playlist
#[rda::modal("playlist:{id}")]
async fn playlist_saved(ctx: rda::interaction::modal::ModalCtx, id: u64) -> Result {
    ctx.reply(format!("Saved playlist {id}")).await?;
    Ok(())
}

/// A plugin that servers can switch off.
struct Music;

impl Plugin for Music {
    fn name(&self) -> &'static str {
        "music"
    }

    fn build(self, app: &mut App<'_>) -> Result {
        app.toggleable(rda::plugin::Toggle::On)
            .commands(play)
            .modals(playlist_saved);
        Ok(())
    }
}

#[tokio::test]
async fn a_toggleable_plugin_can_be_turned_off_per_guild() {
    use rda::plugin::PluginToggles;
    use rda::store::Store;

    let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    let store = Store::in_memory_with_clock(clock);
    let toggles = PluginToggles::new(&store);
    toggles
        .set("music", GuildId::new(500).unwrap(), false)
        .await
        .unwrap();

    let client = || {
        builder()
            .store(store.clone())
            .plugin(Music)
            .dev_guild(GuildId::new(1).unwrap())
            .build()
            .unwrap()
    };
    let off = answers_in(client(), &["play", "modal playlist:4"], Some(500)).await;
    assert!(off[0].contains("turned off in this server"), "{}", off[0]);
    assert!(
        off[1].contains("turned off in this server"),
        "modal submissions are gated too: {}",
        off[1]
    );
    let elsewhere = answers_in(client(), &["play", "modal playlist:4"], Some(501)).await;
    assert!(elsewhere[0].contains("Playing"), "{}", elsewhere[0]);
    assert!(
        elsewhere[1].contains("Saved playlist 4"),
        "{}",
        elsewhere[1]
    );
    let dm = answers(client(), &["play"]).await;
    assert!(dm[0].contains("Playing"), "outside guilds it always runs");
}

#[rda::command]
/// Names what can be used here
async fn menu(ctx: Ctx) -> Result {
    let names: Vec<String> = ctx
        .available_commands()
        .await?
        .into_iter()
        .map(|command| {
            format!(
                "{} by {}",
                command.name,
                command.plugin.unwrap_or("the bot")
            )
        })
        .collect();
    ctx.reply(names.join(", ")).await?;
    Ok(())
}

#[tokio::test]
async fn help_leaves_out_the_commands_of_a_plugin_that_is_off() {
    use rda::plugin::PluginToggles;
    use rda::store::Store;

    let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    let store = Store::in_memory_with_clock(clock);
    PluginToggles::new(&store)
        .set("music", GuildId::new(500).unwrap(), false)
        .await
        .unwrap();
    let client = || {
        builder()
            .store(store.clone())
            .plugin(Music)
            .commands((menu, rda::builtins::help()))
            .dev_guild(GuildId::new(1).unwrap())
            .build()
            .unwrap()
    };
    let off = answers_in(client(), &["help", "menu"], Some(500)).await;
    assert!(!off[0].contains("play"), "{}", off[0]);
    assert!(off[0].contains("menu"), "{}", off[0]);
    assert!(
        off[1].contains("help by the bot, menu by the bot"),
        "{}",
        off[1]
    );
    let on = answers_in(client(), &["help", "menu"], Some(501)).await;
    assert!(on[0].contains("play"), "{}", on[0]);
    assert!(on[1].contains("play by music"), "{}", on[1]);
}

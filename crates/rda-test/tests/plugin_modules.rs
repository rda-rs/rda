//! Plugins as modules of one bot: Views, flows, translations, subcommands,
//! shared values and event handlers that belong to a plugin, what a plugin
//! needs, and switching plugins on and off.

#![cfg(all(feature = "gateway", feature = "cache", feature = "flows"))]

use std::sync::{Arc, Mutex};

use rda::client::{BuildError, Client, ClientBuilder};
use rda::config::{ConfigSection, GuildConfig};
use rda::event::{EventCtx, EventErrorCtx, GuildMemberAdd, MessageCreate};
use rda::flow::{FlowBuilder, FlowDef};
use rda::i18n::Locales;
use rda::plugin::{PluginToggles, Toggle};
use rda::prelude::*;
use rda_base::time::{Clock, Wall};
use rda_model::secret::Token;
use rda_rt::crypto::{CustomIdSigner, SigningKey};
use rda_rt::test::TestClock;
use rda_rt::tokio::RealClock;
use rda_test::bot::TestOutcome;
use rda_test::client::TestClient;
use serde::{Deserialize, Serialize};
use serde_json::Value;

const GUILD: u64 = 500;

fn builder() -> ClientBuilder {
    Client::builder(Token::new("test.token").unwrap())
}

fn problems(result: std::result::Result<Client, BuildError>) -> Vec<String> {
    result
        .expect_err("the setup is invalid")
        .problems()
        .to_vec()
}

fn store() -> Store {
    let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(1_800_000_000_000)));
    Store::in_memory_with_clock(clock)
}

fn signer() -> CustomIdSigner {
    let key = SigningKey::new('A', &[7; 32]).unwrap();
    CustomIdSigner::new(key, Arc::new(RealClock::new()))
}

fn guild() -> GuildId {
    GuildId::new(GUILD).unwrap()
}

/// A plugin named `name` that is set up by `build`.
struct Named<F>(&'static str, F);

/// A [`Named`]; the bound tells the compiler what the closure takes.
fn named<F: FnOnce(&mut App<'_>) + Send + 'static>(name: &'static str, build: F) -> Named<F> {
    Named(name, build)
}

impl<F: FnOnce(&mut App<'_>) + Send + 'static> Plugin for Named<F> {
    fn name(&self) -> &'static str {
        self.0
    }

    fn build(self, app: &mut App<'_>) -> Result {
        (self.1)(app);
        Ok(())
    }
}

fn said(outcome: &TestOutcome, text: &str) -> bool {
    outcome
        .responses()
        .iter()
        .any(|response| response.content().is_some_and(|said| said.contains(text)))
}

/// The custom ID of the first button of the message in `outcome`.
fn button(outcome: &TestOutcome) -> String {
    let message = outcome.reply().and_then(|reply| reply.message()).unwrap();
    message
        .pointer("/components/0/components/0/custom_id")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("no button in {message}"))
        .to_owned()
}

/// Lets user errors through and answers the others.
async fn over(ctx: ErrorCtx) -> Result {
    if ctx.error().is_user() {
        return Err(ctx.into_error());
    }
    ctx.reply("The fun is over.").await?;
    Ok(())
}

// Settings.

#[derive(Clone, Default, Serialize, Deserialize)]
struct Welcome {}

impl ConfigSection for Welcome {
    const NAME: &'static str = "welcome";
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Greeting {}

impl ConfigSection for Greeting {
    const NAME: &'static str = "welcome";
}

#[test]
fn two_settings_types_of_one_name_are_a_build_error() {
    let found = problems(
        builder()
            .store(store())
            .plugin(named("join", |app| {
                app.guild_config::<Welcome>();
            }))
            .plugin(named("hello", |app| {
                app.guild_config::<Greeting>();
            }))
            .build(),
    );
    assert_eq!(found.len(), 1, "{found:?}");
    for part in ["Welcome", "Greeting", "`welcome`", "`join`", "`hello`"] {
        assert!(found[0].contains(part), "{part}: {}", found[0]);
    }
    let twice = builder()
        .store(store())
        .guild_config::<Welcome>()
        .plugin(named("join", |app| {
            app.guild_config::<Welcome>();
        }))
        .build();
    twice.expect("one type may be declared twice");
    let _: Option<GuildConfig<Welcome>> = None;
}

// Views and flows.

#[derive(Serialize, Deserialize)]
struct Poll {}

impl View for Poll {
    type Action = String;

    fn render(&self, ui: &mut Ui<Self>) {
        ui.content("Vote");
        ui.buttons([("Yes", "yes")]);
    }

    async fn on_action(&mut self, _ctx: ComponentCtx, _action: String) -> Result {
        Err(Error::internal("the vote failed"))
    }
}

impl PersistentView for Poll {
    const NAME: &'static str = "poll";
}

/// Opens a poll
#[command]
async fn poll(ctx: Ctx) -> Result {
    ctx.reply_persistent_view(Poll {}).await?;
    Ok(())
}

fn survey() -> FlowDef {
    FlowBuilder::new("survey", 1).run(async |flow: Flow| {
        flow.confirm("happy", "Are you happy?").await?;
        Err(Error::internal("the flow failed"))
    })
}

/// Starts the survey
#[command]
async fn ask(ctx: Ctx) -> Result {
    ctx.start_flow(&survey()).await
}

#[rda::test]
async fn persistent_views_and_flows_belong_to_their_plugin() {
    let store = store();
    let bot = TestClient::start(|client| {
        client
            .store(store.clone())
            .custom_id_signer(signer())
            .plugin(named("fun", |app| {
                app.toggleable(Toggle::On)
                    .commands((poll, ask))
                    .view::<Poll>()
                    .flows(survey())
                    .on_error(over);
            }))
    })
    .await;
    let shown = [
        bot.slash("poll").guild(GUILD).send().await,
        bot.slash("ask").guild(GUILD).send().await,
    ];
    for shown in &shown {
        let click = bot.click(&button(shown), 900).guild(GUILD).send().await;
        assert!(said(&click, "The fun is over."), "{click:?}");
    }
    let asked = [
        bot.slash("poll").guild(GUILD).send().await,
        bot.slash("ask").guild(GUILD).send().await,
    ];
    PluginToggles::new(&store)
        .set("fun", guild(), false)
        .await
        .unwrap();
    for asked in &asked {
        let click = bot.click(&button(asked), 900).guild(GUILD).send().await;
        assert!(said(&click, "turned off in this server"), "{click:?}");
    }
}

#[test]
fn two_flows_of_one_name_are_a_build_error() {
    let with_survey = |name| {
        named(name, |app: &mut App<'_>| {
            app.flows(survey());
        })
    };
    let found = problems(
        builder()
            .store(store())
            .custom_id_signer(signer())
            .plugin(with_survey("fun"))
            .plugin(with_survey("work"))
            .build(),
    );
    assert_eq!(found.len(), 1, "{found:?}");
    for part in ["flows", "`survey`", "`fun`", "`work`"] {
        assert!(found[0].contains(part), "{}", found[0]);
    }
}

// Translations and unknown commands.

/// The text of an empty queue.
struct Empty;

impl rda::i18n::Message for Empty {
    const KEY: &'static str = "music-empty";

    fn args(&self) -> Vec<(&'static str, rda::i18n::Arg<'_>)> {
        Vec::new()
    }
}

/// Shows what plays
#[command]
async fn playing(ctx: Ctx) -> Result {
    ctx.reply(ctx.t(Empty)).await?;
    Ok(())
}

fn texts(english: &str, german: &str) -> Locales {
    Locales::new("en-US")
        .and_then(|texts| texts.add("en-US", format!("music-empty = {english}")))
        .and_then(|texts| texts.add("de", format!("music-empty = {german}")))
        .unwrap()
}

#[rda::test]
async fn a_plugin_brings_its_translations() {
    let music = || {
        named("music", |app: &mut App<'_>| {
            app.locales(texts("Nothing plays.", "Es spielt nichts."))
                .commands(playing);
        })
    };
    let bot = TestClient::start(|client| client.plugin(music())).await;
    let german = bot.slash("playing").locale("de").send().await;
    german.assert_replied_with("Es spielt nichts.");
    let english = bot.slash("playing").locale("en-US").send().await;
    english.assert_replied_with("Nothing plays.");

    // The bot's own texts win, whenever they are given.
    let own = texts("Silence.", "Stille.");
    let bot = TestClient::start(|client| client.plugin(music()).locales(own)).await;
    let german = bot.slash("playing").locale("de").send().await;
    german.assert_replied_with("Stille.");
}

#[rda::test]
async fn a_plugin_can_answer_unknown_commands() {
    let bot = TestClient::start(|client| {
        client.plugin(named("helper", |app| {
            app.unknown_command(async |ctx: Ctx| {
                ctx.reply("No such command.").await?;
                Ok(())
            });
        }))
    })
    .await;
    let gone = bot.slash("gone").send().await;
    gone.assert_replied_with("No such command.");
}

// Subcommands in a group of someone else.

/// Shows the state of the bot
#[command(prefix)]
async fn status(ctx: Ctx) -> Result {
    ctx.reply("Fine").await?;
    Ok(())
}

/// Looks after the bot
#[group(subcommands(status), prefix)]
struct admin;

async fn regions(_ctx: AutocompleteCtx, _typed: String) -> Vec<String> {
    vec!["europe".to_owned()]
}

/// Saves the settings
#[command(prefix)]
async fn backup(
    ctx: Ctx,
    #[option(desc = "Where", autocomplete = regions)] region: Option<String>,
) -> Result {
    if region.as_deref() == Some("moon") {
        return Err(Error::internal("too far away"));
    }
    ctx.reply("Saved").await?;
    Ok(())
}

fn backups() -> impl Plugin {
    named("backups", |app: &mut App<'_>| {
        app.toggleable(Toggle::On)
            .extend_group("admin", backup)
            .on_error(over);
    })
}

#[rda::test]
async fn a_plugin_adds_a_subcommand_to_the_bots_group() {
    let store = store();
    let bot = TestClient::start(|client| {
        // Before the group is there.
        client
            .store(store.clone())
            .intents(rda::model::gateway::Intents::MESSAGE_CONTENT)
            .prefix(rda::interaction::prefix::PrefixConfig::new().prefix("!"))
            .plugin(backups())
            .commands(admin)
    })
    .await;
    let specs = bot.client().commands();
    assert_eq!(specs.len(), 1);
    let options = specs[0].normalized().as_value()["options"]
        .as_array()
        .unwrap()
        .clone();
    let names: Vec<_> = options.iter().map(|option| &option["name"]).collect();
    assert_eq!(names, ["status", "backup"]);

    let own = bot.subcommand("admin", &["status"]).guild(GUILD);
    own.send().await.assert_replied_with("Fine");
    let added = || bot.subcommand("admin", &["backup"]).guild(GUILD);
    added().send().await.assert_replied_with("Saved");
    let failed = added().option("region", "moon").send().await;
    assert!(said(&failed, "The fun is over."), "{failed:?}");
    let suggested = bot
        .autocomplete_subcommand("admin", &["backup"])
        .guild(GUILD)
        .focused("region", "e")
        .send()
        .await;
    assert_eq!(suggested.suggestions().len(), 1);
    bot.say(GUILD, 10, 7, "!admin backup").await;
    let sent = bot.discord().sent_messages();
    assert_eq!(sent.last().unwrap().content.as_deref(), Some("Saved"));

    // Off: only the plugin's own subcommand.
    PluginToggles::new(&store)
        .set("backups", guild(), false)
        .await
        .unwrap();
    let off = added().send().await;
    assert!(said(&off, "turned off in this server"), "{off:?}");
    let own = bot.subcommand("admin", &["status"]).guild(GUILD);
    own.send().await.assert_replied_with("Fine");
}

#[test]
fn what_cannot_be_added_to_a_group_is_a_build_error() {
    let missing = problems(builder().store(store()).plugin(backups()).build());
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert!(missing[0].contains("`backups`"), "{}", missing[0]);
    assert!(missing[0].contains("not registered"), "{}", missing[0]);

    let twice = problems(
        builder()
            .commands(admin)
            .plugin(named("health", |app| {
                app.extend_group("admin", status);
            }))
            .build(),
    );
    assert_eq!(twice.len(), 1, "{twice:?}");
    assert!(twice[0].contains("two subcommands"), "{}", twice[0]);
    assert!(twice[0].contains("`health`"), "{}", twice[0]);

    let no_group = problems(
        builder()
            .commands(playing)
            .extend_group("playing", status)
            .build(),
    );
    assert_eq!(no_group.len(), 1, "{no_group:?}");
    assert!(no_group[0].contains("no group"), "{}", no_group[0]);
}

// Shared values, and what a plugin needs.

#[derive(Default)]
struct Pages(Vec<&'static str>);

#[derive(Default)]
struct Database;

fn adds_page(name: &'static str) -> impl Plugin {
    named(name, move |app: &mut App<'_>| {
        app.update_state(|pages: &mut Pages| pages.0.push(name));
    })
}

/// Lists the pages
#[command(name = "pages")]
async fn list_pages(ctx: Ctx, State(pages): State<Pages>) -> Result {
    ctx.reply(pages.0.join(", ")).await?;
    Ok(())
}

#[rda::test]
async fn plugins_add_to_a_shared_value() {
    let bot = TestClient::start(|client| {
        client
            .state(Pages(vec!["general"]))
            .plugin(adds_page("welcome"))
            .plugin(adds_page("levels"))
            .commands(list_pages)
    })
    .await;
    let listed = bot.slash("pages").send().await;
    listed.assert_replied_with("general, welcome, levels");
}

#[test]
fn a_missing_state_names_the_plugin() {
    let shop = || {
        named("shop", |app: &mut App<'_>| {
            app.requires_state::<Database>();
        })
    };
    let found = problems(builder().plugin(shop()).build());
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("`shop`"), "{}", found[0]);
    assert!(found[0].contains("Database"), "{}", found[0]);
    assert!(builder().plugin(shop()).state(Database).build().is_ok());
}

#[test]
fn a_cache_that_keeps_too_little_names_the_plugin() {
    let voice = || {
        named("voice-time", |app: &mut App<'_>| {
            app.requires_cache("voice states", |policy| policy.voice_states);
        })
    };
    let mut policy = rda::cache::CachePolicy::default();
    policy.voice_states = true;
    assert!(
        builder()
            .cache(policy.clone())
            .plugin(voice())
            .build()
            .is_ok()
    );
    policy.voice_states = false;
    for bot in [builder().cache(policy), builder().without_cache()] {
        let found = problems(bot.plugin(voice()).build());
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("`voice-time`"), "{}", found[0]);
        assert!(found[0].contains("voice states"), "{}", found[0]);
    }
}

struct Shared(u32);

impl Plugin for Shared {
    fn build(self, app: &mut App<'_>) -> Result {
        app.state(self.0).commands(status);
        Ok(())
    }
}

#[rda::test]
async fn a_plugin_that_several_need_is_added_once() {
    let needs = |name| {
        named(name, |app: &mut App<'_>| {
            app.toggleable(Toggle::Off).ensure(Shared(1));
        })
    };
    let bot = TestClient::start(|client| {
        client
            .store(store())
            .plugin(needs("levels"))
            .plugin(needs("economy"))
    })
    .await;
    // It is no part of the plugin that brought it, which is off here.
    let answer = bot.slash("status").guild(GUILD).send().await;
    answer.assert_replied_with("Fine");

    let before = builder()
        .store(store())
        .plugin(Shared(2))
        .plugin(needs("levels"))
        .build();
    assert!(before.is_ok());
    let after = problems(
        builder()
            .store(store())
            .plugin(needs("levels"))
            .plugin(Shared(2))
            .build(),
    );
    assert!(
        after
            .iter()
            .any(|problem| problem.contains("add it before `levels`")),
        "{after:?}"
    );
}

// Event handlers and switches.

type Seen = Arc<Mutex<Vec<&'static str>>>;

fn see(ctx: &EventCtx, what: &'static str) -> Result {
    ctx.state::<Seen>()?.lock().unwrap().push(what);
    Ok(())
}

fn leveling() -> impl Plugin {
    named("leveling", |app: &mut App<'_>| {
        app.toggleable(Toggle::Off)
            .on_enabled(async |_: MessageCreate, ctx: EventCtx| see(&ctx, "on_enabled"))
            .on(async |_: MessageCreate, ctx: EventCtx| see(&ctx, "on"))
            .plugin(named("streaks", |app| {
                app.on_enabled(async |_: MessageCreate, ctx: EventCtx| see(&ctx, "nested"));
            }));
    })
}

/// Switches a plugin
#[command]
async fn switch(ctx: Ctx, State(toggles): State<PluginToggles>, on: bool, name: String) -> Result {
    toggles.switch(&name, ctx.guild_id()?, on).await?;
    let names: Vec<_> = toggles.plugins().iter().map(|plugin| plugin.name).collect();
    let now = toggles.is_on("leveling", ctx.guild_id()?).await?;
    ctx.reply(format!("{}: {now}", names.join(", "))).await?;
    Ok(())
}

#[rda::test]
async fn event_handlers_follow_the_plugins_switch() {
    let seen = Seen::default();
    let state = Arc::clone(&seen);
    let store = store();
    let bot = TestClient::start(|client| {
        client
            .store(store.clone())
            .state(state)
            .plugin(leveling())
            .commands(switch)
    })
    .await;
    assert!(
        bot.client()
            .intents()
            .contains(rda::model::gateway::Intents::GUILD_MESSAGES)
    );
    let take = || {
        let mut seen = std::mem::take(&mut *seen.lock().unwrap());
        seen.sort_unstable();
        seen
    };
    bot.say(GUILD, 10, 7, "hi").await;
    assert_eq!(take(), ["on"]);

    let turn = |name: &str| {
        bot.slash("switch")
            .guild(GUILD)
            .option("on", true)
            .option("name", name)
    };
    let wrong = turn("levelling").send().await;
    assert!(said(&wrong, "Something went wrong"), "{wrong:?}");
    let on = turn("leveling").send().await;
    on.assert_replied_with("leveling: true");
    bot.say(GUILD, 10, 7, "hi").await;
    assert_eq!(take(), ["nested", "on", "on_enabled"]);

    // Off for the whole bot, whatever the server chose.
    let toggles = PluginToggles::new(&store);
    assert!(toggles.is_on_everywhere("leveling").await.unwrap());
    toggles.set_everywhere("leveling", false).await.unwrap();
    assert!(!toggles.is_on_everywhere("leveling").await.unwrap());
    bot.say(GUILD, 10, 7, "hi").await;
    assert_eq!(take(), ["on"]);
    assert!(
        !toggles
            .is_enabled("leveling", guild(), Toggle::On)
            .await
            .unwrap()
    );
    toggles.set_everywhere("leveling", true).await.unwrap();
    assert!(toggles.is_on_everywhere("leveling").await.unwrap());
    bot.say(GUILD, 10, 7, "hi").await;
    assert_eq!(take(), ["nested", "on", "on_enabled"]);
}

#[test]
fn a_gated_handler_asks_for_its_intents() {
    let client = builder()
        .plugin(named("welcome", |app| {
            app.on_enabled(async |_: GuildMemberAdd| Ok(()));
        }))
        .build()
        .unwrap();
    let members = rda::model::gateway::Intents::GUILD_MEMBERS;
    assert!(client.intents().contains(members));
}

#[rda::test]
async fn a_plugin_that_is_off_everywhere_is_off_in_direct_messages() {
    let store = store();
    let bot = TestClient::start(|client| {
        client.store(store.clone()).plugin(named("music", |app| {
            app.toggleable(Toggle::On).commands(status);
        }))
    })
    .await;
    bot.slash("status").send().await.assert_replied_with("Fine");
    let toggles = PluginToggles::new(&store);
    toggles.set_everywhere("music", false).await.unwrap();
    for off in [
        bot.slash("status").send().await,
        bot.slash("status").guild(GUILD).send().await,
    ] {
        assert!(said(&off, "isn't available right now"), "{off:?}");
    }
}

#[tokio::test]
async fn toggles_without_the_bot_say_what_they_cannot_know() {
    let toggles = PluginToggles::new(&store());
    assert!(toggles.plugins().is_empty());
    let error = toggles.switch("music", guild(), true).await.unwrap_err();
    assert!(
        error.to_string().contains("State<PluginToggles>"),
        "{error}"
    );
}

/// A plugin whose handler of messages fails.
fn failing(name: &'static str) -> impl Plugin {
    named(name, |app: &mut App<'_>| {
        app.on(async |_: MessageCreate| -> Result { Err(Error::internal("no luck")) });
    })
}

#[rda::test]
async fn a_failed_event_handler_names_its_plugin() {
    type Failed = Arc<Mutex<Vec<String>>>;

    let failed = Failed::default();
    let (bot_heard, plugin_heard) = (Arc::clone(&failed), Arc::clone(&failed));
    let bot = TestClient::start(|client| {
        client
            .plugin(failing("levels"))
            .plugin(named("quiet", move |app| {
                app.on_event_error(move |_: EventErrorCtx| {
                    let heard = Arc::clone(&plugin_heard);
                    async move {
                        heard.lock().unwrap().push("quiet deals with it".to_owned());
                        Ok(())
                    }
                })
                .on(async |_: MessageCreate| -> Result { panic!("no luck either") });
            }))
            .plugin(named("outer", |app| {
                app.on_event_error(async |failed: EventErrorCtx| failed.propagate())
                    .plugin(failing("inner"));
            }))
            .on(async |_: MessageCreate| -> Result { Err(Error::internal("my own")) })
            .on_event_error(move |failed: EventErrorCtx| {
                let heard = Arc::clone(&bot_heard);
                async move {
                    let plugin = failed.plugin().unwrap_or("the bot");
                    assert!(failed.handler().contains("plugin_modules"));
                    let line = format!("{} in {plugin}", failed.event());
                    heard.lock().unwrap().push(line);
                    Ok(())
                }
            })
    })
    .await;
    bot.say(GUILD, 10, 7, "hi").await;
    assert_eq!(
        *failed.lock().unwrap(),
        [
            "MESSAGE_CREATE in levels",
            "quiet deals with it",
            "MESSAGE_CREATE in inner",
            "MESSAGE_CREATE in the bot",
        ]
    );
}

#[rda::test]
async fn a_plugins_error_handler_that_panics_hands_the_first_error_on() {
    let heard: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&heard);
    let bot = TestClient::start(|client| {
        client
            .plugin(named("levels", |app| {
                app.on_event_error(async |_: EventErrorCtx| -> Result { panic!("broken too") })
                    .on(async |_: MessageCreate| -> Result { Err(Error::internal("no luck")) });
            }))
            .on_event_error(move |failed: EventErrorCtx| {
                let line = format!("{}: {}", failed.event(), failed.error());
                sink.lock().unwrap().push(line);
                async { Ok(()) }
            })
    })
    .await;
    bot.say(GUILD, 10, 7, "hi").await;
    let heard = heard.lock().unwrap();
    assert_eq!(heard.len(), 1, "{heard:?}");
    assert!(heard[0].starts_with("MESSAGE_CREATE: "), "{}", heard[0]);
    assert!(heard[0].contains("no luck"), "the first error too");
}

/// Keeps every event from the handlers.
struct Nothing;

impl rda::middleware::Middleware<rda::middleware::point::Event> for Nothing {
    async fn call(
        &self,
        _: (rda::event::AnyEvent, EventCtx),
        _: rda::middleware::Next<rda::middleware::point::Event>,
    ) -> Result {
        Ok(())
    }
}

#[rda::test]
async fn event_middleware_of_a_plugin_is_for_its_own_handlers() {
    let seen = Seen::default();
    let state = Arc::clone(&seen);
    let bot = TestClient::start(|client| {
        client
            .state(state)
            .plugin(named("levels", |app| {
                app.middleware(Nothing)
                    .on(async |_: MessageCreate, ctx: EventCtx| see(&ctx, "levels"))
                    .plugin(named("streaks", |app| {
                        app.on(async |_: MessageCreate, ctx: EventCtx| see(&ctx, "streaks"));
                    }));
            }))
            .plugin(named("log", |app| {
                app.on(async |_: MessageCreate, ctx: EventCtx| see(&ctx, "log"));
            }))
    })
    .await;
    bot.say(GUILD, 10, 7, "hi").await;
    assert_eq!(*seen.lock().unwrap(), ["log"]);
}

//! Hybrid commands invoked from messages, end to end: a `Client` against a
//! mock Discord and a fake gateway.

#![cfg(feature = "gateway")]
#![cfg(all(feature = "gateway", feature = "cache"))]

mod support;

use std::sync::{Arc, Mutex};

use rda::client::{Client, ClientBuilder};
use rda::interaction::CleanContent;
use rda::interaction::prefix::{EphemeralFallback, PrefixConfig, Prefixes, UnknownCommand};
use rda::prelude::*;
use rda_base::time::Clock as _;
use rda_http::builders::modal::{Form, TextInput};
use rda_http::route::Method;
use rda_model::message::Attachment;
use rda_model::secret::Token;
use rda_rt::tokio::RealClock;
use rda_test::mock::MockResponse;
use support::{LIMIT, Running, connected, slash};
use tokio::time::timeout;

const MESSAGES: &str = "/channels/{channel_id}/messages";
const MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";
const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
const GUILD: u64 = 197_038_439_483_310_086;
const TEXT: u64 = 41_771_983_423_143_937;
const MOD: u64 = 30;

/// Rolls a die
#[command(prefix, aliases = ["r"], rerun_on_edit)]
async fn roll(ctx: Ctx, #[option(min = 2, max = 100, default = 6)] sides: i64) -> Result {
    let from = match ctx.origin() {
        Origin::Message(message) => format!("message {}", message.id),
        _ => "interaction".to_owned(),
    };
    ctx.reply(format!("{from}: d{sides}")).await?;
    Ok(())
}

/// Repeats a text
#[command(prefix)]
async fn echo(ctx: Ctx, times: u8, #[option(rest)] text: String) -> Result {
    ctx.reply(text.repeat(usize::from(times))).await?;
    Ok(())
}

/// Repeats a text without its mentions
#[command(prefix)]
async fn repeat(ctx: Ctx, #[option(rest)] text: CleanContent) -> Result {
    ctx.reply(text.into_string()).await?;
    Ok(())
}

/// Answers privately
#[command(prefix, ephemeral)]
async fn secret(ctx: Ctx) -> Result {
    ctx.reply("hidden").await?;
    Ok(())
}

/// Thinks before answering
#[command(prefix)]
async fn slow(ctx: Ctx) -> Result {
    ctx.defer().await?;
    ctx.followup("done").await?;
    Ok(())
}

/// Opens a form
#[command(prefix)]
async fn form(ctx: Ctx) -> Result {
    let modal = Form::new("form-1", "Form").label("Name", TextInput::short("name"));
    ctx.show_modal(modal).await?;
    Ok(())
}

#[derive(rda::Modal)]
#[modal(title = "Question")]
struct Question {
    #[input(label = "Text")]
    text: String,
}

/// Tells how it was used
#[command(prefix)]
async fn source(ctx: Ctx) -> Result {
    let answer = match ctx.interaction() {
        Some(interaction) => format!("interaction {}", interaction.core.id),
        None => "no interaction".to_owned(),
    };
    ctx.reply(answer).await?;
    Ok(())
}

/// Asks a question
#[command(prefix)]
async fn ask(ctx: Ctx) -> Result {
    let (question, ctx) = ctx.modal::<Question>().await?;
    ctx.reply(question.text).await?;
    Ok(())
}

/// Clears the channel
#[command(prefix, user_permissions = MANAGE_MESSAGES)]
async fn purge(ctx: Ctx, State(count): State<u32>) -> Result {
    ctx.reply(format!("purged {}", *count)).await?;
    Ok(())
}

/// Stops the bot
#[command(prefix, owners_only)]
async fn shutdown(ctx: Ctx) -> Result {
    ctx.reply("bye").await?;
    Ok(())
}

/// Shows the server
#[command(prefix, guild_only)]
async fn server(ctx: Ctx) -> Result {
    ctx.reply(format!("server {}", ctx.guild_id()?)).await?;
    Ok(())
}

/// Shows your notes
#[command(prefix, contexts = [bot_dm])]
async fn notes(ctx: Ctx) -> Result {
    ctx.reply("your notes").await?;
    Ok(())
}

/// Counts down, then cleans up
#[command(prefix)]
async fn tick(ctx: Ctx) -> Result {
    let handle = ctx.reply("3").await?;
    let message = handle.message().await?;
    handle.edit(format!("2 after {}", message.id)).await?;
    handle.delete().await?;
    Ok(())
}

/// Names the files of the message
#[command(prefix)]
async fn upload(ctx: Ctx, first: Attachment, note: String, second: Option<Attachment>) -> Result {
    let second = second.map_or("none".to_owned(), |file| file.filename.to_string());
    ctx.reply(format!("{} {second} {note}", first.filename))
        .await?;
    Ok(())
}

/// Repeats the next message
#[command(prefix)]
async fn listen(ctx: Ctx) -> Result {
    let next = ctx.wait_for_message();
    ctx.reply("listening").await?;
    if let Some(message) = next.await? {
        ctx.reply(format!("heard {}", message.content)).await?;
    }
    Ok(())
}

fn client(config: PrefixConfig) -> Client {
    builder(config).build().unwrap()
}

/// The client of [`client`], to add to before building.
fn builder(config: PrefixConfig) -> ClientBuilder {
    Client::builder(Token::new("test.token").unwrap())
        .commands((
            roll, echo, repeat, secret, slow, form, source, ask, purge, shutdown, server, notes,
            tick, upload, listen,
        ))
        .state(7_u32)
        .prefix(config)
        // The mock application is not approved for MESSAGE_CONTENT; the
        // fake gateway sends message text anyway.
        .intents(Intents::GUILDS)
        .dev_guild(GuildId::new(5).unwrap())
}

/// A message `id` with `content`, by `author`, in the fixture's text
/// channel; `extra` adds fields (such as a `member`).
fn message(id: u64, author: &str, content: &str, extra: &str) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "{TEXT}", "type": 0, "content": "{content}",
            "author": {author}, "mentions": [], "mention_roles": [], "attachments": [],
            "embeds": [], "pinned": false, "mention_everyone": false, "tts": false,
            "timestamp": "2026-01-02T03:04:05.678+00:00", "edited_timestamp": null,
            "flags": 0, "components": []{extra}}}"#
    )
}

fn user(id: u64) -> String {
    format!(r#"{{"id": "{id}", "username": "u", "discriminator": "0", "avatar": null}}"#)
}

/// In the fixture's guild, as a member with `roles`.
fn in_guild(roles: &[u64]) -> String {
    let roles: Vec<_> = roles.iter().map(|role| format!(r#""{role}""#)).collect();
    format!(
        r#", "guild_id": "{GUILD}", "member": {{"roles": [{}], "joined_at":
            "2026-01-02T03:04:05.678+00:00", "deaf": false, "mute": false, "flags": 0,
            "pending": false}}"#,
        roles.join(",")
    )
}

async fn send(running: &mut Running, id: u64, author: u64, content: &str, extra: &str) {
    running
        .connection
        .dispatch(
            "MESSAGE_CREATE",
            &message(id, &user(author), content, extra),
        )
        .await
        .unwrap();
}

/// The bodies of the channel messages so far, waiting until there are
/// `count`.
async fn posted(running: &Running, count: usize) -> Vec<serde_json::Value> {
    let clock = RealClock::new();
    timeout(LIMIT, async {
        loop {
            let calls = running.discord.calls_to(Method::Post, MESSAGES);
            if calls.len() >= count {
                return calls
                    .iter()
                    .map(|call| serde_json::from_slice(&call.body).unwrap())
                    .collect();
            }
            clock.sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the messages are sent")
}

async fn start(config: PrefixConfig) -> Running {
    start_client(client(config)).await
}

async fn start_client(client: Client) -> Running {
    let running = connected(&client).await;
    running.discord.respond_always(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message(900, &user(1), "sent", "")),
    );
    running
}

#[tokio::test]
async fn slash_and_prefix_uses_run_the_same_handler() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    send(&mut running, 100, 40, "!roll 20", "").await;
    send(&mut running, 101, 40, "!R", "").await;
    send(&mut running, 102, 40, "<@1> roll 8", "").await;
    send(&mut running, 103, 40, r#"!echo 2 \"ab\" c"#, "").await;
    let bodies = posted(&running, 4).await;
    assert_eq!(bodies[0]["content"], "message 100: d20");
    assert_eq!(bodies[0]["message_reference"]["message_id"], "100");
    assert_eq!(
        bodies[0]["allowed_mentions"],
        serde_json::json!({"parse": []})
    );
    assert_eq!(
        bodies[1]["content"], "message 101: d6",
        "aliases ignore case"
    );
    assert_eq!(
        bodies[2]["content"], "message 102: d8",
        "the mention triggers"
    );
    assert_eq!(bodies[3]["content"], r#""ab" c"ab" c"#, "rest is raw");

    running.interaction(&slash(50, 40, "roll")).await;
    let callbacks = running.callbacks(1).await;
    assert!(callbacks[0].contains("interaction: d6"), "{}", callbacks[0]);
    running.stop_within(LIMIT).await;
}

/// The message `id` with files named `names`.
async fn send_files(running: &mut Running, id: u64, content: &str, names: &[&str]) {
    let files: Vec<_> = names
        .iter()
        .map(|name| {
            format!(
                r#"{{"id": "70", "filename": "{name}", "size": 3, "url": "https://a.example/a",
                    "proxy_url": "https://a.example/a"}}"#
            )
        })
        .collect();
    let files = format!(r#""attachments": [{}]"#, files.join(","));
    let json = message(id, &user(40), content, "").replace(r#""attachments": []"#, &files);
    running
        .connection
        .dispatch("MESSAGE_CREATE", &json)
        .await
        .unwrap();
}

#[tokio::test]
async fn file_parameters_take_the_files_of_the_message_in_order() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    send_files(&mut running, 100, "!upload hello", &["a.png", "b.png"]).await;
    assert_eq!(posted(&running, 1).await[0]["content"], "a.png b.png hello");
    send_files(&mut running, 101, "!upload hello", &["a.png"]).await;
    assert_eq!(posted(&running, 2).await[1]["content"], "a.png none hello");
    send_files(&mut running, 102, "!upload hello", &[]).await;
    let refusal = posted(&running, 3).await[2].to_string();
    assert!(refusal.contains("missing an attached file"), "{refusal}");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn unknown_commands_reach_their_handler() {
    let config = PrefixConfig::new().prefix("!").on_unknown(
        |unknown: UnknownCommand, ctx: EventCtx| async move {
            assert!(!ctx.is_mentioned(&unknown.message));
            let UnknownCommand {
                prefix,
                name,
                arguments,
                ..
            } = &unknown;
            let text = format!("{prefix}|{name}|{arguments}");
            unknown.message.channel_id.send(&ctx, text).await?;
            Ok(())
        },
    );
    let mut running = start(config).await;
    // Not a command at all, a known one, then an unknown one.
    send(&mut running, 100, 40, "hello", "").await;
    send(&mut running, 101, 40, "!roll 8", "").await;
    assert_eq!(posted(&running, 1).await[0]["content"], "message 101: d8");
    send(&mut running, 102, 40, "!rules be kind", "").await;
    assert_eq!(posted(&running, 2).await[1]["content"], "!|rules|be kind");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn a_command_waits_for_the_next_message_of_its_user() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    send(&mut running, 100, 40, "!listen", "").await;
    assert_eq!(posted(&running, 1).await[0]["content"], "listening");
    send(&mut running, 101, 41, "not me", "").await;
    send(&mut running, 102, 40, "it is me", "").await;
    assert_eq!(posted(&running, 2).await[1]["content"], "heard it is me");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn clean_content_writes_mentions_as_cached_names() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    let text = format!("!repeat hi <@80351110224678912> @everyone <#{TEXT}>");
    send(&mut running, 100, 40, &text, "").await;
    let bodies = posted(&running, 1).await;
    assert_eq!(
        bodies[0]["content"],
        "hi @unknown-user @\u{200b}everyone #unknown-channel"
    );
    running
        .connection
        .dispatch("GUILD_CREATE", FIXTURE)
        .await
        .unwrap();
    // The channel is named once the guild is cached.
    let clock = RealClock::new();
    timeout(LIMIT, async {
        let mut id = 101;
        loop {
            send(&mut running, id, 40, &text, "").await;
            let bodies = posted(&running, usize::try_from(id - 99).unwrap()).await;
            if bodies.iter().any(|body| {
                body["content"]
                    .as_str()
                    .is_some_and(|c| c.ends_with("#general"))
            }) {
                return;
            }
            id += 1;
            clock.sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the cached channel is named");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn a_prefix_reply_is_edited_and_deleted_through_its_handle() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    let edited = MockResponse::json(200, message(900, &user(1), "edited", ""));
    running
        .discord
        .respond_always(Method::Patch, MESSAGE, edited);
    running
        .discord
        .respond_always(Method::Delete, MESSAGE, MockResponse::no_content());
    send(&mut running, 100, 40, "!tick", "").await;
    let clock = RealClock::new();
    timeout(LIMIT, async {
        while running.discord.calls_to(Method::Delete, MESSAGE).is_empty() {
            clock.sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the reply is deleted");
    assert_eq!(posted(&running, 1).await[0]["content"], "3");
    let edits = running.discord.calls_to(Method::Patch, MESSAGE);
    assert_eq!(edits.len(), 1);
    let edit: serde_json::Value = serde_json::from_slice(&edits[0].body).unwrap();
    assert_eq!(
        edit["content"], "2 after 900",
        "the handle knows the sent message without fetching it"
    );
    let channel = format!("/channels/{TEXT}/messages/900");
    assert!(edits[0].path_and_query.ends_with(&channel));
    let deleted = running.discord.calls_to(Method::Delete, MESSAGE);
    assert!(deleted[0].path_and_query.ends_with(&channel));
    assert!(running.discord.calls_to(Method::Get, MESSAGE).is_empty());
    running.stop_within(LIMIT).await;
}

#[derive(Choice, Clone, Copy, Debug)]
enum Unit {
    Celsius,
    #[choice(name = "°F")]
    Fahrenheit,
}

/// Shows the weather
#[command(prefix)]
async fn weather(ctx: Ctx, unit: Unit, town: Option<String>) -> Result {
    let town = town.unwrap_or_else(|| "here".to_owned());
    ctx.reply(format!("{} {town}", unit.choice_name())).await?;
    Ok(())
}

#[tokio::test]
async fn a_choice_is_typed_by_its_value_or_name() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(weather)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "!weather FAHRENHEIT Kiel", "").await;
    send(&mut running, 101, 40, "!weather °f", "").await;
    send(&mut running, 102, 40, "!weather kelvin", "").await;
    let bodies = posted(&running, 3).await;
    assert_eq!(reply_to(&bodies, "100"), "°F Kiel");
    assert_eq!(reply_to(&bodies, "101"), "°F here");
    let wrong = reply_to(&bodies, "102");
    assert!(
        wrong.starts_with("❌ Argument 1: expected one of `celsius`, `fahrenheit`, got `kelvin`"),
        "{wrong}"
    );
    running.stop_within(LIMIT).await;
}

/// How a wall is painted
#[derive(rda::Args)]
#[args(prefix)]
struct Layers {
    /// How many layers
    #[option(choices = [1, 2])]
    coats: Option<u8>,
}

/// Paints a wall
#[command(prefix)]
async fn paint(
    ctx: Ctx,
    #[option(choices = ["red", "blue"])] color: String,
    layers: Layers,
    #[option(choices = ["living room", "hall"], default = "hall", rest)] room: String,
) -> Result {
    let coats = layers.coats.unwrap_or(1);
    ctx.reply(format!("{coats}x {color} in the {room}")).await?;
    Ok(())
}

/// Sets the volume
#[command(prefix)]
async fn volume(
    ctx: Ctx,
    #[option(choices = [50, 100])] percent: Option<u8>,
    #[option(choices = ["left", "right"], flag)] side: Option<String>,
) -> Result {
    let side = side.unwrap_or_else(|| "both".to_owned());
    ctx.reply(format!("{percent:?} {side}")).await?;
    Ok(())
}

#[tokio::test]
async fn an_option_with_choices_takes_only_those() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands((paint, volume))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    let script = [
        ("!paint RED 2 living room", "2x red in the living room"),
        ("!paint blue", "1x blue in the hall"),
        ("!paint green", "❌ `color` must be one of: `red`, `blue`."),
        (
            "!paint red 3",
            "❌ `room` must be one of: `living room`, `hall`.",
        ),
        ("!volume 50 --side LEFT", "Some(50) left"),
        ("!volume", "None both"),
        ("!volume 60", "❌ `percent` must be one of: `50`, `100`."),
        (
            "!volume --side up",
            "❌ `side` must be one of: `left`, `right`.",
        ),
    ];
    for (offset, (content, _)) in script.iter().enumerate() {
        send(&mut running, 100 + offset as u64, 40, content, "").await;
    }
    let bodies = posted(&running, script.len()).await;
    for (offset, (content, expected)) in script.iter().enumerate() {
        let id = (100 + offset).to_string();
        assert_eq!(&reply_to(&bodies, &id), expected, "{content}");
    }
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn bad_input_is_answered_with_what_is_wrong() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    send(&mut running, 100, 40, "!roll 1", "").await;
    send(&mut running, 101, 40, "!roll 6 7", "").await;
    send(&mut running, 102, 40, "!echo many words", "").await;
    let bodies = posted(&running, 3).await;
    assert_eq!(bodies[0]["content"], "❌ `sides` must be at least 2.");
    assert_eq!(bodies[0]["message_reference"]["message_id"], "100");
    let extra = bodies[1]["content"].as_str().unwrap();
    assert!(
        extra.starts_with("❌ Argument 2: unexpected extra text `7`"),
        "{extra}"
    );
    let invalid = bodies[2]["content"].as_str().unwrap();
    assert!(invalid.starts_with("❌ Argument 1: expected"), "{invalid}");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn only_user_messages_with_a_known_command_count() {
    let mut running = start(PrefixConfig::new().prefix("!").dynamic(
        |message| match message.guild_id {
            Some(_) => Prefixes::from("?"),
            None => Prefixes::none(),
        },
    ))
    .await;
    let bot = r#"{"id": "41", "username": "b", "discriminator": "0", "bot": true}"#;
    running
        .connection
        .dispatch("MESSAGE_CREATE", &message(100, bot, "!roll", ""))
        .await
        .unwrap();
    send(&mut running, 101, 40, "!unknown", "").await;
    send(&mut running, 102, 40, "! roll", "").await;
    send(&mut running, 103, 40, "?roll", "").await;
    send(&mut running, 104, 40, "?roll 3", &in_guild(&[])).await;
    let bodies = posted(&running, 1).await;
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert_eq!(bodies[0]["content"], "message 104: d3");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn ephemeral_answers_follow_the_fallback() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    send(&mut running, 100, 40, "!secret", "").await;
    let bodies = posted(&running, 1).await;
    assert_eq!(
        bodies[0]["content"],
        "❌ This only works with the slash command."
    );
    running.stop_within(LIMIT).await;

    let mut running = start(
        PrefixConfig::new()
            .prefix("!")
            .ephemeral(EphemeralFallback::Public),
    )
    .await;
    send(&mut running, 100, 40, "!secret", "").await;
    let bodies = posted(&running, 1).await;
    assert_eq!(bodies[0]["content"], "hidden");
    assert!(bodies[0].get("flags").is_none(), "{:?}", bodies[0]);
    running.stop_within(LIMIT).await;

    let mut running = start(
        PrefixConfig::new()
            .prefix("!")
            .ephemeral(EphemeralFallback::Dm),
    )
    .await;
    running.discord.respond_always(
        Method::Post,
        "/users/@me/channels",
        MockResponse::json(
            200,
            r#"{"id":"77","type":1,"flags":0,"last_message_id":null,"recipients":[]}"#,
        ),
    );
    send(&mut running, 100, 40, "!secret", "").await;
    posted(&running, 1).await;
    let calls = running.discord.calls_to(Method::Post, MESSAGES);
    assert!(calls[0].path_and_query.ends_with("/channels/77/messages"));
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn defer_types_and_modals_need_an_interaction() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    running.discord.respond_always(
        Method::Post,
        "/channels/{channel_id}/typing",
        MockResponse::no_content(),
    );
    send(&mut running, 100, 40, "!slow", "").await;
    let bodies = posted(&running, 1).await;
    assert_eq!(bodies[0]["content"], "done");
    assert!(
        bodies[0].get("message_reference").is_none(),
        "a followup is not a reply"
    );
    let typing = running
        .discord
        .calls_to(Method::Post, "/channels/{channel_id}/typing");
    assert_eq!(typing.len(), 1);

    send(&mut running, 101, 40, "!form", "").await;
    let bodies = posted(&running, 2).await;
    assert_eq!(
        bodies[1]["content"],
        "❌ This only works with the slash command."
    );
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn the_interaction_is_absent_for_messages_and_present_for_slash_uses() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    send(&mut running, 100, 40, "!source", "").await;
    send(&mut running, 101, 40, "!ask", "").await;
    let bodies = posted(&running, 2).await;
    assert_eq!(bodies[0]["content"], "no interaction");
    assert_eq!(
        bodies[1]["content"], "❌ This only works with the slash command.",
        "awaiting a modal needs an interaction"
    );

    running.interaction(&slash(50, 40, "source")).await;
    let callbacks = running.callbacks(1).await;
    assert!(callbacks[0].contains("interaction 50"), "{}", callbacks[0]);
    running.stop_within(LIMIT).await;
}

/// The fixture's server with a role `MOD` that may manage messages.
fn guild_with_a_mod_role() -> String {
    let role = |id: u64, name: &str, permissions: Permissions| {
        format!(
            r#"{{"id":"{id}","name":"{name}","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":1,
            "permissions":"{}","managed":false,"mentionable":false,"flags":0}}"#,
            permissions.bits()
        )
    };
    let roles = [
        role(
            GUILD,
            "@everyone",
            Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES,
        ),
        role(MOD, "Mod", Permissions::MANAGE_MESSAGES),
    ];
    FIXTURE.replacen(
        "\n  \"roles\": [],",
        &format!("\n  \"roles\": [{}],", roles.join(",")),
        1,
    )
}

#[tokio::test]
async fn permissions_and_owners_are_checked_for_messages() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    running
        .connection
        .dispatch("GUILD_CREATE", &guild_with_a_mod_role())
        .await
        .unwrap();
    send(&mut running, 100, 40, "!purge", &in_guild(&[])).await;
    send(&mut running, 101, 41, "!purge", &in_guild(&[MOD])).await;
    send(&mut running, 102, 40, "!shutdown", &in_guild(&[MOD])).await;
    send(&mut running, 103, 40, "!server", "").await;
    send(&mut running, 104, 40, "!server", &in_guild(&[])).await;
    // Messages in DMs and in the guild run on different lanes: match the
    // answers by the message they reply to.
    let bodies = posted(&running, 5).await;
    let content = |index: u64| {
        let id = (100 + index).to_string();
        let body = bodies
            .iter()
            .find(|body| body["message_reference"]["message_id"] == id.as_str())
            .unwrap();
        body["content"].as_str().unwrap().to_owned()
    };
    assert!(content(0).starts_with("❌ You need"), "{}", content(0));
    assert!(content(0).contains("Manage Messages"), "{}", content(0));
    assert_eq!(content(1), "purged 7");
    assert_eq!(content(2), "❌ Only the bot's owners can use this.");
    assert_eq!(content(3), "❌ This only works in a server.");
    assert_eq!(content(4), format!("server {GUILD}"));
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn an_owner_can_be_let_past_the_permissions_of_the_user() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .owners_skip_permissions()
        // Naming the owners afterwards keeps the setting.
        .owners([UserId::new(40).unwrap()])
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    running
        .connection
        .dispatch("GUILD_CREATE", &guild_with_a_mod_role())
        .await
        .unwrap();
    send(&mut running, 100, 40, "!purge", &in_guild(&[])).await;
    send(&mut running, 101, 41, "!purge", &in_guild(&[])).await;
    let bodies = posted(&running, 2).await;
    assert_eq!(reply_to(&bodies, "100"), "purged 7");
    let refused = reply_to(&bodies, "101");
    assert!(refused.starts_with("❌ You need"), "{refused}");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn command_middleware_reads_prefix_uses_without_an_interaction() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let client = builder(PrefixConfig::new().prefix("!"))
        .middleware(rda::middleware::command(move |ctx: Ctx, next| {
            let record = Arc::clone(&record);
            async move {
                let name = ctx.command_name().unwrap_or("?").to_owned();
                let from_interaction = ctx.interaction().is_some();
                record
                    .lock()
                    .unwrap()
                    .push(format!("{name}:{from_interaction}"));
                next.run(ctx).await
            }
        }))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "!r 4", "").await;
    posted(&running, 1).await;
    running.interaction(&slash(50, 40, "roll")).await;
    running.callbacks(1).await;
    assert_eq!(*seen.lock().unwrap(), ["roll:false", "roll:true"]);
    running.stop_within(LIMIT).await;
}

/// Plays a song
#[command(prefix)]
async fn play(ctx: Ctx, song: Option<String>) -> Result {
    if song.as_deref() == Some("broken") {
        return Err(Error::internal("the player crashed"));
    }
    ctx.reply("playing").await?;
    Ok(())
}

/// A plugin servers can switch off, with its own middleware and error
/// handler.
struct Music {
    seen: Arc<Mutex<Vec<String>>>,
}

impl rda::plugin::Plugin for Music {
    fn name(&self) -> &'static str {
        "music"
    }

    fn build(self, app: &mut rda::plugin::App<'_>) -> Result {
        let seen = self.seen;
        app.toggleable(rda::plugin::Toggle::On)
            .middleware(rda::middleware::command(move |ctx: Ctx, next| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock()
                        .unwrap()
                        .push(format!("music {}", ctx.user_id()));
                    next.run(ctx).await
                }
            }))
            .on_error(async |ctx: rda::interaction::router::ErrorCtx| {
                if ctx.message().is_some() && !ctx.error().is_user() {
                    ctx.reply("The player hit a problem.").await?;
                    return Ok(());
                }
                ctx.propagate()
            })
            .commands(play);
        Ok(())
    }
}

#[tokio::test]
async fn plugin_switches_middleware_and_error_handlers_cover_prefix_uses() {
    use rda::plugin::PluginToggles;
    use rda::store::Store;

    let store = Store::in_memory_with_clock(Arc::new(RealClock::new()));
    PluginToggles::new(&store)
        .set("music", GuildId::new(GUILD).unwrap(), false)
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let client = builder(PrefixConfig::new().prefix("!"))
        .store(store)
        .plugin(Music {
            seen: Arc::clone(&seen),
        })
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "!play", &in_guild(&[])).await;
    send(&mut running, 101, 41, "!play", "").await;
    send(&mut running, 102, 42, "!play broken", "").await;
    let bodies = posted(&running, 3).await;
    let content = |id: &str| {
        let body = bodies
            .iter()
            .find(|body| body["message_reference"]["message_id"] == id)
            .unwrap();
        body["content"].as_str().unwrap().to_owned()
    };
    assert_eq!(
        content("100"),
        "❌ This feature is turned off in this server."
    );
    assert_eq!(content("101"), "playing");
    assert_eq!(content("102"), "The player hit a problem.");
    let mut seen = seen.lock().unwrap().clone();
    seen.sort();
    assert_eq!(
        seen,
        ["music 41", "music 42"],
        "the switch stops the use first"
    );
    running.stop_within(LIMIT).await;
}

const OVERWRITES: &str = "/applications/{application_id}/guilds/{guild_id}/commands/permissions";

/// The reply to message `id` among `bodies`.
fn reply_to(bodies: &[serde_json::Value], id: &str) -> String {
    let body = bodies
        .iter()
        .find(|body| body["message_reference"]["message_id"] == id)
        .unwrap_or_else(|| panic!("no reply to {id}"));
    body["content"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn command_permission_overwrites_refuse_prefix_uses() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    // `@everyone` (the guild ID as a role) denied for every command of
    // the application.
    running.discord.respond_always(
        Method::Get,
        OVERWRITES,
        MockResponse::json(
            200,
            format!(
                r#"[{{"id": "1", "application_id": "1", "guild_id": "{GUILD}",
                "permissions": [{{"id": "{GUILD}", "type": 1, "permission": false}}]}}]"#
            ),
        ),
    );
    send(&mut running, 100, 40, "!roll", &in_guild(&[])).await;
    send(&mut running, 101, 40, "!roll", "").await;
    let bodies = posted(&running, 2).await;
    assert_eq!(
        reply_to(&bodies, "100"),
        "❌ This only works with the slash command."
    );
    assert_eq!(reply_to(&bodies, "101"), "message 101: d6", "DMs have none");

    // Known for a while: no second request.
    send(&mut running, 102, 40, "!roll", &in_guild(&[])).await;
    posted(&running, 3).await;
    assert_eq!(running.discord.calls_to(Method::Get, OVERWRITES).len(), 1);

    // A change reported by Discord is read again.
    running
        .connection
        .dispatch(
            "APPLICATION_COMMAND_PERMISSIONS_UPDATE",
            &format!(
                r#"{{"id": "1", "application_id": "1", "guild_id": "{GUILD}", "permissions": []}}"#
            ),
        )
        .await
        .unwrap();
    let clock = RealClock::new();
    timeout(LIMIT, async {
        loop {
            send(&mut running, 103, 40, "!roll", &in_guild(&[])).await;
            if running.discord.calls_to(Method::Get, OVERWRITES).len() == 2 {
                return;
            }
            clock.sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the overwrites are read again");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn overwrites_of_other_commands_leave_a_prefix_only_command_alone() {
    for (denied, answer) in [
        ("77", "1 users, silent false: hi"),
        (
            "1",
            "❌ This server does not let you use this command here.",
        ),
    ] {
        let client = builder(PrefixConfig::new().prefix("!"))
            .commands(tag)
            .build()
            .unwrap();
        let mut running = start_client(client).await;
        running.discord.respond_always(
            Method::Get,
            OVERWRITES,
            MockResponse::json(
                200,
                format!(
                    r#"[{{"id": "{denied}", "application_id": "1", "guild_id": "{GUILD}",
                    "permissions": [{{"id": "{GUILD}", "type": 1, "permission": false}}]}}]"#
                ),
            ),
        );
        send(
            &mut running,
            100,
            40,
            "!tag 41771983423143937 hi",
            &in_guild(&[]),
        )
        .await;
        let bodies = posted(&running, 1).await;
        assert_eq!(reply_to(&bodies, "100"), answer);
        running.stop_within(LIMIT).await;
    }
}

#[tokio::test]
async fn channel_overwrites_refuse_where_the_channel_may_be_denied() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    // Another channel denied; the cache knows the text channel (not a
    // thread of it) only after GUILD_CREATE.
    running.discord.respond_always(
        Method::Get,
        OVERWRITES,
        MockResponse::json(
            200,
            format!(
                r#"[{{"id": "1", "application_id": "1", "guild_id": "{GUILD}",
                "permissions": [{{"id": "999", "type": 3, "permission": false}}]}}]"#
            ),
        ),
    );
    send(&mut running, 100, 40, "!roll", &in_guild(&[])).await;
    let bodies = posted(&running, 1).await;
    assert_eq!(
        reply_to(&bodies, "100"),
        "❌ This only works with the slash command.",
        "unknown channel: it may be a thread of the denied one"
    );
    running
        .connection
        .dispatch("GUILD_CREATE", FIXTURE)
        .await
        .unwrap();
    let clock = RealClock::new();
    timeout(LIMIT, async {
        let mut id = 101;
        loop {
            send(&mut running, id, 40, "!roll", &in_guild(&[])).await;
            let bodies = posted(&running, usize::try_from(id - 99).unwrap()).await;
            if reply_to(&bodies, &id.to_string()).starts_with("message") {
                return;
            }
            id += 1;
            clock.sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a known channel that is not denied runs the command");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn unreadable_overwrites_refuse_and_the_check_can_be_turned_off() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    running.discord.respond_always(
        Method::Get,
        OVERWRITES,
        MockResponse::error(403, 50001, "Missing Access"),
    );
    send(&mut running, 100, 40, "!roll", &in_guild(&[])).await;
    let bodies = posted(&running, 1).await;
    assert_eq!(
        reply_to(&bodies, "100"),
        "❌ This is temporarily unavailable. Please try again later."
    );
    running.stop_within(LIMIT).await;

    let mut running = start(
        PrefixConfig::new()
            .prefix("!")
            .without_command_permissions(),
    )
    .await;
    send(&mut running, 100, 40, "!roll", &in_guild(&[])).await;
    let bodies = posted(&running, 1).await;
    assert_eq!(reply_to(&bodies, "100"), "message 100: d6");
    assert!(running.discord.calls_to(Method::Get, OVERWRITES).is_empty());
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn dm_only_commands_are_refused_in_servers() {
    let mut running = start(PrefixConfig::new().prefix("!")).await;
    send(&mut running, 100, 40, "!notes", &in_guild(&[])).await;
    send(&mut running, 101, 40, "!notes", "").await;
    let bodies = posted(&running, 2).await;
    let content = |id: &str| {
        let body = bodies
            .iter()
            .find(|body| body["message_reference"]["message_id"] == id)
            .unwrap();
        body["content"].as_str().unwrap().to_owned()
    };
    assert_eq!(content("100"), "❌ This only works in DMs.");
    assert_eq!(content("101"), "your notes");
    running.stop_within(LIMIT).await;
}

/// Pins a message
#[command(prefix, check = requires_role(RoleId::new(MOD).unwrap()))]
async fn pin(ctx: Ctx) -> Result {
    ctx.reply("pinned").await?;
    Ok(())
}

#[tokio::test]
async fn role_checks_read_the_roles_of_the_message() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(pin)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "!pin", &in_guild(&[MOD])).await;
    send(&mut running, 101, 40, "!pin", &in_guild(&[31])).await;
    send(&mut running, 102, 40, "!pin", "").await;
    let bodies = posted(&running, 3).await;
    assert_eq!(reply_to(&bodies, "100"), "pinned");
    assert_eq!(
        reply_to(&bodies, "101"),
        "❌ You don't have the role needed to use this."
    );
    assert_eq!(reply_to(&bodies, "102"), "❌ This only works in a server.");
    running.stop_within(LIMIT).await;
}

/// Shows a member
#[command(prefix)]
async fn whois(ctx: Ctx, member: Member) -> Result {
    ctx.reply(format!(
        "member {} {}",
        member.user.id,
        member.display_name()
    ))
    .await?;
    Ok(())
}

/// Shows a user
#[command(prefix)]
async fn user_info(ctx: Ctx, user: User, #[option(rest)] note: Option<String>) -> Result {
    ctx.reply(format!("user {} {}", user.id, note.unwrap_or_default()))
        .await?;
    Ok(())
}

/// Greets someone
#[command(prefix)]
async fn greet(ctx: Ctx, member: Option<Member>, #[option(rest)] text: Option<String>) -> Result {
    let text = text.unwrap_or_default();
    let name = member.map_or("nobody".to_owned(), |member| {
        member.user.username.to_string()
    });
    ctx.reply(format!("{name}: {text}")).await?;
    Ok(())
}

/// Shows a role
#[command(prefix)]
async fn role_info(ctx: Ctx, role: Role) -> Result {
    ctx.reply(format!("role {} {}", role.id, role.name)).await?;
    Ok(())
}

const SEARCH: &str = "/guilds/{guild_id}/members/search";
const MEMBER: &str = "/guilds/{guild_id}/members/{user_id}";

/// A guild member with `user`'s ID and `name` as username.
fn member_json(id: u64, name: &str, nick: &str) -> String {
    format!(
        r#"{{"user": {{"id": "{id}", "username": "{name}", "discriminator": "0", "avatar": null}},
            "nick": {nick}, "roles": [], "joined_at": "2026-01-02T03:04:05.678+00:00",
            "deaf": false, "mute": false, "flags": 0}}"#
    )
}

#[tokio::test]
async fn objects_are_read_by_mention_id_or_name() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands((whois, user_info, greet, role_info))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    let guild = FIXTURE.replacen(
        "\n  \"roles\": [],",
        r#"
  "roles": [{"id":"30","name":"Moderators","color":0,
    "colors":{"primary_color":0,"secondary_color":null,"tertiary_color":null},"hoist":false,"position":1,
    "permissions":"0","managed":false,"mentionable":false,"flags":0}],"#,
        1,
    );
    running
        .connection
        .dispatch("GUILD_CREATE", &guild)
        .await
        .unwrap();
    let alex = member_json(80_351_110_224_678_912, "alex", r#""Mod Alex""#);
    let alexa = member_json(80_351_110_224_678_913, "alexa", "null");
    running
        .discord
        .respond_always(Method::Get, MEMBER, MockResponse::json(200, alex.clone()));
    running.discord.respond_always(
        Method::Get,
        SEARCH,
        MockResponse::json(200, format!("[{alex}, {alexa}]")),
    );
    let here = in_guild(&[]);
    send(&mut running, 100, 40, "!whois <@!80351110224678912>", &here).await;
    send(&mut running, 101, 40, "!whois \\\"mod alex\\\"", &here).await;
    send(&mut running, 102, 40, "!whois ale", &here).await;
    send(&mut running, 103, 40, "!user_info ALEX hi", &here).await;
    send(&mut running, 104, 40, "!greet bob is here", &here).await;
    send(&mut running, 105, 40, "!greet alexa hello", &here).await;
    send(&mut running, 106, 40, "!role_info moderators", &here).await;
    send(&mut running, 107, 40, "!role_info admins", &here).await;
    send(&mut running, 108, 40, "!whois alex", "").await;
    send(&mut running, 109, 40, "!greet alex hi", "").await;
    send(&mut running, 110, 40, "!whois @alex", &here).await;
    send(&mut running, 111, 40, "!role_info @moderators", &here).await;
    let bodies = posted(&running, 12).await;
    assert_eq!(
        reply_to(&bodies, "100"),
        "member 80351110224678912 Mod Alex"
    );
    assert_eq!(
        reply_to(&bodies, "101"),
        "member 80351110224678912 Mod Alex"
    );
    let none = reply_to(&bodies, "102");
    assert!(
        none.starts_with("❌ Argument 1: expected a member mention, ID or name, got `ale`"),
        "only exact names count: {none}"
    );
    assert_eq!(reply_to(&bodies, "103"), "user 80351110224678912 hi");
    assert_eq!(
        reply_to(&bodies, "104"),
        "nobody: bob is here",
        "an unknown name is left for the next option"
    );
    assert_eq!(reply_to(&bodies, "105"), "alexa: hello");
    assert_eq!(reply_to(&bodies, "106"), "role 30 Moderators");
    assert!(
        reply_to(&bodies, "107").contains("no role has that name"),
        "{}",
        reply_to(&bodies, "107")
    );
    assert_eq!(reply_to(&bodies, "108"), "❌ This only works in a server.");
    assert_eq!(
        reply_to(&bodies, "109"),
        "nobody: alex hi",
        "outside a server an optional member is absent"
    );
    assert_eq!(
        reply_to(&bodies, "110"),
        "member 80351110224678912 Mod Alex",
        "a mention typed without picking the name"
    );
    assert_eq!(reply_to(&bodies, "111"), "role 30 Moderators");
    let searches = running.discord.calls_to(Method::Get, SEARCH);
    assert!(
        searches
            .iter()
            .all(|call| !call.path_and_query.contains("%40") && !call.path_and_query.contains('@')),
        "the search is for the name alone"
    );
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn a_role_is_looked_up_at_discord_during_an_outage() {
    const ROLES: &str = "/guilds/{guild_id}/roles";
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(role_info)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    running
        .connection
        .dispatch("GUILD_CREATE", FIXTURE)
        .await
        .unwrap();
    // The cache keeps the server as it was, without the new role.
    let outage = format!(r#"{{"id": "{GUILD}", "unavailable": true}}"#);
    running
        .connection
        .dispatch("GUILD_DELETE", &outage)
        .await
        .unwrap();
    let roles = r#"[{"id":"30","name":"Moderators","color":0,
        "colors":{"primary_color":0,"secondary_color":null,"tertiary_color":null},"hoist":false,
        "position":1,"permissions":"0","managed":false,"mentionable":false,"flags":0}]"#;
    running
        .discord
        .respond_always(Method::Get, ROLES, MockResponse::json(200, roles));
    let here = in_guild(&[]);
    send(&mut running, 100, 40, "!role_info moderators", &here).await;
    let bodies = posted(&running, 1).await;
    assert_eq!(reply_to(&bodies, "100"), "role 30 Moderators");
    running.stop_within(LIMIT).await;
}

/// Shows whether someone is here
#[command(name = "here", prefix)]
async fn is_here(ctx: Ctx, who: UserOrMember) -> Result {
    let member = who.member.as_ref().map_or("no member", |_| "member");
    ctx.reply(format!("{} {} {member}", who.id(), who.display_name()))
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_user_or_member_is_found_inside_and_outside_the_server() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(is_here)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    let alex = member_json(80_351_110_224_678_912, "alex", r#""Mod Alex""#);
    let member = MockResponse::json(200, alex.clone());
    running.discord.respond(Method::Get, MEMBER, member);
    let unknown = MockResponse::error(404, 10007, "Unknown Member");
    running.discord.respond_always(Method::Get, MEMBER, unknown);
    running.discord.respond_always(
        Method::Get,
        "/users/{user_id}",
        MockResponse::json(200, user(80_351_110_224_678_913)),
    );
    running.discord.respond_always(
        Method::Get,
        SEARCH,
        MockResponse::json(200, format!("[{alex}]")),
    );
    let place = in_guild(&[]);
    send(&mut running, 100, 40, "!here <@80351110224678912>", &place).await;
    posted(&running, 1).await;
    send(&mut running, 101, 40, "!here 80351110224678913", &place).await;
    send(&mut running, 102, 40, "!here alex", &place).await;
    send(&mut running, 103, 40, "!here 80351110224678913", "").await;
    let bodies = posted(&running, 4).await;
    let of = |id| reply_to(&bodies, id);
    assert_eq!(of("100"), "80351110224678912 Mod Alex member");
    assert_eq!(of("101"), "80351110224678913 u no member");
    assert_eq!(of("102"), "80351110224678912 Mod Alex member");
    assert_eq!(of("103"), "80351110224678913 u no member");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn names_several_members_share_are_refused() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(whois)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    let one = member_json(80_351_110_224_678_912, "sam", "null");
    let two = member_json(80_351_110_224_678_913, "other", r#""Sam""#);
    running.discord.respond_always(
        Method::Get,
        SEARCH,
        MockResponse::json(200, format!("[{one}, {two}]")),
    );
    send(&mut running, 100, 40, "!whois sam", &in_guild(&[])).await;
    let bodies = posted(&running, 1).await;
    assert_eq!(
        reply_to(&bodies, "100"),
        "❌ Argument 1: 2 members are named `sam`; use a mention or an ID."
    );
    running.stop_within(LIMIT).await;
}

/// Repeats what you say
#[command(prefix_only, aliases = ["echo2"])]
async fn say(ctx: Ctx, #[option(rest)] text: String) -> Result {
    ctx.reply(text).await?;
    Ok(())
}

#[tokio::test]
async fn prefix_only_commands_answer_messages_and_stay_off_discord() {
    let router = rda::interaction::router::Router::new(Arc::new(RealClock::new()))
        .register(say)
        .register(roll);
    let names: Vec<_> = router.specs().iter().map(|spec| spec.name()).collect();
    assert_eq!(names, ["roll"], "only the hybrid command is synced");

    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(say)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "!say hello there", "").await;
    send(&mut running, 101, 40, "!echo2 again", "").await;
    let bodies = posted(&running, 2).await;
    assert_eq!(reply_to(&bodies, "100"), "hello there");
    assert_eq!(reply_to(&bodies, "101"), "again");
    for sync in running
        .discord
        .calls_to(Method::Put, support::GUILD_COMMANDS)
    {
        let body = String::from_utf8_lossy(&sync.body).into_owned();
        assert!(!body.contains("\"say\""), "{body}");
    }
    running.stop_within(LIMIT).await;
}

/// Who and how long
#[derive(rda::Args)]
#[args(prefix)]
struct Punishment {
    /// Who
    user: UserId,
    /// How long
    #[option(max = hours(2))]
    length: Duration,
    /// How many points
    #[option(default = 1, max = 5)]
    points: u8,
}

/// Punishes someone
#[command(prefix)]
async fn punish(ctx: Ctx, target: Punishment, #[option(rest)] why: Option<String>) -> Result {
    let Punishment {
        user,
        length,
        points,
    } = target;
    let why = why.unwrap_or_default();
    ctx.reply(format!("{user} {} {points} {why}", length.as_secs()))
        .await?;
    Ok(())
}

#[tokio::test]
async fn a_group_of_options_is_read_from_a_message() {
    use rda::interaction::command::Command as _;
    let args = punish.prefix().unwrap().args.unwrap();
    let usage: Vec<_> = args.iter().map(ToString::to_string).collect();
    assert_eq!(usage, ["<user>", "<length>", "[points]", "[why...]"]);

    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(punish)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "!punish <@7> 1h 3 for spam", "").await;
    send(&mut running, 101, 40, "!punish <@7> 3h", "").await;
    send(&mut running, 102, 40, "!punish <@7> 10m 9", "").await;
    let bodies = posted(&running, 3).await;
    assert_eq!(reply_to(&bodies, "100"), "7 3600 3 for spam");
    let (long, many) = (reply_to(&bodies, "101"), reply_to(&bodies, "102"));
    assert!(long.contains("`length` must be at most 2"), "{long}");
    assert!(many.contains("`points` must be at most 5"), "{many}");
    running.stop_within(LIMIT).await;
}

#[test]
fn names_used_twice_do_not_build() {
    /// Rolls two dice
    #[command(prefix, aliases = ["roll"])]
    async fn dice(ctx: Ctx) -> Result {
        ctx.reply("two").await?;
        Ok(())
    }

    let error = Client::builder(Token::new("test.token").unwrap())
        .commands((roll, dice))
        .build()
        .unwrap_err();
    assert!(
        error.problems()[0].contains("both use the name `roll`"),
        "{error}"
    );
}

/// Sets a setting
#[command(name = "set", prefix, aliases = ["put"])]
async fn config_set(
    ctx: Ctx,
    #[option(desc = "Setting")] key: String,
    #[option(desc = "Value", rest)] value: String,
) -> Result {
    ctx.reply(format!("{key} = {value}")).await?;
    Ok(())
}

/// Shows a setting
#[command(name = "get", prefix, user_permissions = MANAGE_GUILD)]
async fn config_get(ctx: Ctx, #[option(desc = "Setting")] key: String) -> Result {
    ctx.reply(format!("{key} is unset")).await?;
    Ok(())
}

/// Resets every setting
#[command(name = "reset", prefix)]
async fn config_reset(ctx: Ctx) -> Result {
    ctx.reply("reset").await?;
    Ok(())
}

/// Advanced settings
#[group(name = "advanced", prefix, subcommands(config_reset))]
pub struct config_advanced;

/// Changes the settings
#[group(
    name = "config",
    prefix,
    aliases = ["cfg"],
    subcommands(config_set, config_get, config_advanced)
)]
pub struct settings;

#[tokio::test]
async fn groups_pick_subcommands_from_the_next_words() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(settings)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "!config set lang de", "").await;
    send(&mut running, 101, 40, "!cfg PUT  lang  en", "").await;
    send(&mut running, 102, 40, "!config advanced reset", "").await;
    send(&mut running, 103, 40, "!config", "").await;
    send(&mut running, 104, 40, "!config drop lang", "").await;
    send(&mut running, 105, 40, "!config advanced", "").await;
    let bodies = posted(&running, 6).await;
    assert_eq!(reply_to(&bodies, "100"), "lang = de");
    assert_eq!(reply_to(&bodies, "101"), "lang = en");
    assert_eq!(reply_to(&bodies, "102"), "reset");
    let choose = "❌ Choose a subcommand: `advanced`, `get`, `set`.";
    assert_eq!(reply_to(&bodies, "103"), choose);
    assert_eq!(reply_to(&bodies, "104"), choose);
    assert_eq!(reply_to(&bodies, "105"), "❌ Choose a subcommand: `reset`.");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn group_subcommands_keep_their_permissions() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(settings)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    let everyone = format!(
        r#"{{"id":"{GUILD}","name":"@everyone","color":0,
        "colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},
        "hoist":false,"position":0,
        "permissions":"{}","managed":false,"mentionable":false,"flags":0}}"#,
        (Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES).bits()
    );
    let guild = FIXTURE.replacen(
        "\n  \"roles\": [],",
        &format!("\n  \"roles\": [{everyone}],"),
        1,
    );
    running
        .connection
        .dispatch("GUILD_CREATE", &guild)
        .await
        .unwrap();
    send(&mut running, 100, 40, "!config get lang", &in_guild(&[])).await;
    send(&mut running, 101, 40, "!config set lang de", &in_guild(&[])).await;
    let bodies = posted(&running, 2).await;
    assert!(
        reply_to(&bodies, "100").contains("Manage Server"),
        "{bodies:?}"
    );
    assert_eq!(reply_to(&bodies, "101"), "lang = de");
    running.stop_within(LIMIT).await;
}

#[test]
fn group_subcommands_without_a_prefix_form_do_not_build() {
    /// Slash only
    #[command(name = "only")]
    async fn slash_only(ctx: Ctx) -> Result {
        let _ = ctx;
        Ok(())
    }
    /// Mixed
    #[group(prefix, subcommands(slash_only))]
    pub struct mixed;

    let error = builder(PrefixConfig::new().prefix("!"))
        .commands(mixed)
        .build()
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("`mixed only` has no prefix form"),
        "{error}"
    );
}

async fn edit(running: &mut Running, id: u64, content: &str) {
    running
        .connection
        .dispatch("MESSAGE_UPDATE", &message(id, &user(40), content, ""))
        .await
        .unwrap();
}

/// Waits until `count` calls of `method` to `route` were made.
async fn calls(
    running: &Running,
    method: Method,
    route: &str,
    count: usize,
) -> Vec<rda_test::mock::MockCall> {
    let clock = RealClock::new();
    timeout(LIMIT, async {
        loop {
            let calls = running.discord.calls_to(method, route);
            if calls.len() >= count {
                return calls;
            }
            clock.sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the calls are made")
}

/// Real time, with monotonic time moved forward on demand: the client
/// keeps working on real sockets while edit tracking sees time pass.
struct ShiftedClock {
    real: RealClock,
    shift: std::sync::atomic::AtomicU64,
}

impl ShiftedClock {
    fn shift(&self) -> std::time::Duration {
        std::time::Duration::from_nanos(self.shift.load(std::sync::atomic::Ordering::Relaxed))
    }

    fn advance(&self, by: std::time::Duration) {
        let nanos = u64::try_from(by.as_nanos()).unwrap();
        self.shift
            .fetch_add(nanos, std::sync::atomic::Ordering::Relaxed);
    }
}

impl rda_base::time::Clock for ShiftedClock {
    fn mono(&self) -> rda_base::time::Mono {
        self.real.mono() + self.shift()
    }
    fn wall(&self) -> rda_base::time::Wall {
        self.real.wall()
    }
    fn boot(&self) -> rda_base::time::Boot {
        self.real.boot()
    }
    fn sleep_until(&self, deadline: rda_base::time::Mono) -> rda_base::time::Sleep {
        let real = deadline.checked_sub(self.shift()).unwrap_or(deadline);
        self.real.sleep_until(real)
    }
    fn epoch(&self) -> rda_base::time::ClockEpoch {
        self.real.epoch()
    }
    fn subscribe_jumps(&self) -> rda_base::time::ClockJumps {
        self.real.subscribe_jumps()
    }
}

#[tokio::test]
async fn edited_invocations_run_again_and_edit_the_answer() {
    use rda::interaction::prefix::EditTracking;

    let clock = Arc::new(ShiftedClock {
        real: RealClock::new(),
        shift: std::sync::atomic::AtomicU64::new(0),
    });
    let tracking = EditTracking::new(std::time::Duration::from_secs(60)).track_deletion();
    let client = builder(PrefixConfig::new().prefix("!").edit_tracking(tracking))
        .clock(clock.clone())
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    running.discord.respond_always(
        Method::Patch,
        MESSAGE,
        MockResponse::json(200, message(900, &user(1), "edited", "")),
    );
    running
        .discord
        .respond_always(Method::Delete, MESSAGE, MockResponse::no_content());

    send(&mut running, 100, 40, "!roll 6", "").await;
    posted(&running, 1).await;
    // Same text (a link preview, a pin): nothing runs.
    edit(&mut running, 100, "!roll 6").await;
    edit(&mut running, 100, "!roll 8").await;
    let patches = calls(&running, Method::Patch, MESSAGE, 1).await;
    let body: serde_json::Value = serde_json::from_slice(&patches[0].body).unwrap();
    assert_eq!(body["content"], "message 100: d8");
    assert_eq!(
        body["embeds"],
        serde_json::json!([]),
        "the answer is replaced"
    );
    assert_eq!(body["attachments"], serde_json::json!([]));
    assert!(
        patches[0].path_and_query.ends_with("/messages/900"),
        "{}",
        patches[0].path_and_query
    );

    // A typo fixed by an edit runs the command it now names.
    send(&mut running, 101, 40, "!rol 4", "").await;
    edit(&mut running, 101, "!roll 4").await;
    let bodies = posted(&running, 2).await;
    assert_eq!(reply_to(&bodies, "101"), "message 101: d4");

    // Past the window, edits are ignored and deletions keep the answer.
    clock.advance(std::time::Duration::from_secs(61));
    edit(&mut running, 100, "!roll 9").await;
    running
        .connection
        .dispatch(
            "MESSAGE_DELETE",
            &format!(r#"{{"id": "101", "channel_id": "{TEXT}"}}"#),
        )
        .await
        .unwrap();
    // A new invocation, deleted within the window, takes its answer along.
    send(&mut running, 102, 40, "!roll", "").await;
    posted(&running, 3).await;
    running
        .connection
        .dispatch(
            "MESSAGE_DELETE",
            &format!(r#"{{"id": "102", "channel_id": "{TEXT}"}}"#),
        )
        .await
        .unwrap();
    let deletes = calls(&running, Method::Delete, MESSAGE, 1).await;
    assert!(
        deletes[0].path_and_query.ends_with("/messages/900"),
        "{}",
        deletes[0].path_and_query
    );
    assert_eq!(running.discord.calls_to(Method::Patch, MESSAGE).len(), 1);
    assert_eq!(running.discord.calls_to(Method::Delete, MESSAGE).len(), 1);
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn invocations_deleted_in_bulk_take_their_answers_along() {
    use rda::interaction::prefix::EditTracking;

    const BULK: &str = "/channels/{channel_id}/messages/bulk-delete";

    for allowed in [true, false] {
        let tracking = EditTracking::new(std::time::Duration::from_secs(60)).track_deletion();
        let config = PrefixConfig::new().prefix("!").edit_tracking(tracking);
        let mut running = start_client(builder(config).build().unwrap()).await;
        running
            .discord
            .respond_always(Method::Delete, MESSAGE, MockResponse::no_content());
        let bulk = if allowed {
            MockResponse::no_content()
        } else {
            let body = r#"{"code": 50013, "message": "Missing Permissions"}"#;
            MockResponse::json(403, body.to_owned())
        };
        running.discord.respond_always(Method::Post, BULK, bulk);
        for id in [901_u64, 902, 903] {
            let sent = MockResponse::json(200, message(id, &user(1), "sent", ""));
            running.discord.respond(Method::Post, MESSAGES, sent);
            send(&mut running, id - 800, 40, "!roll", "").await;
            posted(&running, usize::try_from(id - 900).unwrap()).await;
        }
        // 903, the answer to 103, was deleted with the invocations.
        let ids = r#"["101", "102", "103", "903", "99"]"#;
        running
            .connection
            .dispatch(
                "MESSAGE_DELETE_BULK",
                &format!(r#"{{"ids": {ids}, "channel_id": "{TEXT}"}}"#),
            )
            .await
            .unwrap();
        let requests = calls(&running, Method::Post, BULK, 1).await;
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["messages"], serde_json::json!(["901", "902"]));
        if !allowed {
            // Its own messages the bot may delete, one by one.
            let deletes = calls(&running, Method::Delete, MESSAGE, 2).await;
            let paths = deletes.iter().map(|call| call.path_and_query.as_str());
            for (path, id) in paths.zip(["/messages/901", "/messages/902"]) {
                assert!(path.ends_with(id), "{path}");
            }
        }
        let single = running.discord.calls_to(Method::Delete, MESSAGE).len();
        assert_eq!(single, if allowed { 0 } else { 2 });
        running.stop_within(LIMIT).await;
    }
}

#[tokio::test]
async fn prefix_help_lists_and_explains_prefix_commands() {
    let client = builder(PrefixConfig::new().prefix("?"))
        .commands((
            settings,
            rda::builtins::prefix_help().aliases(["commands"]),
            rda::builtins::help(),
        ))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "?help", "").await;
    send(&mut running, 101, 40, "?help cfg PUT", "").await;
    send(&mut running, 102, 40, "?commands config", "").await;
    send(&mut running, 103, 40, "?help nothing", "").await;
    let bodies = posted(&running, 4).await;
    let embed = |id: &str| {
        bodies
            .iter()
            .find(|body| body["message_reference"]["message_id"] == id)
            .map(|body| body["embeds"][0].clone())
            .unwrap()
    };
    let list = embed("100")["description"].as_str().unwrap().to_owned();
    assert!(list.contains("`?roll`: Rolls a die"), "{list}");
    assert!(list.contains("`?config set`: Sets a setting"), "{list}");
    assert!(list.contains("`?config advanced reset`"), "{list}");
    assert!(list.contains("`?help`"), "{list}");
    assert!(!list.contains("`?shutdown`"), "owner-only: {list}");
    let set = embed("101");
    assert_eq!(set["title"], "?config set");
    let about = set["description"].as_str().unwrap();
    assert!(about.contains("`?config set <key> <value...>`"), "{about}");
    assert!(about.contains("**Aliases**: `put`"), "{about}");
    assert!(about.contains("`key`: Setting (required)"), "{about}");
    let group = embed("102");
    assert_eq!(group["title"], "?config");
    let lines = group["description"].as_str().unwrap();
    assert!(lines.contains("`?config get`"), "{lines}");
    assert!(!lines.contains("`?roll`"), "{lines}");
    assert_eq!(embed("103")["description"], "There is no such command.");
    running.stop_within(LIMIT).await;
}

/// Shows how it was invoked
#[command(name = "how", prefix, aliases = ["h"])]
async fn info_how(ctx: Ctx, #[option(desc = "Anything", rest)] _text: Option<String>) -> Result {
    ctx.reply(format!("{} via {:?}", ctx.invocation(), ctx.prefix()))
        .await?;
    Ok(())
}

/// Tells things
#[group(name = "info", prefix, aliases = ["i"], subcommands(info_how))]
pub struct info;

#[tokio::test]
async fn the_invocation_is_shown_as_typed() {
    let client = builder(PrefixConfig::new().prefixes(["!", "bot "]))
        .commands(info)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "!info how", "").await;
    send(&mut running, 101, 40, "bot I  H  some text", "").await;
    send(&mut running, 102, 40, "<@1> info how", "").await;
    let bodies = posted(&running, 3).await;
    assert_eq!(reply_to(&bodies, "100"), r#"!info how via Some("!")"#);
    assert_eq!(reply_to(&bodies, "101"), r#"bot I  H via Some("bot ")"#);
    assert_eq!(
        reply_to(&bodies, "102"),
        r#"<@1> info how via Some("<@1> ")"#
    );

    running.interaction(&info_slash(50, 40)).await;
    let callbacks = running.callbacks(1).await;
    assert!(
        callbacks[0].contains("/info how via None"),
        "{}",
        callbacks[0]
    );
    running.stop_within(LIMIT).await;
}

/// `/info how` used by `user` (interaction `id`).
fn info_slash(id: u64, user: u64) -> String {
    format!(
        r#"{{"id": "{id}", "application_id": "3", "type": 2, "token": "tok-{id}", "version": 1,
        "channel_id": "20", "user": {{"id": "{user}", "username": "tester", "discriminator": "0"}},
        "data": {{"id": "11", "name": "info", "type": 1,
            "options": [{{"name": "how", "type": 1, "options": []}}]}}}}"#
    )
}

/// Lets a command go on when the test says so.
struct Gate(Arc<tokio::sync::Notify>);

/// Works for a while
#[command(prefix_only, typing)]
async fn report(ctx: Ctx, State(gate): State<Gate>) -> Result {
    gate.0.notified().await;
    ctx.reply("report ready").await?;
    Ok(())
}

#[tokio::test]
async fn a_typing_command_shows_the_indicator_while_it_runs() {
    const TYPING: &str = "/channels/{channel_id}/typing";
    let gate = Arc::new(tokio::sync::Notify::new());
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(report)
        .state(Gate(Arc::clone(&gate)))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    running
        .discord
        .respond_always(Method::Post, TYPING, MockResponse::no_content());
    send(&mut running, 100, 40, "!report extra", "").await;
    assert!(
        posted(&running, 1).await[0]["content"]
            .as_str()
            .unwrap()
            .starts_with("❌")
    );
    send(&mut running, 101, 40, "!report", "").await;
    let clock = RealClock::new();
    timeout(LIMIT, async {
        while running.discord.calls_to(Method::Post, TYPING).is_empty() {
            clock.sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the indicator is shown");
    gate.notify_one();
    let bodies = posted(&running, 2).await;
    assert_eq!(reply_to(&bodies, "101"), "report ready");
    let typing = running.discord.calls_to(Method::Post, TYPING);
    assert_eq!(
        typing.len(),
        1,
        "once, and not for the use refused for its text"
    );
    assert!(
        typing[0]
            .path_and_query
            .contains(&format!("/channels/{TEXT}/typing"))
    );
    running.stop_within(LIMIT).await;
}

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct PrefixSettings {
    prefix: Option<String>,
}

impl rda::config::ConfigSection for PrefixSettings {
    const NAME: &'static str = "prefix";
}

/// Sets the prefix
#[command(prefix, guild_only)]
async fn setprefix(
    ctx: Ctx,
    mut stored: rda::config::GuildConfig<PrefixSettings>,
    #[option(desc = "The new prefix")] prefix: String,
) -> Result {
    stored
        .update(|stored| stored.prefix = Some(prefix.clone()))
        .await?;
    ctx.reply(format!("prefix {prefix}")).await?;
    Ok(())
}

#[tokio::test]
async fn a_servers_prefix_comes_from_its_settings() {
    let config = PrefixConfig::new().guild_config(|stored: &PrefixSettings| {
        Prefixes::from(stored.prefix.as_deref().unwrap_or("!"))
    });
    let client = builder(config)
        .commands(setprefix)
        .store(rda::store::Store::in_memory_with_clock(Arc::new(
            RealClock::new(),
        )))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    let guild = in_guild(&[]);
    send(&mut running, 100, 40, "?roll 3", &guild).await;
    send(&mut running, 101, 40, "!setprefix ?", &guild).await;
    assert_eq!(posted(&running, 1).await[0]["content"], "prefix ?");
    send(&mut running, 102, 40, "!roll 4", &guild).await;
    send(&mut running, 103, 40, "?roll 5", &guild).await;
    // DMs keep the static prefixes and the mention only.
    send(&mut running, 104, 40, "<@1> roll 6", "").await;
    let bodies = posted(&running, 3).await;
    assert_eq!(bodies.len(), 3, "{bodies:?}");
    assert_eq!(reply_to(&bodies, "103"), "message 103: d5");
    assert_eq!(reply_to(&bodies, "104"), "message 104: d6");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn a_slow_prefix_lookup_leaves_the_other_triggers() {
    let config = PrefixConfig::new()
        .prefix("!")
        .dynamic_async(
            |_message: Arc<rda_model::gateway::MessageCreate>, _ctx: EventCtx| async {
                std::future::pending::<()>().await;
                Ok(Prefixes::from("?"))
            },
        )
        .lookup_timeout(std::time::Duration::from_millis(50));
    let mut running = start(config).await;
    send(&mut running, 100, 40, "?roll 3", "").await;
    send(&mut running, 101, 40, "!roll 4", "").await;
    let bodies = posted(&running, 1).await;
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert_eq!(bodies[0]["content"], "message 101: d4");
    running.stop_within(LIMIT).await;
}

/// Shows a channel
#[command(prefix)]
async fn channel_info(ctx: Ctx, channel: ResolvedChannel) -> Result {
    ctx.reply(format!("channel {} {}", channel.id, channel.name))
        .await?;
    Ok(())
}

/// Shows a voice channel
#[command(prefix)]
async fn voice_info(ctx: Ctx, channel: rda::interaction::resolved::VoiceChannel) -> Result {
    ctx.reply(format!("voice {}", channel.name)).await?;
    Ok(())
}

/// Quotes a message
#[command(prefix)]
async fn quote(ctx: Ctx, message: Message) -> Result {
    ctx.reply(format!("quote {} {}", message.id, message.content))
        .await?;
    Ok(())
}

#[tokio::test]
async fn channels_are_read_by_mention_id_or_name() {
    const CHANNEL: &str = "/channels/{channel_id}";
    const VOICE: u64 = 41_771_983_423_143_938;
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands((channel_info, voice_info))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    // Everyone may view channels.
    // discord: developers/topics/permissions.mdx (VIEW_CHANNEL 1 << 10)
    let everyone = format!(
        r#"
  "roles": [{{"id":"{GUILD}","name":"@everyone","color":0,
    "colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,
    "position":0,"permissions":"1024","managed":false,"mentionable":false,"flags":0}}],"#
    );
    let guild = FIXTURE.replacen("\n  \"roles\": [],", &everyone, 1);
    running
        .connection
        .dispatch("GUILD_CREATE", &guild)
        .await
        .unwrap();
    running.discord.respond_always(
        Method::Get,
        CHANNEL,
        MockResponse::json(404, r#"{"message": "Unknown Channel", "code": 10003}"#),
    );
    let here = in_guild(&[]);
    let script = [
        format!("!channel_info <#{TEXT}>"),
        "!channel_info #general".to_owned(),
        "!channel_info VOICE".to_owned(),
        "!channel_info \\\"a thread\\\"".to_owned(),
        "!channel_info 41771983423143999".to_owned(),
        format!("!voice_info {TEXT}"),
        "!voice_info voice".to_owned(),
    ];
    for (offset, content) in script.iter().enumerate() {
        send(&mut running, 100 + offset as u64, 40, content, &here).await;
    }
    send(&mut running, 120, 40, "!channel_info general", "").await;
    let bodies = posted(&running, script.len() + 1).await;
    let expected = [
        format!("channel {TEXT} general"),
        format!("channel {TEXT} general"),
        format!("channel {VOICE} Voice"),
        "channel 41771983423143939 a thread".to_owned(),
        "❌ Argument 1: there is no channel with the ID `41771983423143999` here.".to_owned(),
        format!("❌ Argument 1: <#{TEXT}> is not a voice channel."),
        "voice Voice".to_owned(),
    ];
    for (offset, expected) in expected.iter().enumerate() {
        let id = (100 + offset).to_string();
        assert_eq!(&reply_to(&bodies, &id), expected, "message {id}");
    }
    assert_eq!(reply_to(&bodies, "120"), "❌ This only works in a server.");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn a_channel_counts_as_hidden_while_the_cache_cannot_tell() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(channel_info)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    // No roles are cached yet, so the member's permissions are unknown.
    running
        .connection
        .dispatch("GUILD_CREATE", FIXTURE)
        .await
        .unwrap();
    let here = in_guild(&[]);
    send(
        &mut running,
        130,
        40,
        &format!("!channel_info {TEXT}"),
        &here,
    )
    .await;
    let bodies = posted(&running, 1).await;
    let reply = reply_to(&bodies, "130");
    assert!(reply.starts_with("❌"), "{reply}");
    assert!(!reply.contains("general"), "{reply}");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn messages_are_read_by_link_or_id() {
    const VOICE: u64 = 41_771_983_423_143_938;
    const QUOTED: u64 = 80_351_110_224_678_955;
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(quote)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    // Everyone may view channels and read their history.
    // discord: developers/topics/permissions.mdx (VIEW_CHANNEL 1 << 10,
    // READ_MESSAGE_HISTORY 1 << 16)
    let everyone = format!(
        r#"
  "roles": [{{"id":"{GUILD}","name":"@everyone","color":0,
    "colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,
    "position":0,"permissions":"66560","managed":false,"mentionable":false,"flags":0}}],"#
    );
    let guild = FIXTURE.replacen("\n  \"roles\": [],", &everyone, 1);
    running
        .connection
        .dispatch("GUILD_CREATE", &guild)
        .await
        .unwrap();
    let found = || MockResponse::json(200, message(QUOTED, &user(41), "quoted", ""));
    running.discord.respond(Method::Get, MESSAGE, found());
    running.discord.respond(Method::Get, MESSAGE, found());
    // discord: developers/topics/opcodes-and-status-codes.mdx (10008
    // Unknown message, 50001 Missing access)
    running.discord.respond(
        Method::Get,
        MESSAGE,
        MockResponse::error(404, 10008, "Unknown Message"),
    );
    running.discord.respond(
        Method::Get,
        MESSAGE,
        MockResponse::error(403, 50001, "Missing Access"),
    );
    let here = in_guild(&[]);
    let link = format!("https://discord.com/channels/{GUILD}/{VOICE}/{QUOTED}");
    let elsewhere = format!("https://discord.com/channels/{}/{TEXT}/{QUOTED}", GUILD + 1);
    let script = [
        format!("!quote {QUOTED}"),
        format!("!quote {link}"),
        format!("!quote {elsewhere}"),
        format!("!quote {TEXT}-{QUOTED}"),
        format!("!quote {QUOTED}"),
    ];
    for (offset, content) in script.iter().enumerate() {
        send(&mut running, 100 + offset as u64, 40, content, &here).await;
    }
    send(&mut running, 120, 40, &format!("!quote {link}"), "").await;
    let bodies = posted(&running, script.len() + 1).await;
    let expected = [
        format!("quote {QUOTED} quoted"),
        format!("quote {QUOTED} quoted"),
        "❌ Argument 1: that message is not in this server; link a message from here.".to_owned(),
        format!("❌ Argument 1: there is no message with the ID `{QUOTED}` in <#{TEXT}>."),
        format!(
            "❌ Argument 1: I can't read messages in <#{TEXT}>; I need the View Channel and \
             Read Message History permissions there."
        ),
    ];
    for (offset, expected) in expected.iter().enumerate() {
        let id = (100 + offset).to_string();
        assert_eq!(&reply_to(&bodies, &id), expected, "message {id}");
    }
    assert!(
        reply_to(&bodies, "120").contains("not in this server"),
        "a DM cannot name a server's message: {}",
        reply_to(&bodies, "120")
    );
    let fetched: Vec<_> = running
        .discord
        .calls_to(Method::Get, MESSAGE)
        .iter()
        .map(|call| call.path_and_query.clone())
        .collect();
    assert_eq!(fetched.len(), 4, "{fetched:?}");
    assert!(fetched[1].contains(&format!("/channels/{VOICE}/messages/{QUOTED}")));

    // The slash form reads the same text from a string option.
    running
        .discord
        .respond_always(Method::Get, MESSAGE, found());
    let interaction = format!(
        r#"{{"id": "60", "application_id": "3", "type": 2, "token": "tok-60", "version": 1,
        "channel_id": "20", "user": {{"id": "40", "username": "tester", "discriminator": "0"}},
        "data": {{"id": "11", "name": "quote", "type": 1,
            "options": [{{"name": "message", "type": 3, "value": "{QUOTED}"}}]}}}}"#
    );
    running.interaction(&interaction).await;
    let callbacks = running.callbacks(1).await;
    assert!(
        callbacks[0].contains(&format!("quote {QUOTED} quoted")),
        "{}",
        callbacks[0]
    );
    running.stop_within(LIMIT).await;
}

/// Tags users
#[command(prefix_only)]
async fn tag(
    ctx: Ctx,
    #[option(greedy)] users: Vec<UserId>,
    #[option(flag)] silent: bool,
    #[option(rest)] text: Option<String>,
) -> Result {
    let text = text.unwrap_or_default();
    ctx.reply(format!("{} users, silent {silent}: {text}", users.len()))
        .await?;
    Ok(())
}

/// Pings
#[command(prefix)]
async fn ping(ctx: Ctx, #[option(flag)] loud: bool) -> Result {
    ctx.reply(format!("pong, loud {loud}")).await?;
    Ok(())
}

#[tokio::test]
async fn greedy_lists_and_flags_are_read_from_the_text() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands((tag, ping))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    let script = [
        "!tag <@80351110224678912> 41771983423143937 hello there --silent",
        "!tag --SILENT <@80351110224678912> hi",
        "!tag hello",
        "!tag <@80351110224678912> \\\"--silent\\\"",
        "!ping",
        "!ping —loud",
    ];
    for (offset, content) in script.iter().enumerate() {
        send(&mut running, 100 + offset as u64, 40, content, "").await;
    }
    let bodies = posted(&running, script.len()).await;
    assert_eq!(
        reply_to(&bodies, "100"),
        "2 users, silent true: hello there"
    );
    assert_eq!(reply_to(&bodies, "101"), "1 users, silent true: hi");
    let error = reply_to(&bodies, "102");
    assert!(error.starts_with("❌ Argument 1: "), "{error}");
    assert_eq!(
        reply_to(&bodies, "103"),
        "1 users, silent false: \"--silent\"",
        "a quoted flag is text"
    );
    assert_eq!(reply_to(&bodies, "104"), "pong, loud false");
    assert_eq!(reply_to(&bodies, "105"), "pong, loud true");

    // The slash form of a flag is an optional boolean option.
    let interaction = r#"{"id": "60", "application_id": "3", "type": 2, "token": "tok-60",
        "version": 1, "channel_id": "20",
        "user": {"id": "40", "username": "tester", "discriminator": "0"},
        "data": {"id": "11", "name": "ping", "type": 1,
            "options": [{"name": "loud", "type": 5, "value": true}]}}"#;
    running.interaction(interaction).await;
    let callbacks = running.callbacks(1).await;
    assert!(callbacks[0].contains("pong, loud true"), "{}", callbacks[0]);
    running.stop_within(LIMIT).await;
}

/// Warns somebody
#[command(prefix_only)]
async fn warn(
    ctx: Ctx,
    user: UserId,
    points: Option<u8>,
    #[option(flag)] kind: Option<String>,
    #[option(flag)] silent: bool,
    #[option(rest)] reason: String,
) -> Result {
    ctx.reply(format!("{user} {points:?} {kind:?} {silent}: {reason}"))
        .await?;
    Ok(())
}

#[tokio::test]
async fn free_text_may_have_any_quotes_and_any_number_of_words() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands((tag, warn))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    let long = "word ".repeat(100);
    let long = long.trim_end();
    let script = [
        format!("!warn 41771983423143937 {long} --silent"),
        r#"!warn 41771983423143937 \"free nitro\", scam --silent link"#.to_owned(),
        "!warn 41771983423143937 2 'tis --kind=spam the 'last time".to_owned(),
        "!tag 41771983423143937 80351110224678912 'cause of spam".to_owned(),
        r#"!warn 41771983423143937 --kind \"open text"#.to_owned(),
    ];
    for (offset, content) in script.iter().enumerate() {
        send(&mut running, 100 + offset as u64, 40, content, "").await;
    }
    let bodies = posted(&running, script.len()).await;
    assert_eq!(
        reply_to(&bodies, "100"),
        format!("41771983423143937 None None true: {long}")
    );
    assert_eq!(
        reply_to(&bodies, "101"),
        "41771983423143937 None None true: \"free nitro\", scam  link"
    );
    assert_eq!(
        reply_to(&bodies, "102"),
        "41771983423143937 Some(2) Some(\"spam\") false: 'tis  the 'last time"
    );
    assert_eq!(
        reply_to(&bodies, "103"),
        "2 users, silent false: 'cause of spam"
    );
    let error = reply_to(&bodies, "104");
    assert!(error.starts_with("❌ `--kind`"), "{error}");
    running.stop_within(LIMIT).await;
}

/// Lists warnings
#[command(prefix)]
async fn warnings(
    ctx: Ctx,
    #[option(flag, max = 30)] days: Option<u8>,
    #[option(flag, default = "all")] kind: String,
    #[option(rest)] text: Option<String>,
) -> Result {
    ctx.reply(format!("{days:?} {kind:?} {text:?}")).await?;
    Ok(())
}

/// Closes a case
#[command(prefix)]
async fn close(ctx: Ctx, #[option(flag)] case: u64, #[option(flag)] quiet: bool) -> Result {
    ctx.reply(format!("{case} {quiet}")).await?;
    Ok(())
}

#[tokio::test]
async fn flags_with_a_value_are_read_from_the_text() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands((warnings, close))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    // The message text (escaped for JSON) and the start of the reply.
    let script = [
        ("!warnings", r#"None "all" None"#),
        ("!warnings a --days 7 b", r#"Some(7) "all" Some("a  b")"#),
        ("!warnings --DAYS=7 --kind spam", r#"Some(7) "spam" None"#),
        (
            r#"!warnings —days 7 --kind=\"two words\" x"#,
            r#"Some(7) "two words" Some("x")"#,
        ),
        (
            r#"!warnings \"--days\" 7"#,
            r#"None "all" Some("\"--days\" 7")"#,
        ),
        ("!warnings --days", "❌ `--days` needs a value"),
        ("!warnings --days --kind x", "❌ `--days` needs a value"),
        ("!warnings --days= 7", "❌ `--days` needs a value"),
        ("!warnings --days soon", "❌ `--days`: "),
        ("!warnings --days 1 --days 2", "❌ Use `--days` only once"),
        ("!warnings --days 31", "❌ "),
        ("!close --quiet --case 5", "5 true"),
        ("!close", "❌ This command needs `--case`"),
    ];
    for (offset, (content, _)) in script.iter().enumerate() {
        send(&mut running, 100 + offset as u64, 40, content, "").await;
    }
    let bodies = posted(&running, script.len()).await;
    for (offset, (content, expected)) in script.iter().enumerate() {
        let reply = reply_to(&bodies, &(100 + offset).to_string());
        assert!(reply.starts_with(expected), "{content}: {reply}");
    }
    running.stop_within(LIMIT).await;
}

/// Creates an embed
#[command(prefix)]
async fn make_embed(
    ctx: Ctx,
    #[option(rest)] fields: rda::interaction::prefix::KeyValueArgs,
) -> Result {
    let title = fields.get("title").unwrap_or("Untitled");
    ctx.reply(format!("{title} ({} fields)", fields.len()))
        .await?;
    Ok(())
}

/// Counts lines of code
#[command(prefix)]
async fn count_lines(
    ctx: Ctx,
    #[option(rest)] code: rda::interaction::prefix::CodeBlock,
) -> Result {
    let language = code.language().unwrap_or("plain text");
    ctx.reply(format!(
        "{} lines of {language}",
        code.code().lines().count()
    ))
    .await?;
    Ok(())
}

#[tokio::test]
async fn pairs_and_code_blocks_are_read_from_the_text() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands((make_embed, count_lines))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    // Escaped for the JSON of the message.
    let script = [
        r#"!make_embed title=\"Release notes\" color=blue"#,
        "!make_embed title",
        r"!count_lines ```rust\nfn a() {}\nfn b() {}\n```",
        "!count_lines plain",
    ];
    for (offset, content) in script.iter().enumerate() {
        send(&mut running, 100 + offset as u64, 40, content, "").await;
    }
    let bodies = posted(&running, script.len()).await;
    assert_eq!(reply_to(&bodies, "100"), "Release notes (2 fields)");
    let error = reply_to(&bodies, "101");
    assert!(
        error.starts_with("❌ Argument 1: expected a key=value pair"),
        "{error}"
    );
    assert_eq!(reply_to(&bodies, "102"), "2 lines of rust");
    let error = reply_to(&bodies, "103");
    assert!(
        error.starts_with("❌ Argument 1: expected a code block"),
        "{error}"
    );
    running.stop_within(LIMIT).await;
}

#[test]
fn prefix_forms_describe_how_their_parameters_are_typed() {
    use rda::interaction::command::Command;
    use rda::interaction::prefix::PrefixArgKind;

    let usage = |command: &dyn Command| command.prefix().unwrap().usage().unwrap();
    assert_eq!(usage(&tag), "tag <users...> [--silent] [text...]");
    assert_eq!(usage(&ping), "ping [--loud]");
    assert_eq!(usage(&make_embed), "make_embed <fields (key=value ...)>");
    assert_eq!(usage(&count_lines), "count_lines <code (code block)>");
    assert_eq!(usage(&roll), "roll [sides]");
    assert_eq!(usage(&echo), "echo <times> <text...>");
    assert_eq!(usage(&secret), "secret");
    let args = tag.prefix().unwrap().args.unwrap();
    let kinds: Vec<_> = args.iter().map(|arg| arg.kind).collect();
    assert_eq!(
        kinds,
        [
            PrefixArgKind::Greedy,
            PrefixArgKind::Flag,
            PrefixArgKind::Rest
        ]
    );
    assert!(args[0].required && !args[1].required && !args[2].required);
}

#[tokio::test]
async fn prefix_help_shows_how_each_parameter_is_typed() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands((tag, make_embed, count_lines, rda::builtins::prefix_help()))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "!help tag", "").await;
    send(&mut running, 101, 40, "!help make_embed", "").await;
    send(&mut running, 102, 40, "!help count_lines", "").await;
    let bodies = posted(&running, 3).await;
    let description = |id: &str| {
        bodies
            .iter()
            .find(|body| body["message_reference"]["message_id"] == id)
            .and_then(|body| body["embeds"][0]["description"].as_str())
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        description("100"),
        "Tags users\n\n\
         **Usage**: `!tag <users...> [--silent] [text...]`\n\n\
         **Options**\n\
         `users`: users (required)\n\
         `--silent`: silent\n\
         `text`: text"
    );
    assert_eq!(
        description("101"),
        "Creates an embed\n\n\
         **Usage**: `!make_embed <fields (key=value ...)>`\n\n\
         **Options**\n\
         `fields`: fields (required)"
    );
    assert_eq!(
        description("102"),
        "Counts lines of code\n\n\
         **Usage**: `!count_lines <code (code block)>`\n\n\
         **Options**\n\
         `code`: code (required)"
    );
    running.stop_within(LIMIT).await;
}

/// Feeds the pet
#[command(prefix, cooldown = per_user(hours(1)))]
async fn feed(ctx: Ctx, times: u8) -> Result {
    ctx.reply(format!("fed {times}")).await?;
    Ok(())
}

#[tokio::test]
async fn a_typo_in_the_arguments_costs_no_cooldown() {
    let config = PrefixConfig::new().prefix("!");
    let mut running = start_client(builder(config).commands(feed).build().unwrap()).await;
    send(&mut running, 100, 40, "!feed twice", "").await;
    send(&mut running, 101, 40, "!feed 2", "").await;
    send(&mut running, 102, 40, "!feed 3", "").await;
    let bodies = posted(&running, 3).await;
    let text = |index: usize| bodies[index]["content"].as_str().unwrap();
    assert!(text(0).contains("Argument 1"), "{}", text(0));
    assert_eq!(text(1), "fed 2");
    assert!(text(2).contains("Slow down"), "{}", text(2));
    running.stop_within(LIMIT).await;
}

/// Pays coins
#[command(prefix)]
async fn pay(ctx: Ctx, coins: u32) -> Result {
    ctx.reply(format!("paid {coins}")).await?;
    Ok(())
}

/// Remembers a text
#[command(prefix, rerun_on_edit)]
async fn remember(ctx: Ctx, #[option(rest)] text: String) -> Result {
    let verb = if ctx.is_rerun() { "changed" } else { "added" };
    ctx.reply(format!("{verb} {text}")).await?;
    Ok(())
}

#[tokio::test]
async fn commands_can_run_once_and_tell_a_rerun_apart() {
    use rda::interaction::prefix::EditTracking;

    let tracking = EditTracking::new(std::time::Duration::from_secs(600));
    let client = builder(PrefixConfig::new().prefix("!").edit_tracking(tracking))
        .commands((pay, remember))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    running.discord.respond_always(
        Method::Patch,
        MESSAGE,
        MockResponse::json(200, message(900, &user(1), "edited", "")),
    );
    let patched = |calls: &[rda_test::mock::MockCall], index: usize| {
        let body: serde_json::Value = serde_json::from_slice(&calls[index].body).unwrap();
        body["content"].as_str().unwrap().to_owned()
    };

    // A parameter that could not be read did not pay; the corrected text
    // does, once.
    send(&mut running, 100, 40, "!pay ten", "").await;
    posted(&running, 1).await;
    edit(&mut running, 100, "!pay 10").await;
    let patches = calls(&running, Method::Patch, MESSAGE, 1).await;
    assert_eq!(patched(&patches, 0), "paid 10");
    edit(&mut running, 100, "!pay 20").await;

    // Another command in the same message is a first run.
    edit(&mut running, 100, "!remember milk").await;
    let patches = calls(&running, Method::Patch, MESSAGE, 2).await;
    assert_eq!(patched(&patches, 1), "added milk", "`!pay 20` did not run");
    edit(&mut running, 100, "!remember tea").await;
    let patches = calls(&running, Method::Patch, MESSAGE, 3).await;
    assert_eq!(patched(&patches, 2), "changed tea");
    running.stop_within(LIMIT).await;
}

/// Shows a page
#[command(name = "show", prefix)]
async fn wiki_show(ctx: Ctx, #[option(rest)] name: Option<String>) -> Result {
    ctx.reply(format!("page {name:?} by {}", ctx.invocation()))
        .await?;
    Ok(())
}

/// Adds a page
#[command(name = "add", prefix)]
async fn wiki_add(ctx: Ctx, name: String) -> Result {
    ctx.reply(format!("added {name}")).await?;
    Ok(())
}

/// Shows a note
#[command(name = "show", prefix)]
async fn note_show(ctx: Ctx, id: u32) -> Result {
    ctx.reply(format!("note {id}")).await?;
    Ok(())
}

/// Deletes a note
#[command(name = "delete", prefix, rerun_on_edit = false)]
async fn note_delete(ctx: Ctx, id: u32) -> Result {
    ctx.reply(format!("deleted {id}")).await?;
    Ok(())
}

/// Keeps notes
#[group(prefix, subcommands(note_show, note_delete), rerun_on_edit)]
pub struct jotter;

#[tokio::test]
async fn a_group_lets_its_subcommands_run_again() {
    use rda::interaction::prefix::EditTracking;

    let tracking = EditTracking::new(std::time::Duration::from_secs(600));
    let client = builder(PrefixConfig::new().prefix("!").edit_tracking(tracking))
        .commands(jotter)
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    running.discord.respond_always(
        Method::Patch,
        MESSAGE,
        MockResponse::json(200, message(900, &user(1), "edited", "")),
    );
    send(&mut running, 100, 40, "!jotter delete 1", "").await;
    posted(&running, 1).await;
    edit(&mut running, 100, "!jotter delete 2").await;
    edit(&mut running, 100, "!jotter show 3").await;
    edit(&mut running, 100, "!jotter show 4").await;
    let patches = calls(&running, Method::Patch, MESSAGE, 2).await;
    let content = |index: usize| {
        let body: serde_json::Value = serde_json::from_slice(&patches[index].body).unwrap();
        body["content"].as_str().unwrap().to_owned()
    };
    assert_eq!((content(0), content(1)), ("note 3".into(), "note 4".into()));
    running.stop_within(LIMIT).await;
}

/// Reads and writes pages
#[group(prefix, subcommands(wiki_show, wiki_add), default = wiki_show)]
pub struct wiki;

#[tokio::test]
async fn a_group_runs_its_default_subcommand() {
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands((wiki, rda::builtins::prefix_help()))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "!wiki", "").await;
    send(&mut running, 101, 40, "!wiki server  rules", "").await;
    send(&mut running, 102, 40, "!wiki add rules", "").await;
    send(&mut running, 103, 40, "!wiki show rules", "").await;
    send(&mut running, 104, 40, "!help wiki show", "").await;
    let bodies = posted(&running, 5).await;
    assert_eq!(reply_to(&bodies, "100"), "page None by !wiki");
    assert_eq!(
        reply_to(&bodies, "101"),
        r#"page Some("server  rules") by !wiki"#
    );
    assert_eq!(reply_to(&bodies, "102"), "added rules");
    assert_eq!(
        reply_to(&bodies, "103"),
        r#"page Some("rules") by !wiki show"#
    );
    let help = bodies
        .iter()
        .find(|body| body["message_reference"]["message_id"] == "104")
        .unwrap();
    let about = help["embeds"][0]["description"].as_str().unwrap();
    assert!(about.contains("`!wiki [show] [name...]`"), "{about}");
    running.stop_within(LIMIT).await;
}

#[test]
fn a_default_subcommand_the_group_does_not_have_does_not_build() {
    struct Broken;
    impl rda::interaction::command::Command for Broken {
        fn spec(&self) -> rda_model::command::CommandSpec {
            rda::interaction::command::Command::spec(&wiki)
        }
        fn call(
            &self,
            _: rda::interaction::IncomingInteraction,
        ) -> rda_base::rt::BoxFuture<'static, Result> {
            Box::pin(async { Ok(()) })
        }
        fn prefix(&self) -> Option<rda::interaction::prefix::PrefixSpec> {
            rda::interaction::command::Command::prefix(&wiki)
                .map(|spec| spec.default_subcommand("list"))
        }
        fn prefix_subcommands(&self) -> Vec<Arc<dyn rda::interaction::command::Command>> {
            rda::interaction::command::Command::prefix_subcommands(&wiki)
        }
    }
    let error = builder(PrefixConfig::new().prefix("!"))
        .commands(Broken)
        .build()
        .unwrap_err();
    assert!(
        error.to_string().contains("no subcommand `list`"),
        "{error}"
    );
}

#[tokio::test]
async fn listed_bots_and_webhooks_invoke_commands() {
    let ids = [41, 43, 1].map(|id| UserId::new(id).unwrap());
    let mut running = start(PrefixConfig::new().prefix("!").allow_bots(ids)).await;
    let bot = |id: u64| {
        format!(r#"{{"id": "{id}", "username": "b", "discriminator": "0", "bot": true}}"#)
    };
    let webhook = |id: u64| format!(r#", "webhook_id": "{id}""#);
    for (id, author, extra) in [
        // Not listed, and the bot itself although it is.
        (100, bot(42), String::new()),
        (101, bot(1), String::new()),
        (102, bot(44), webhook(44)),
        (103, bot(41), String::new()),
        (104, bot(43), webhook(43)),
    ] {
        running
            .connection
            .dispatch("MESSAGE_CREATE", &message(id, &author, "!roll", &extra))
            .await
            .unwrap();
    }
    send(&mut running, 105, 40, "!roll", "").await;
    let bodies = posted(&running, 3).await;
    let mut answered: Vec<&str> = bodies
        .iter()
        .map(|body| body["message_reference"]["message_id"].as_str().unwrap())
        .collect();
    answered.sort_unstable();
    assert_eq!(answered, ["103", "104", "105"]);
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn interaction_middleware_and_extensions_reach_prefix_uses() {
    use rda::interaction::ctx::Extension;
    use rda::middleware;

    struct Seen(String);

    /// Tells what the middleware stored
    #[command(prefix)]
    async fn seen(ctx: Ctx, stored: Extension<Seen>, #[option(rest)] text: String) -> Result {
        ctx.reply(format!("{} {text}", stored.0.0)).await?;
        Ok(())
    }

    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(seen)
        .middleware(middleware::interaction(async |ctx: Ctx, next| {
            if ctx.user_id().get() == 66 {
                return Err(rda::Error::user("Blocked."));
            }
            ctx.insert_extension(Seen(format!("user {}", ctx.user_id())));
            next.run(ctx).await
        }))
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "!seen now", "").await;
    send(&mut running, 101, 66, "!seen now", "").await;
    let bodies = posted(&running, 2).await;
    assert_eq!(reply_to(&bodies, "100"), "user 40 now");
    assert_eq!(reply_to(&bodies, "101"), "❌ Blocked.");
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn an_event_handler_lists_the_commands() {
    use rda::event::{EventCtx, MessageCreate};

    let (sender, mut received) = tokio::sync::mpsc::unbounded_channel();
    let client = builder(PrefixConfig::new().prefix("!"))
        .commands(settings)
        .on(move |_: MessageCreate, ctx: EventCtx| {
            let _ = sender.send(ctx.commands());
            async { Ok(()) }
        })
        .build()
        .unwrap();
    let mut running = start_client(client).await;
    send(&mut running, 100, 40, "hello", "").await;
    let commands = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    let find = |name: &str| {
        commands
            .iter()
            .find(|command| command.name == name)
            .unwrap()
    };
    assert_eq!(find("roll").aliases, ["r"]);
    assert_eq!(find("config set").aliases, ["put"]);
    assert_eq!(find("config get").aliases, [""; 0]);
    assert_eq!(find("config set").description, "Sets a setting");
    running.stop_within(LIMIT).await;
}

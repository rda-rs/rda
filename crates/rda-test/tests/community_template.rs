//! The features of `rda new --template community` through a running client,
//! against a fake gateway and a mock Discord. The modules are the files the
//! template writes.

#![cfg(all(feature = "gateway", feature = "cache"))]
// The files are written for a binary of their own.
#![allow(unreachable_pub, clippy::print_stderr)]

use std::time::Duration;

use rda::cache::{CachePolicy, Lru};
use rda::client::{Client, ClientBuilder};
use rda::config::{ConfigSection, GuildConfig};
use rda::store::Store;
use rda_base::time::Clock as _;
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId, MessageId, RoleId};
use rda_model::secret::Token;
use rda_rt::tokio::RealClock;
use rda_test::mock::{MockCall, MockDiscord, MockResponse};
use rda_test::sent::SentMessage;
use serde_json::{Value, json};

mod support;

#[path = "../../rda-cli/templates/community/giveaways.rs.tmpl"]
mod giveaways;
#[path = "../../rda-cli/templates/community/server_log.rs.tmpl"]
mod server_log;
#[path = "../../rda-cli/templates/community/starboard.rs.tmpl"]
mod starboard;
#[path = "../../rda-cli/templates/community/tickets.rs.tmpl"]
mod tickets;
#[path = "../../rda-cli/templates/community/welcome.rs.tmpl"]
mod welcome;

const GUILD: u64 = 197_038_439_483_310_086;
const TEXT: u64 = 41_771_983_423_143_937;
/// Where the plugins post.
const BOARD: u64 = 600;
const MESSAGES: &str = "/channels/{channel_id}/messages";
const MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";
/// Approved privileged intents: GATEWAY_GUILD_MEMBERS_LIMITED and
/// GATEWAY_MESSAGE_CONTENT_LIMITED.
// discord: developers/resources/application.mdx, "Application Flags".
const APPROVED: u64 = (1 << 15) | (1 << 19);
const ADMINISTRATOR: u64 = 1 << 3;
const MANAGE_ROLES: u64 = 1 << 28;
const MENTION_EVERYONE: u64 = 1 << 17;
/// What the bot may do where an interaction comes from: everything.
const APP_PERMISSIONS: u64 = (1 << 51) - 1;
/// The role of the bot in [`guild_with_bot`].
const BOT_ROLE: u64 = 50;

fn guild() -> GuildId {
    GuildId::new(GUILD).unwrap()
}

fn board() -> ChannelId {
    ChannelId::new(BOARD).unwrap()
}

fn builder() -> ClientBuilder {
    Client::builder(Token::new("test.token").unwrap()).dev_guild(guild())
}

/// A store in which the guild has saved `settings`.
async fn store_with<T: ConfigSection>(settings: T) -> Store {
    let store = Store::in_memory();
    let mut saved = GuildConfig::<T>::load(&store, guild()).await.unwrap();
    saved
        .update(|saved| *saved = settings.clone())
        .await
        .unwrap();
    store
}

/// The fixture guild, in which everyone can see and write.
fn guild_create() -> String {
    let mut payload: Value = serde_json::from_str(include_str!(
        "../../rda-model/tests/fixtures/guild_create.json"
    ))
    .unwrap();
    payload["roles"] = json!([{"id": GUILD.to_string(), "name": "@everyone", "color": 0,
        "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null},
        "hoist": false, "position": 0, "permissions": "3072", "managed": false,
        "mentionable": false, "flags": 0}]);
    payload.to_string()
}

/// [`guild_create`] with [`BOARD`], which everyone sees as well.
fn guild_with_board() -> String {
    let mut guild: Value = serde_json::from_str(&guild_create()).unwrap();
    add_board(&mut guild);
    guild.to_string()
}

fn add_board(guild: &mut Value) {
    let mut board = guild["channels"][0].clone();
    board["id"] = json!(BOARD.to_string());
    guild["channels"].as_array_mut().unwrap().push(board);
}

/// [`guild_create`] with [`BOARD`], where everyone may also attach files,
/// `roles` (ID and permissions, the lowest first) and, above them, the bot
/// with the role [`BOT_ROLE`] of an administrator.
fn guild_with_bot(roles: &[(u64, u64)]) -> String {
    let mut guild: Value = serde_json::from_str(&guild_create()).unwrap();
    // View Channel, Send Messages and Attach Files.
    let everyone = 3072 | (1 << 15);
    guild["roles"][0]["permissions"] = json!(everyone.to_string());
    let bot_role = (BOT_ROLE, ADMINISTRATOR);
    for (position, (id, permissions)) in (1..).zip(roles.iter().copied().chain([bot_role])) {
        let role = role(id, position, permissions);
        guild["roles"].as_array_mut().unwrap().push(role);
    }
    add_board(&mut guild);
    let mut bot = guild["members"][0].clone();
    // The user the fake gateway names in READY.
    bot["user"]["id"] = json!("1");
    bot["roles"] = json!([BOT_ROLE.to_string()]);
    guild["members"].as_array_mut().unwrap().push(bot);
    guild.to_string()
}

/// A role as Discord sends it, which everyone may mention.
fn role(id: u64, position: u64, permissions: u64) -> Value {
    json!({"id": id.to_string(), "name": format!("role {id}"), "color": 0,
        "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null},
        "hoist": false, "position": position, "permissions": permissions.to_string(),
        "managed": false, "mentionable": true, "flags": 0})
}

fn message(id: u64, channel: u64, content: &str, extra: &Value) -> Value {
    let mut message = json!({"id": id.to_string(), "channel_id": channel.to_string(),
        "author": {"id": "7", "username": "sam", "discriminator": "0"}, "content": content,
        "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null, "tts": false,
        "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
        "embeds": [], "pinned": false, "type": 0});
    for (key, value) in extra.as_object().unwrap() {
        message[key] = value.clone();
    }
    message
}

/// Lets the bot send messages, which all get the ID 1400000000000000901.
fn accept_messages(discord: &MockDiscord) {
    let sent = message(1_400_000_000_000_000_901, BOARD, "", &json!({})).to_string();
    discord.respond_always(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, sent.clone()),
    );
    discord.respond_always(Method::Patch, MESSAGE, MockResponse::json(200, sent));
    discord.respond_always(Method::Delete, MESSAGE, MockResponse::no_content());
}

/// The calls to an operation once there are `count` of them.
async fn calls(
    discord: &MockDiscord,
    method: Method,
    template: &str,
    count: usize,
) -> Vec<MockCall> {
    let clock = RealClock::new();
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let calls = discord.calls_to(method, template);
            if calls.len() >= count {
                return calls;
            }
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        let calls: Vec<_> = discord
            .calls()
            .iter()
            .map(|call| format!("{call} {}", call.json()))
            .collect();
        panic!("{count} x {template}, but got:\n{}", calls.join("\n"))
    })
}

async fn sent(discord: &MockDiscord, count: usize) -> Vec<SentMessage> {
    let calls = calls(discord, Method::Post, MESSAGES, count).await;
    calls.iter().map(MockCall::message).collect()
}

/// An interaction in the guild, by a member with `permissions`.
fn interaction(id: u64, kind: u8, permissions: u64, data: &Value, message: Option<u64>) -> String {
    let mut payload = json!({"id": id.to_string(), "application_id": "3", "type": kind,
        "token": format!("tok-{id}"), "version": 1, "guild_id": GUILD.to_string(),
        "channel_id": TEXT.to_string(), "channel": {"id": TEXT.to_string(), "type": 0},
        "app_permissions": APP_PERMISSIONS.to_string(),
        "member": {"user": {"id": "7", "username": "sam", "discriminator": "0"}, "roles": [],
            "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false, "flags": 0,
            "permissions": permissions.to_string()},
        "data": data});
    if let Some(message) = message {
        payload["message"] = json!({"id": message.to_string()});
    }
    payload.to_string()
}

fn click(id: u64, permissions: u64, message: u64, custom_id: &str) -> String {
    let data = json!({"custom_id": custom_id, "component_type": 2});
    interaction(id, 3, permissions, &data, Some(message))
}

#[tokio::test]
async fn the_server_log_reports_moderation_and_messages() {
    let client = builder()
        .cache(CachePolicy::default().messages(Lru(10)))
        .store(
            store_with(server_log::Settings {
                channel: Some(board()),
            })
            .await,
        )
        .plugin_fn(server_log::plugin)
        .build()
        .unwrap();
    let mut running = support::connected_with_flags(&client, APPROVED).await;
    accept_messages(&running.discord);
    let written = |id: u64, text: &str, bot: bool| {
        message(
            id,
            TEXT,
            text,
            &json!({"guild_id": GUILD.to_string(), "author":
            {"id": "7", "username": "sam", "discriminator": "0", "bot": bot}}),
        )
        .to_string()
    };
    let entry = |guild: u64| {
        json!({"id": "50", "guild_id": guild.to_string(), "action_type": 22, "user_id": "8",
            "target_id": "7", "reason": "*spam*"})
        .to_string()
    };
    let gone = |id: u64| {
        json!({"id": id.to_string(), "channel_id": TEXT.to_string(),
            "guild_id": GUILD.to_string()})
        .to_string()
    };
    for (event, data) in [
        ("GUILD_CREATE", guild_create()),
        ("MESSAGE_CREATE", written(100, "secret", false)),
        ("MESSAGE_CREATE", written(101, "from a bot", true)),
        // Not reported: another server, a bot's message, and an update that
        // left the text as it was.
        ("GUILD_AUDIT_LOG_ENTRY_CREATE", entry(1)),
        ("MESSAGE_DELETE", gone(101)),
        ("MESSAGE_UPDATE", written(100, "secret", false)),
        ("MESSAGE_UPDATE", written(100, "changed", false)),
        ("MESSAGE_DELETE", gone(100)),
        ("GUILD_AUDIT_LOG_ENTRY_CREATE", entry(GUILD)),
    ] {
        running.connection.dispatch(event, &data).await.unwrap();
    }
    let mut reports: Vec<_> = sent(&running.discord, 3)
        .await
        .iter()
        .map(|message| {
            assert_eq!(message.channel_id, Some(board()));
            let embed = &message.embeds[0];
            let fields: Vec<_> = embed
                .fields
                .iter()
                .flatten()
                .map(|field| format!("{}={}", field.name, field.value))
                .collect();
            format!("{}: {}", embed.title.as_deref().unwrap(), fields.join(", "))
        })
        .collect();
    reports.sort();
    assert_eq!(
        reports,
        [
            "Member banned: Reason=\\*spam\\*",
            "Message deleted: Text=changed",
            "Message edited: Before=secret, After=changed",
        ]
    );
    running.stop_within(support::LIMIT).await;
}

#[tokio::test]
async fn new_members_are_greeted_and_get_their_role() {
    let role = RoleId::new(30).unwrap();
    let client = builder()
        .store(
            store_with(welcome::Settings {
                channel: Some(board()),
                message: Some("Hi {member} ({name}), this is {server}".to_owned()),
                goodbye: Some("Bye {name}".to_owned()),
                role: Some(role),
            })
            .await,
        )
        .plugin_fn(welcome::plugin)
        .build()
        .unwrap();
    let mut running = support::connected_with_flags(&client, APPROVED).await;
    let discord = running.discord.clone();
    accept_messages(&discord);
    const ROLE: &str = "/guilds/{guild_id}/members/{user_id}/roles/{role_id}";
    discord.respond_always(Method::Put, ROLE, MockResponse::no_content());
    let member = |guild: u64| {
        json!({"guild_id": guild.to_string(), "roles": [], "deaf": false, "mute": false,
            "flags": 0, "pending": false, "joined_at": "2026-01-01T00:00:00Z",
            "user": {"id": "7", "username": "@everyone", "discriminator": "0"}})
        .to_string()
    };
    for (event, data) in [
        ("GUILD_CREATE", guild_create()),
        ("GUILD_MEMBER_ADD", member(1)),
        ("GUILD_MEMBER_ADD", member(GUILD)),
    ] {
        running.connection.dispatch(event, &data).await.unwrap();
    }
    let added = calls(&discord, Method::Put, ROLE, 1).await;
    assert!(added[0].path_and_query.ends_with("/members/7/roles/30"));
    running
        .connection
        .dispatch("GUILD_MEMBER_REMOVE", &member(GUILD))
        .await
        .unwrap();
    let messages = sent(&discord, 2).await;
    let greeting = messages[0].content.as_deref().unwrap();
    assert!(greeting.starts_with("Hi <@7> ("), "{greeting}");
    assert!(greeting.ends_with("this is Discord Testers"), "{greeting}");
    assert!(!greeting.contains("@everyone"), "{greeting}");
    assert_eq!(messages[0].body["allowed_mentions"]["users"], json!(["7"]));
    assert_eq!(messages[0].body["allowed_mentions"]["parse"], json!([]));
    assert!(messages[1].content.as_deref().unwrap().starts_with("Bye "));
    running.stop_within(support::LIMIT).await;
}

#[tokio::test]
async fn a_member_gets_the_role_after_accepting_the_rules() {
    const ROLE: &str = "/guilds/{guild_id}/members/{user_id}/roles/{role_id}";
    let client = builder()
        .store(
            store_with(welcome::Settings {
                role: RoleId::new(30),
                ..welcome::Settings::default()
            })
            .await,
        )
        .plugin_fn(welcome::plugin)
        .build()
        .unwrap();
    let mut running = support::connected_with_flags(&client, APPROVED).await;
    let discord = running.discord.clone();
    discord.respond_always(Method::Put, ROLE, MockResponse::no_content());
    let member = |user: u64, pending: bool| {
        json!({"guild_id": GUILD.to_string(), "roles": [], "deaf": false, "mute": false,
            "flags": 0, "pending": pending, "joined_at": "2026-01-01T00:00:00Z",
            "avatar": null, "nick": null, "premium_since": null,
            "user": {"id": user.to_string(), "username": "sam", "discriminator": "0",
                "avatar": null, "global_name": null}})
        .to_string()
    };
    for (event, data) in [
        ("GUILD_MEMBER_ADD", member(7, true)),
        // Still pending, such as after a new nickname.
        ("GUILD_MEMBER_UPDATE", member(7, true)),
        // Who has been here for long: a moderator took the role away.
        ("GUILD_MEMBER_UPDATE", member(8, false)),
    ] {
        running.connection.dispatch(event, &data).await.unwrap();
    }
    RealClock::new().sleep(Duration::from_millis(300)).await;
    assert!(discord.calls_to(Method::Put, ROLE).is_empty());

    for _ in 0..2 {
        running
            .connection
            .dispatch("GUILD_MEMBER_UPDATE", &member(7, false))
            .await
            .unwrap();
    }
    let added = calls(&discord, Method::Put, ROLE, 1).await;
    assert!(added[0].path_and_query.ends_with("/members/7/roles/30"));
    running.stop_within(support::LIMIT).await;
    assert_eq!(discord.calls_to(Method::Put, ROLE).len(), 1);
}

#[tokio::test]
async fn a_member_can_only_choose_a_role_they_could_give_themselves() {
    const MANAGE_GUILD: u64 = 1 << 5;
    let client = builder()
        .store(Store::in_memory())
        .plugin_fn(welcome::plugin)
        .build()
        .unwrap();
    let mut running = support::connected_with_flags(&client, APPROVED).await;
    // 30 is below 40, whose members may give roles, and 40 below the bot's.
    running
        .connection
        .dispatch(
            "GUILD_CREATE",
            &guild_with_bot(&[(30, 0), (40, MANAGE_ROLES)]),
        )
        .await
        .unwrap();
    let command = |id: u64, own: u64, chosen: u64| {
        let data = json!({"id": "11", "name": "welcome", "type": 1,
            "options": [{"name": "role", "type": 8, "value": chosen.to_string()}],
            "resolved": {"roles": {chosen.to_string(): role(chosen, 1, 0)}}});
        let mut call: Value =
            serde_json::from_str(&interaction(id, 2, MANAGE_GUILD, &data, None)).unwrap();
        call["member"]["roles"] = json!([own.to_string()]);
        call.to_string()
    };
    for (id, (own, chosen, expected)) in (1..).zip([
        (30, 30, "You need the Manage Roles permission"),
        (40, 40, "not below your highest role"),
        (40, BOT_ROLE, "not below my highest role"),
        (40, 30, "They get <@&30>"),
    ]) {
        running.interaction(&command(id, own, chosen)).await;
        let count = usize::try_from(id).unwrap();
        let text = &running.callbacks(count).await[count - 1];
        assert!(text.contains(expected), "{text}");
    }
    running.stop_within(support::LIMIT).await;
}

#[tokio::test]
async fn new_members_get_their_role_when_the_greeting_cannot_be_sent() {
    let client = builder()
        .store(
            store_with(welcome::Settings {
                channel: Some(board()),
                role: RoleId::new(30),
                ..welcome::Settings::default()
            })
            .await,
        )
        .plugin_fn(welcome::plugin)
        .build()
        .unwrap();
    let mut running = support::connected_with_flags(&client, APPROVED).await;
    let discord = running.discord.clone();
    const ROLE: &str = "/guilds/{guild_id}/members/{user_id}/roles/{role_id}";
    discord.respond_always(Method::Put, ROLE, MockResponse::no_content());
    let gone = r#"{"code": 10003, "message": "Unknown Channel"}"#.to_owned();
    discord.respond_always(Method::Post, MESSAGES, MockResponse::json(404, gone));
    let member = json!({"guild_id": GUILD.to_string(), "roles": [], "deaf": false,
        "mute": false, "flags": 0, "pending": false, "joined_at": "2026-01-01T00:00:00Z",
        "user": {"id": "7", "username": "sam", "discriminator": "0"}});
    running
        .connection
        .dispatch("GUILD_MEMBER_ADD", &member.to_string())
        .await
        .unwrap();
    calls(&discord, Method::Put, ROLE, 1).await;
    calls(&discord, Method::Post, MESSAGES, 1).await;
    running.stop_within(support::LIMIT).await;
}

#[tokio::test]
async fn popular_messages_reach_the_starboard_once_and_hidden_ones_never() {
    let mut settings = starboard::Board::default();
    settings.channel = Some(board());
    settings.stars = Some(2);
    let client = builder()
        .store(store_with(settings).await)
        .plugin_fn(starboard::plugin)
        .build()
        .unwrap();
    let mut running = support::connected_with_flags(&client, APPROVED).await;
    let discord = running.discord.clone();
    accept_messages(&discord);
    let starred = |stars: u64| {
        let reactions = if stars == 0 {
            json!([])
        } else {
            json!([{"count": stars, "count_details": {"burst": 0, "normal": stars},
                "burst_colors": [], "me_burst": false, "me": false,
                "emoji": {"id": null, "name": "⭐"}}])
        };
        MockResponse::json(
            200,
            message(100, TEXT, "a joke", &json!({"reactions": reactions})).to_string(),
        )
    };
    let reaction = |channel: u64, emoji: &str| {
        json!({"user_id": "8", "channel_id": channel.to_string(), "message_id": "100",
            "guild_id": GUILD.to_string(), "emoji": {"id": null, "name": emoji},
            "burst": false, "type": 0})
        .to_string()
    };
    // A channel everyone but the members of a role is kept out of.
    let private = json!({"id": "20", "guild_id": GUILD.to_string(), "type": 0, "name": "staff",
        "position": 2, "flags": 0, "permission_overwrites":
        [{"id": GUILD.to_string(), "type": 0, "allow": "0", "deny": "1024"}]});
    // One for adults, while the board is for everyone.
    let adults = json!({"id": "21", "guild_id": GUILD.to_string(), "type": 0, "name": "adults",
        "position": 3, "flags": 0, "nsfw": true, "permission_overwrites": []});
    let add = "MESSAGE_REACTION_ADD";
    discord.respond_always(Method::Get, MESSAGE, starred(2));
    for (event, data) in [
        ("GUILD_CREATE", guild_with_board()),
        ("CHANNEL_CREATE", private.to_string()),
        ("CHANNEL_CREATE", adults.to_string()),
        (add, reaction(20, "⭐")),
        (add, reaction(21, "⭐")),
        (add, reaction(TEXT, "👍")),
    ] {
        running.connection.dispatch(event, &data).await.unwrap();
    }
    RealClock::new().sleep(Duration::from_millis(2500)).await;
    assert!(discord.calls_to(Method::Get, MESSAGE).is_empty());

    // Many reactions at once are one update.
    for _ in 0..5 {
        running
            .connection
            .dispatch(add, &reaction(TEXT, "⭐"))
            .await
            .unwrap();
    }
    let copies = sent(&discord, 1).await;
    assert_eq!(copies[0].channel_id, Some(board()));
    assert!(
        copies[0]
            .content
            .as_deref()
            .unwrap()
            .starts_with("⭐ **2** · https://")
    );
    assert_eq!(copies[0].embeds[0].description.as_deref(), Some("a joke"));
    assert_eq!(discord.calls_to(Method::Get, MESSAGE).len(), 1);

    discord.respond_always(Method::Get, MESSAGE, starred(3));
    running
        .connection
        .dispatch(add, &reaction(TEXT, "⭐"))
        .await
        .unwrap();
    let edits = calls(&discord, Method::Patch, MESSAGE, 1).await;
    assert!(
        edits[0]
            .path_and_query
            .contains("/600/messages/1400000000000000901")
    );
    assert!(edits[0].message().content.unwrap().starts_with("⭐ **3**"));
    // The embed stays, as the edit does not name it.
    assert!(edits[0].json().get("embeds").is_none());

    discord.respond_always(Method::Get, MESSAGE, starred(0));
    running
        .connection
        .dispatch("MESSAGE_REACTION_REMOVE", &reaction(TEXT, "⭐"))
        .await
        .unwrap();
    let deleted = calls(&discord, Method::Delete, MESSAGE, 1).await;
    assert!(
        deleted[0]
            .path_and_query
            .contains("/600/messages/1400000000000000901")
    );
    assert_eq!(discord.calls_to(Method::Post, MESSAGES).len(), 1);
    running.stop_within(support::LIMIT).await;
}

#[tokio::test]
async fn copies_leave_the_starboard_with_their_stars_or_message() {
    let mut settings = starboard::Board::default();
    settings.channel = Some(board());
    settings.stars = Some(1);
    let client = builder()
        .store(store_with(settings).await)
        .plugin_fn(starboard::plugin)
        .build()
        .unwrap();
    let mut running = support::connected_with_flags(&client, APPROVED).await;
    let discord = running.discord.clone();
    accept_messages(&discord);
    let starred = |reactions: Value| {
        let message = message(100, TEXT, "a joke", &json!({"reactions": reactions}));
        MockResponse::json(200, message.to_string())
    };
    let star = json!([{"count": 1, "count_details": {"burst": 0, "normal": 1},
        "burst_colors": [], "me_burst": false, "me": false,
        "emoji": {"id": null, "name": "⭐"}}]);
    let of_message = |extra: Value| {
        let mut data = json!({"channel_id": TEXT.to_string(), "guild_id": GUILD.to_string(),
            "message_id": "100", "emoji": {"id": null, "name": "⭐"}});
        for (key, value) in extra.as_object().unwrap() {
            data[key] = value.clone();
        }
        data.to_string()
    };
    let added = of_message(json!({"user_id": "8", "burst": false, "type": 0}));
    running
        .connection
        .dispatch("GUILD_CREATE", &guild_with_board())
        .await
        .unwrap();
    for (round, (event, data)) in (1..).zip([
        ("MESSAGE_REACTION_REMOVE_ALL", of_message(json!({}))),
        ("MESSAGE_REACTION_REMOVE_EMOJI", of_message(json!({}))),
        ("MESSAGE_DELETE", of_message(json!({"id": "100"}))),
        (
            "MESSAGE_DELETE_BULK",
            of_message(json!({"ids": ["99", "100"]})),
        ),
    ]) {
        discord.respond_always(Method::Get, MESSAGE, starred(star.clone()));
        running
            .connection
            .dispatch("MESSAGE_REACTION_ADD", &added)
            .await
            .unwrap();
        sent(&discord, round).await;
        // The copy is noted after it is sent.
        RealClock::new().sleep(Duration::from_millis(300)).await;
        discord.respond_always(Method::Get, MESSAGE, starred(json!([])));
        running.connection.dispatch(event, &data).await.unwrap();
        let deleted = calls(&discord, Method::Delete, MESSAGE, round).await;
        let path = &deleted[round - 1].path_and_query;
        assert!(
            path.contains("/600/messages/1400000000000000901"),
            "{event}: {path}"
        );
    }
    running.stop_within(support::LIMIT).await;
}

#[tokio::test]
async fn every_copy_of_a_deleted_message_is_deleted_though_one_fails() {
    let settings: starboard::Board = serde_json::from_value(json!({
        "channel": BOARD.to_string(), "copies": [
            {"message": "100", "copy": [BOARD.to_string(), "900"]},
            {"message": "101", "copy": [BOARD.to_string(), "901"]}]}))
    .unwrap();
    let client = builder()
        .store(store_with(settings).await)
        .plugin_fn(starboard::plugin)
        .build()
        .unwrap();
    let mut running = support::connected_with_flags(&client, APPROVED).await;
    let discord = running.discord.clone();
    let refused = r#"{"code": 50001, "message": "Missing Access"}"#.to_owned();
    discord.respond(Method::Delete, MESSAGE, MockResponse::json(403, refused));
    discord.respond_always(Method::Delete, MESSAGE, MockResponse::no_content());
    let purged = json!({"ids": ["100", "101"], "channel_id": TEXT.to_string(),
        "guild_id": GUILD.to_string()});
    running
        .connection
        .dispatch("MESSAGE_DELETE_BULK", &purged.to_string())
        .await
        .unwrap();
    let deleted = calls(&discord, Method::Delete, MESSAGE, 2).await;
    assert!(deleted[0].path_and_query.ends_with("/600/messages/900"));
    assert!(deleted[1].path_and_query.ends_with("/600/messages/901"));
    running.stop_within(support::LIMIT).await;
}

#[tokio::test]
async fn a_giveaway_is_started_entered_ended_and_drawn_again() {
    const FOLLOWUP: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";
    let client = builder()
        .store(Store::in_memory())
        .plugin_fn(giveaways::plugin)
        .build()
        .unwrap();
    let mut running = support::connected(&client).await;
    let discord = running.discord.clone();
    accept_messages(&discord);
    let answer = message(902, TEXT, "", &json!({})).to_string();
    discord.respond_always(Method::Patch, FOLLOWUP, MockResponse::json(200, answer));
    let command = |id: u64, name: &str, options: Value| {
        let data = json!({"id": "11", "name": "giveaway", "type": 1,
            "options": [{"name": name, "type": 1, "options": options}]});
        interaction(id, 2, 32, &data, None)
    };
    let link = format!("https://discord.com/channels/{GUILD}/{TEXT}/1400000000000000901");
    let named = json!([{"name": "giveaway", "type": 3, "value": link}]);
    let answers = async |count: usize| {
        let calls = calls(&discord, Method::Patch, FOLLOWUP, count).await;
        calls[count - 1].message().content.unwrap()
    };

    let options = json!([{"name": "prize", "type": 3, "value": "a book"},
        {"name": "duration", "type": 3, "value": "1h"}]);
    running.interaction(&command(1, "start", options)).await;
    assert_eq!(answers(1).await, "The giveaway has started.");
    let posted = &sent(&discord, 1).await[0];
    let button = posted.button("Enter").unwrap().custom_id.clone().unwrap();

    running
        .interaction(&command(2, "reroll", named.clone()))
        .await;
    let text = answers(2).await;
    assert!(text.contains("still runs"), "{text}");
    running
        .interaction(&click(3, 0, 1_400_000_000_000_000_901, &button))
        .await;
    let text = answers(3).await;
    assert!(text.starts_with("You are in"), "{text}");
    running
        .interaction(&click(4, 0, 1_400_000_000_000_000_901, &button))
        .await;
    assert_eq!(answers(4).await, "You have left the giveaway.");
    running
        .interaction(&click(5, 0, 1_400_000_000_000_000_901, &button))
        .await;
    let text = answers(5).await;
    assert!(text.starts_with("You are in"), "{text}");

    running.interaction(&command(6, "end", named.clone())).await;
    assert_eq!(answers(6).await, "The giveaway is over.");
    let winner = &sent(&discord, 2).await[1];
    assert!(
        winner
            .content
            .as_deref()
            .unwrap()
            .starts_with("Congratulations <@7>, you won **a book**!")
    );
    assert_eq!(winner.body["nonce"], "1400000000000000901-1");
    assert_eq!(winner.body["enforce_nonce"], true);
    assert_eq!(winner.body["allowed_mentions"]["users"], json!(["7"]));
    let closed = calls(&discord, Method::Patch, MESSAGE, 1).await[0].message();
    assert!(closed.components.is_empty() && closed.body["components"] == json!([]));

    // Ending it again names nobody twice, and the entry is closed.
    running.interaction(&command(7, "end", named.clone())).await;
    assert_eq!(answers(7).await, "The giveaway is over.");
    running
        .interaction(&click(8, 0, 1_400_000_000_000_000_901, &button))
        .await;
    assert_eq!(answers(8).await, "❌ This giveaway is over.");
    running.interaction(&command(9, "reroll", named)).await;
    let text = answers(9).await;
    assert!(text.contains("already won"), "{text}");
    assert_eq!(discord.calls_to(Method::Post, MESSAGES).len(), 2);
    // The first run had nothing to look for.
    assert!(discord.calls_to(Method::Get, MESSAGES).is_empty());
    running.stop_within(support::LIMIT).await;
}

/// Ends a giveaway whose bot stopped while it named the winners, with
/// `history` as the messages since then, and gives what was sent.
async fn end_after_a_stop(history: &Value) -> Vec<SentMessage> {
    // What the bot had saved: the winners are drawn, not yet named.
    let saved: giveaways::Giveaways = serde_json::from_value(json!({"list": [{
        "message": "1400000000000000901", "channel": TEXT.to_string(), "prize": "a book",
        "winners": 1, "ends": 1_754_000_000_000_i64, "entered": ["7", "8"], "ended": true,
        "naming": 1_754_000_000_000_i64, "announced": false, "drawn": ["8"]}]}))
    .unwrap();
    let client = builder()
        .store(store_with(saved).await)
        .plugin_fn(giveaways::plugin)
        .build()
        .unwrap();
    let mut running = support::connected(&client).await;
    let discord = running.discord.clone();
    accept_messages(&discord);
    discord.respond_always(
        Method::Get,
        MESSAGES,
        MockResponse::json(200, history.to_string()),
    );
    let followup = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";
    let answer = message(902, TEXT, "", &json!({})).to_string();
    discord.respond_always(Method::Patch, followup, MockResponse::json(200, answer));
    let link = format!("https://discord.com/channels/{GUILD}/{TEXT}/1400000000000000901");
    for id in 1..=2 {
        let data = json!({"id": "11", "name": "giveaway", "type": 1, "options": [
            {"name": "end", "type": 1, "options": [
                {"name": "giveaway", "type": 3, "value": link}]}]});
        running
            .interaction(&interaction(id, 2, 32, &data, None))
            .await;
        let count = usize::try_from(id).unwrap();
        let answers = calls(&discord, Method::Patch, followup, count).await;
        let text = answers[count - 1].message().content.unwrap();
        assert_eq!(text, "The giveaway is over.");
    }
    // Only the first of the two had to look, from shortly before the stop.
    let looked = discord.calls_to(Method::Get, MESSAGES);
    assert_eq!(looked.len(), 1);
    let start = MessageId::from_created_at(rda_base::time::Wall::from_unix_millis(
        1_754_000_000_000 - 60_000,
    ))
    .unwrap();
    assert!(
        looked[0].path_and_query.contains(&format!("after={start}")),
        "{}",
        looked[0].path_and_query
    );
    running.stop_within(support::LIMIT).await;
    let sent = discord.calls_to(Method::Post, MESSAGES);
    sent.iter().map(MockCall::message).collect()
}

#[tokio::test]
async fn a_giveaway_names_its_winners_once_when_the_bot_stops_in_between() {
    let link = format!("https://discord.com/channels/{GUILD}/{TEXT}/1400000000000000901");
    let bot = json!({"author": {"id": "3", "username": "bot", "discriminator": "0", "bot": true}});
    let text = format!("Congratulations <@8>, you won **a book**! {link}");

    // It stopped after it had sent the message.
    let named = json!([message(1_401_000_000_000_000_002, TEXT, &text, &bot)]);
    assert!(end_after_a_stop(&named).await.is_empty());

    // It stopped before that. A member who posts the link is not the bot.
    let member = message(1_401_000_000_000_000_002, TEXT, &link, &json!({}));
    let sent = end_after_a_stop(&json!([member])).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].content.as_deref(), Some(text.as_str()));
    assert_eq!(sent[0].body["nonce"], "1400000000000000901-1");
}

#[tokio::test]
async fn a_ticket_is_opened_once_and_closed_with_its_transcript() {
    const FOLLOWUP: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";
    const THREADS: &str = "/channels/{channel_id}/threads";
    const ACTIVE: &str = "/guilds/{guild_id}/threads/active";
    const MEMBER: &str = "/channels/{channel_id}/thread-members/{user_id}";
    const CHANNEL: &str = "/channels/{channel_id}";
    let client = builder().plugin_fn(tickets::plugin).build().unwrap();
    let mut running = support::connected_with_flags(&client, APPROVED).await;
    let discord = running.discord.clone();
    accept_messages(&discord);
    let answer = message(902, TEXT, "", &json!({})).to_string();
    discord.respond_always(Method::Patch, FOLLOWUP, MockResponse::json(200, answer));
    let thread = json!({"id": "700", "guild_id": GUILD.to_string(), "parent_id": TEXT.to_string(),
        "owner_id": "3", "type": 12, "name": "ticket-sam", "message_count": 0, "member_count": 1,
        "rate_limit_per_user": 0, "flags": 0, "last_message_id": null, "total_message_sent": 0,
        "thread_metadata": {"archived": false, "auto_archive_duration": 1440,
            "archive_timestamp": "2026-01-01T00:00:00Z", "locked": false, "invitable": false}});
    let threads = |threads: Value| {
        let list = json!({"threads": threads, "members": [], "has_more": false});
        MockResponse::json(200, list.to_string())
    };
    discord.respond_always(Method::Get, ACTIVE, threads(json!([])));
    discord.respond_always(
        Method::Post,
        THREADS,
        MockResponse::json(201, thread.to_string()),
    );
    discord.respond_always(
        Method::Patch,
        CHANNEL,
        MockResponse::json(200, thread.to_string()),
    );
    discord.respond_always(Method::Put, MEMBER, MockResponse::no_content());
    let history = json!([
        message(12, 700, "bye", &json!({})),
        message(11, 700, "hello", &json!({}))
    ]);
    discord.respond_always(
        Method::Get,
        MESSAGES,
        MockResponse::json(200, history.to_string()),
    );

    running
        .connection
        .dispatch("GUILD_CREATE", &guild_with_bot(&[(30, 0)]))
        .await
        .unwrap();
    let data = json!({"id": "11", "name": "ticket-panel", "type": 1, "options": [
        {"name": "staff", "type": 8, "value": "30"},
        {"name": "log", "type": 7, "value": BOARD.to_string()}],
        "resolved": {"channels": {BOARD.to_string(): {"id": BOARD.to_string(), "type": 0,
            "name": "log", "permissions": "0", "position": 1, "guild_id": GUILD.to_string(),
            "flags": 0, "parent_id": null}},
            "roles": {"30": role(30, 1, 0)}}});
    running
        .interaction(&interaction(1, 2, 32, &data, None))
        .await;
    let panel = &sent(&discord, 1).await[0];
    let open = panel
        .button("Open a ticket")
        .unwrap()
        .custom_id
        .clone()
        .unwrap();
    assert_eq!(open, "ticket-open:30:600");

    // A double click opens one ticket.
    for id in [2, 20] {
        let click = click(id, 0, 1_400_000_000_000_000_901, &open);
        running
            .connection
            .dispatch("INTERACTION_CREATE", &click)
            .await
            .unwrap();
    }
    running.callbacks(3).await;
    let greeting = &sent(&discord, 2).await[1];
    assert_eq!(greeting.channel_id, ChannelId::new(700));
    assert!(
        greeting
            .content
            .as_deref()
            .unwrap()
            .starts_with("<@&30> <@7> ")
    );
    assert_eq!(greeting.body["allowed_mentions"]["roles"], json!(["30"]));
    let opened = calls(&discord, Method::Patch, FOLLOWUP, 1).await[0].message();
    assert_eq!(
        opened.content.as_deref(),
        Some("Your ticket is open: <#700>")
    );
    let made = discord.calls_to(Method::Post, THREADS);
    assert_eq!(made.len(), 1);
    assert_eq!(made[0].json()["type"], 12);
    let close = greeting.button("Close").unwrap().custom_id.clone().unwrap();

    discord.respond_always(Method::Get, ACTIVE, threads(json!([thread])));
    running
        .interaction(&click(3, 0, 1_400_000_000_000_000_901, &open))
        .await;
    let answers = calls(&discord, Method::Patch, FOLLOWUP, 2).await;
    let refused = answers[1].message().content.unwrap();
    assert!(
        refused.contains("already have an open ticket: <#700>"),
        "{refused}"
    );

    // Someone else without the permission to manage threads.
    let other = click(4, 0, 903, &close).replace(r#""id":"7""#, r#""id":"8""#);
    running.interaction(&other).await;
    running.callbacks(5).await;
    assert!(discord.calls_to(Method::Patch, CHANNEL).is_empty());
    // The staff's role is enough. A double click closes the ticket once.
    for id in [5, 50] {
        let staff = click(id, 0, 903, &close)
            .replace(r#""id":"7""#, r#""id":"8""#)
            .replace(r#""roles":[]"#, r#""roles":["30"]"#);
        running.interaction(&staff).await;
    }
    let answers = running.callbacks(7).await;
    assert!(
        answers.iter().any(|text| text.contains("already running")),
        "{answers:?}"
    );
    let locked = calls(&discord, Method::Patch, CHANNEL, 1).await[0].json();
    assert_eq!(
        (&locked["archived"], &locked["locked"]),
        (&json!(true), &json!(true))
    );
    let log = &sent(&discord, 3).await[2];
    assert_eq!(log.channel_id, Some(board()));
    let page = String::from_utf8(log.files[0].1.to_vec()).unwrap();
    assert!(
        page.find("hello").unwrap() < page.find("bye").unwrap(),
        "{page}"
    );

    // Somebody else's thread of the same name is no ticket.
    let mut decoy = thread.clone();
    decoy["owner_id"] = json!("8");
    let on_panel = |id: u64| {
        let bot = json!({"author": {"id": "3", "username": "bot", "discriminator": "0"}});
        let mut call: Value =
            serde_json::from_str(&click(id, 0, 1_400_000_000_000_000_901, &open)).unwrap();
        call["message"] = message(1_400_000_000_000_000_901, TEXT, "", &bot);
        call.to_string()
    };
    discord.respond_always(Method::Get, ACTIVE, threads(json!([thread])));
    running.interaction(&on_panel(6)).await;
    calls(&discord, Method::Patch, FOLLOWUP, 3).await;
    assert_eq!(discord.calls_to(Method::Post, THREADS).len(), 1);
    discord.respond_always(Method::Get, ACTIVE, threads(json!([decoy])));
    running.interaction(&on_panel(7)).await;
    calls(&discord, Method::Post, THREADS, 2).await;
    running.stop_within(support::LIMIT).await;
}

#[tokio::test]
async fn a_ticket_panel_that_could_not_work_is_refused() {
    /// The voice channel of the fixture guild.
    const VOICE: u64 = 41_771_983_423_143_938;
    let client = builder().plugin_fn(tickets::plugin).build().unwrap();
    let mut running = support::connected_with_flags(&client, APPROVED).await;
    accept_messages(&running.discord);
    running
        .connection
        .dispatch("GUILD_CREATE", &guild_with_bot(&[(30, 0)]))
        .await
        .unwrap();
    let mut staff = role(30, 1, 0);
    staff["mentionable"] = json!(false);
    let data = json!({"id": "11", "name": "ticket-panel", "type": 1,
        "options": [{"name": "staff", "type": 8, "value": "30"}],
        "resolved": {"roles": {"30": staff}}});
    let command = |id: u64, channel: u64, kind: u8, permissions: u64| {
        let mut call: Value = serde_json::from_str(&interaction(id, 2, 32, &data, None)).unwrap();
        call["channel_id"] = json!(channel.to_string());
        call["channel"] = json!({"id": channel.to_string(), "type": kind});
        call["app_permissions"] = json!(permissions.to_string());
        call.to_string()
    };
    let calls_nobody = APP_PERMISSIONS & !(ADMINISTRATOR | MENTION_EVERYONE);
    for (id, (channel, kind, permissions, expected)) in (1..).zip([
        (VOICE, 2, APP_PERMISSIONS, "only a text channel can have"),
        (
            TEXT,
            0,
            calls_nobody,
            "I cannot call <@&30> into the tickets",
        ),
        // Enough for a role that not everyone may mention.
        (
            TEXT,
            0,
            calls_nobody | MENTION_EVERYONE,
            "The panel is posted.",
        ),
    ]) {
        let call = command(id, channel, kind, permissions);
        running.interaction(&call).await;
        let count = usize::try_from(id).unwrap();
        let text = &running.callbacks(count).await[count - 1];
        assert!(text.contains(expected), "{text}");
    }
    assert_eq!(running.discord.calls_to(Method::Post, MESSAGES).len(), 1);
    running.stop_within(support::LIMIT).await;
}

#[test]
fn a_missing_store_is_a_build_error() {
    let bot = Client::builder(Token::new("test.token").unwrap());
    let error = bot.plugin_fn(welcome::plugin).build().unwrap_err();
    assert!(error.problems().join("\n").contains("needs a store"));
}

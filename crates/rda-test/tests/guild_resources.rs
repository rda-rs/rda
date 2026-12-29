//! Guild and application resource helpers of `rda::ext` and
//! `rda::monetization` (roles, emojis, bans, invites and webhooks)
//! against a mock Discord.

use std::sync::Arc;
use std::time::Duration;

use rda::ext::{ChannelIdExt as _, GuildIdExt as _, WebhookIdExt as _};
use rda::model::permissions::Permissions;
use rda::monetization::ApplicationIdExt as _;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::color::Color;
use rda_model::id::{ApplicationId, ChannelId, EmojiId, GuildId, RoleId, UserId, WebhookId};
use rda_model::secret::Token;
use rda_model::webhook::Webhook;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockCall, MockDiscord, MockResponse};
use serde_json::json;

const ROLES: &str = "/guilds/{guild_id}/roles";
const ROLE: &str = "/guilds/{guild_id}/roles/{role_id}";
const EMOJIS: &str = "/guilds/{guild_id}/emojis";
const EMOJI: &str = "/guilds/{guild_id}/emojis/{emoji_id}";
const STICKERS: &str = "/guilds/{guild_id}/stickers";
const APP_EMOJIS: &str = "/applications/{application_id}/emojis";
const APP_EMOJI: &str = "/applications/{application_id}/emojis/{emoji_id}";
/// The first bytes of a PNG file, enough for its type to be recognized.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nab";
const BANS: &str = "/guilds/{guild_id}/bans";
const CHANNEL_INVITES: &str = "/channels/{channel_id}/invites";
const GUILD_INVITES: &str = "/guilds/{guild_id}/invites";
const INVITE: &str = "/invites/{code}";
const CHANNEL_WEBHOOKS: &str = "/channels/{channel_id}/webhooks";
const GUILD_WEBHOOKS: &str = "/guilds/{guild_id}/webhooks";
const INVITE_JSON: &str = r#"{"type": 0, "code": "abc", "expires_at": null, "guild_id": "9",
    "guild": {"id": "9", "name": "Lounge", "splash": null, "banner": null, "description": null,
        "icon": null, "features": []},
    "channel": null}"#;
const WEBHOOK_JSON: &str = r#"{"application_id": null, "avatar": null, "channel_id": "10",
    "guild_id": "9", "id": "11", "name": "Alerts", "type": 1, "token": "secret"}"#;
const EMOJI_JSON: &str = r#"{"id": "7", "name": "party", "roles": [], "require_colons": true,
    "managed": false, "animated": false, "available": true}"#;

fn client(discord: &MockDiscord) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    http
}

fn body(call: &MockCall) -> serde_json::Value {
    serde_json::from_slice(&call.body).unwrap()
}

fn role_json(name: &str) -> String {
    json!({
        "id": "5", "name": name, "color": 0,
        "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null},
        "hoist": false, "position": 1, "permissions": "0", "managed": false,
        "mentionable": false, "flags": 0
    })
    .to_string()
}

#[tokio::test(start_paused = true)]
async fn a_role_is_created_with_its_settings_and_reason() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        ROLES,
        MockResponse::json(200, role_json("Helper")),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();

    let role = guild
        .create_role(&http, "Helper")
        .permissions(Permissions::MANAGE_MESSAGES)
        .color(Color::GREEN)
        .hoist(true)
        .mentionable(false)
        .unicode_emoji("⭐")
        .reason("New team")
        .await
        .unwrap();
    guild.create_role(&http, "Plain").await.unwrap();

    assert_eq!(role.id, RoleId::new(5).unwrap());
    let calls = discord.calls_to(Method::Post, ROLES);
    assert_eq!(
        body(&calls[0]),
        json!({
            "name": "Helper", "permissions": "8192",
            "colors": {"primary_color": 0x57_F287}, "hoist": true,
            "mentionable": false, "unicode_emoji": "⭐"
        })
    );
    assert_eq!(calls[0].headers["x-audit-log-reason"], "New%20team");
    assert_eq!(body(&calls[1]), json!({"name": "Plain"}));
    assert!(calls[1].headers.get("x-audit-log-reason").is_none());
}

#[tokio::test(start_paused = true)]
async fn roles_take_gradients_and_icons() {
    let discord = MockDiscord::new();
    let answer = MockResponse::json(200, role_json("Boosters"));
    discord.respond_always(Method::Patch, ROLE, answer);
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let role = RoleId::new(5).unwrap();

    let edit = || guild.edit_role(&http, role);
    edit().gradient(1, 2).await.unwrap();
    edit().holographic().await.unwrap();
    edit().icon(*b"\x89PNG\r\n\x1a\n").await.unwrap();
    edit().clear_icon().await.unwrap();
    assert!(edit().icon(*b"text").await.unwrap_err().is_user());

    let edits = discord.calls_to(Method::Patch, ROLE);
    assert_eq!(
        body(&edits[0])["colors"],
        json!({"primary_color": 1, "secondary_color": 2, "tertiary_color": null})
    );
    assert_eq!(body(&edits[1])["colors"]["tertiary_color"], 16_761_760);
    let icon = body(&edits[2])["icon"].as_str().unwrap().to_owned();
    assert!(icon.starts_with("data:image/png;base64,"), "{icon}");
    assert_eq!(body(&edits[3]), json!({"icon": null}));
    assert_eq!(edits.len(), 4);
}

#[tokio::test(start_paused = true)]
async fn roles_are_removed_and_channel_settings_changed() {
    const MEMBER_ROLE: &str = "/guilds/{guild_id}/members/{user_id}/roles/{role_id}";
    const CHANNEL: &str = "/channels/{channel_id}";
    const REACTION: &str =
        "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}/{user_id}";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Delete, MEMBER_ROLE, MockResponse::no_content());
    discord.respond_always(Method::Delete, REACTION, MockResponse::no_content());
    discord.respond_always(Method::Patch, CHANNEL, MockResponse::json(403, "{}"));
    let http = client(&discord);
    let user = rda_model::id::UserId::new(7).unwrap();
    let roles = [5, 6, 5].map(|id| RoleId::new(id).unwrap());

    GuildId::new(9)
        .unwrap()
        .remove_roles(&http, user, roles)
        .await
        .unwrap();
    assert_eq!(discord.calls_to(Method::Delete, MEMBER_ROLE).len(), 2);

    let channel = rda_model::id::ChannelId::new(3).unwrap();
    // Only the requests matter here.
    let half = std::time::Duration::from_millis(500);
    let _ = channel
        .edit(&http)
        .bitrate(96_000)
        .user_limit(5)
        .slowmode(half)
        .thread_slowmode(half)
        .await;
    let _ = channel.unlock(&http).await;
    let edits = discord.calls_to(Method::Patch, CHANNEL);
    assert_eq!(
        body(&edits[0]),
        json!({"bitrate": 96_000, "user_limit": 5, "rate_limit_per_user": 1,
            "default_thread_rate_limit_per_user": 1})
    );
    assert_eq!(body(&edits[1]), json!({"locked": false}));

    let message = rda::ext::MessageRef::new(channel, rda_model::id::MessageId::new(4).unwrap());
    rda::ext::MessageExt::remove_reaction(&message, &http, "⭐", user)
        .await
        .unwrap();
    let removed = &discord.calls_to(Method::Delete, REACTION)[0];
    assert!(removed.path_and_query.ends_with("/7"), "{removed:?}");
}

#[tokio::test(start_paused = true)]
async fn a_role_is_edited_and_deleted_with_a_reason() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Patch,
        ROLE,
        MockResponse::json(200, role_json("Moderator")),
    );
    discord.respond(Method::Delete, ROLE, MockResponse::no_content());
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let role = RoleId::new(5).unwrap();

    let edited = guild
        .edit_role(&http, role)
        .name("Moderator")
        .color(0x12_3456)
        .unicode_emoji("⭐")
        .clear_unicode_emoji()
        .reason("Promotion")
        .await
        .unwrap();
    guild
        .delete_role(&http, role)
        .reason("Unused")
        .await
        .unwrap();

    assert_eq!(&*edited.name, "Moderator");
    let edits = discord.calls_to(Method::Patch, ROLE);
    assert_eq!(edits[0].path_and_query, "/api/v10/guilds/9/roles/5");
    assert_eq!(
        body(&edits[0]),
        json!({"name": "Moderator", "colors": {"primary_color": 0x12_3456, "secondary_color": null, "tertiary_color": null}, "unicode_emoji": null})
    );
    assert_eq!(edits[0].headers["x-audit-log-reason"], "Promotion");
    let deletes = discord.calls_to(Method::Delete, ROLE);
    assert_eq!(deletes[0].path_and_query, "/api/v10/guilds/9/roles/5");
    assert_eq!(deletes[0].headers["x-audit-log-reason"], "Unused");
}

#[tokio::test(start_paused = true)]
async fn bad_role_names_and_everyone_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();

    let empty = guild.create_role(&http, "").await.unwrap_err();
    assert!(empty.is_user(), "{empty}");
    let long = guild
        .edit_role(&http, RoleId::new(5).unwrap())
        .name("x".repeat(101))
        .await
        .unwrap_err();
    assert!(long.is_user(), "{long}");
    let everyone = guild
        .delete_role(&http, guild.everyone_role())
        .await
        .unwrap_err();
    assert!(everyone.is_user(), "{everyone}");
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn guild_emojis_are_listed_created_edited_and_deleted() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        EMOJIS,
        MockResponse::json(200, format!("[{EMOJI_JSON}]")),
    );
    discord.respond(Method::Post, EMOJIS, MockResponse::json(201, EMOJI_JSON));
    discord.respond_always(Method::Patch, EMOJI, MockResponse::json(200, EMOJI_JSON));
    discord.respond(Method::Delete, EMOJI, MockResponse::no_content());
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let emoji = EmojiId::new(7).unwrap();
    let (vip, staff) = (RoleId::new(5).unwrap(), RoleId::new(6).unwrap());

    let listed = guild.fetch_emojis(&http).await.unwrap();
    let created = guild
        .create_emoji(&http, "party", PNG)
        .roles([vip, staff, vip])
        .reason("Event")
        .await
        .unwrap();
    guild
        .edit_emoji(&http, emoji)
        .name("celebrate")
        .roles([vip])
        .clear_roles()
        .reason("Open to all")
        .await
        .unwrap();
    guild.edit_emoji(&http, emoji).roles([staff]).await.unwrap();
    guild
        .delete_emoji(&http, emoji)
        .reason("Event over")
        .await
        .unwrap();

    assert_eq!(listed.len(), 1);
    assert_eq!(created.id, emoji);
    let posts = discord.calls_to(Method::Post, EMOJIS);
    assert_eq!(
        body(&posts[0]),
        json!({
            "name": "party", "image": "data:image/png;base64,iVBORw0KGgphYg==",
            "roles": ["5", "6"]
        })
    );
    assert_eq!(posts[0].headers["x-audit-log-reason"], "Event");
    let edits = discord.calls_to(Method::Patch, EMOJI);
    assert_eq!(edits[0].path_and_query, "/api/v10/guilds/9/emojis/7");
    assert_eq!(body(&edits[0]), json!({"name": "celebrate", "roles": []}));
    assert_eq!(edits[0].headers["x-audit-log-reason"], "Open%20to%20all");
    assert_eq!(body(&edits[1]), json!({"roles": ["6"]}));
    let deletes = discord.calls_to(Method::Delete, EMOJI);
    assert_eq!(deletes[0].headers["x-audit-log-reason"], "Event%20over");
}

#[tokio::test(start_paused = true)]
async fn application_emojis_are_listed_created_renamed_and_deleted() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        APP_EMOJIS,
        MockResponse::json(200, format!(r#"{{"items": [{EMOJI_JSON}]}}"#)),
    );
    discord.respond(
        Method::Post,
        APP_EMOJIS,
        MockResponse::json(201, EMOJI_JSON),
    );
    discord.respond(
        Method::Patch,
        APP_EMOJI,
        MockResponse::json(200, EMOJI_JSON),
    );
    discord.respond(Method::Get, APP_EMOJI, MockResponse::json(200, EMOJI_JSON));
    discord.respond(Method::Delete, APP_EMOJI, MockResponse::no_content());
    let http = client(&discord);
    let app = ApplicationId::new(3).unwrap();
    let emoji = EmojiId::new(7).unwrap();

    let listed = app.fetch_emojis(&http).await.unwrap();
    assert_eq!(app.fetch_emoji(&http, emoji).await.unwrap(), listed[0]);
    app.create_emoji(&http, "check", PNG.to_vec())
        .await
        .unwrap();
    app.rename_emoji(&http, emoji, "tick").await.unwrap();
    app.delete_emoji(&http, emoji).await.unwrap();

    assert_eq!(listed[0].id, emoji);
    let posts = discord.calls_to(Method::Post, APP_EMOJIS);
    assert_eq!(posts[0].path_and_query, "/api/v10/applications/3/emojis");
    assert_eq!(
        body(&posts[0]),
        json!({"name": "check", "image": "data:image/png;base64,iVBORw0KGgphYg=="})
    );
    let renames = discord.calls_to(Method::Patch, APP_EMOJI);
    assert_eq!(body(&renames[0]), json!({"name": "tick"}));
    assert_eq!(
        discord.calls_to(Method::Delete, APP_EMOJI)[0].path_and_query,
        "/api/v10/applications/3/emojis/7"
    );
}

#[tokio::test(start_paused = true)]
async fn bad_emoji_names_and_images_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let app = ApplicationId::new(3).unwrap();

    let short = guild.create_emoji(&http, "x", PNG).await.unwrap_err();
    assert!(short.is_user(), "{short}");
    let text = guild
        .create_emoji(&http, "party", b"not an image".as_slice())
        .await
        .unwrap_err();
    assert!(text.is_user(), "{text}");
    let mut large = PNG.to_vec();
    large.resize(256 * 1024 + 1, 0);
    let large = app.create_emoji(&http, "party", large).await.unwrap_err();
    assert!(large.user_message().unwrap().contains("256 KiB"), "{large}");
    let long = app
        .rename_emoji(&http, EmojiId::new(7).unwrap(), "x".repeat(33))
        .await
        .unwrap_err();
    assert!(long.is_user(), "{long}");
    assert!(discord.calls().is_empty());
}

fn ban_json(user: u64) -> String {
    format!(
        r#"{{"reason": null, "user": {{"id": "{user}", "username": "u{user}", "discriminator": "0"}}}}"#
    )
}

#[tokio::test(start_paused = true)]
async fn bans_are_read_a_page_at_a_time() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        BANS,
        MockResponse::json(200, format!("[{}, {}]", ban_json(2), ban_json(3))),
    );
    discord.respond(Method::Get, BANS, MockResponse::json(200, "[]"));
    let http = client(&discord);

    let bans = GuildId::new(9)
        .unwrap()
        .bans(&http)
        .after(UserId::new(1).unwrap())
        .collect()
        .await
        .unwrap();

    assert_eq!(bans.len(), 2);
    let calls = discord.calls_to(Method::Get, BANS);
    assert!(
        calls[0].path_and_query.contains("after=1"),
        "{}",
        calls[0].path_and_query
    );
}

#[tokio::test(start_paused = true)]
async fn invites_are_created_listed_and_deleted() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        CHANNEL_INVITES,
        MockResponse::json(200, INVITE_JSON),
    );
    discord.respond(
        Method::Get,
        GUILD_INVITES,
        MockResponse::json(200, format!("[{INVITE_JSON}]")),
    );
    discord.respond(Method::Delete, INVITE, MockResponse::json(200, INVITE_JSON));
    let http = client(&discord);
    let channel = ChannelId::new(10).unwrap();
    let guild = GuildId::new(9).unwrap();

    let invite = channel
        .create_invite(&http)
        .max_age(Duration::from_secs(3600))
        .max_uses(1)
        .temporary_if(false)
        .unique()
        .reason("New member")
        .await
        .unwrap();
    channel.create_invite(&http).await.unwrap();
    let listed = guild.fetch_invites(&http).await.unwrap();
    guild
        .delete_invite(&http, "https://discord.gg/abc")
        .reason("Leaked")
        .await
        .unwrap();

    assert_eq!(&*invite.code, "abc");
    assert_eq!(listed.len(), 1);
    let posts = discord.calls_to(Method::Post, CHANNEL_INVITES);
    assert_eq!(
        body(&posts[0]),
        json!({"max_age": 3600, "max_uses": 1, "temporary": false, "unique": true})
    );
    assert_eq!(posts[0].headers["x-audit-log-reason"], "New%20member");
    assert_eq!(body(&posts[1]), json!({}), "an empty body is still sent");
    let deletes = discord.calls_to(Method::Delete, INVITE);
    assert_eq!(deletes[0].path_and_query, "/api/v10/invites/abc");
    assert_eq!(deletes[0].headers["x-audit-log-reason"], "Leaked");
}

#[tokio::test(start_paused = true)]
async fn webhooks_are_fetched_edited_and_deleted() {
    const WEBHOOK: &str = "/webhooks/{webhook_id}";
    let discord = MockDiscord::new();
    discord.respond(
        Method::Patch,
        WEBHOOK,
        MockResponse::json(200, WEBHOOK_JSON),
    );
    discord.respond(Method::Delete, WEBHOOK, MockResponse::json(204, ""));
    discord.respond(Method::Get, WEBHOOK, MockResponse::json(200, WEBHOOK_JSON));
    let http = client(&discord);
    let webhook = WebhookId::new(7).unwrap();

    let edited = webhook
        .edit(&http)
        .name("Alerts")
        .channel(ChannelId::new(10).unwrap())
        .clear_avatar()
        .reason("Moved")
        .await
        .unwrap();
    assert!(
        matches!(edited, Webhook::GuildIncoming(edited) if edited.name.as_deref() == Some("Alerts"))
    );
    webhook.delete(&http).reason("Leaked").await.unwrap();
    let fetched = webhook.fetch(&http).await.unwrap();
    assert!(matches!(fetched, Webhook::GuildIncoming(_)));
    let refused = webhook.edit(&http).name("discord").await.unwrap_err();
    assert!(refused.is_user(), "{refused}");

    let calls = discord.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[0].path_and_query, "/api/v10/webhooks/7");
    assert_eq!(
        body(&calls[0]),
        json!({"name": "Alerts", "channel_id": "10", "avatar": null})
    );
    assert_eq!(calls[0].headers["x-audit-log-reason"], "Moved");
    assert_eq!(calls[1].headers["x-audit-log-reason"], "Leaked");
}

#[tokio::test(start_paused = true)]
async fn the_application_is_edited_with_valid_tags_only() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let edit = || rda::ext::edit_application(&http);
    // The mock has no answer: only the request matters here.
    let _ = edit()
        .description("Keeps order")
        .tags(["moderation", "logs"])
        .clear_icon()
        .await;
    for refused in [
        edit().tags(["a", "b", "c", "d", "e", "f"]),
        edit().tags(["a tag that is too long for it"]),
        edit().tags([""]),
        edit().icon(b"text".to_vec()),
    ] {
        let error = refused.await.unwrap_err();
        assert!(error.is_user(), "{error}");
    }
    let calls = discord.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].template, Some("/applications/@me"));
    assert_eq!(
        body(&calls[0]),
        json!({"description": "Keeps order", "tags": ["moderation", "logs"], "icon": null})
    );
}

#[tokio::test(start_paused = true)]
async fn webhooks_are_created_and_listed() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        CHANNEL_WEBHOOKS,
        MockResponse::json(200, WEBHOOK_JSON),
    );
    discord.respond(
        Method::Get,
        CHANNEL_WEBHOOKS,
        MockResponse::json(200, format!("[{WEBHOOK_JSON}]")),
    );
    discord.respond(
        Method::Get,
        GUILD_WEBHOOKS,
        MockResponse::json(200, format!("[{WEBHOOK_JSON}]")),
    );
    let http = client(&discord);
    let channel = ChannelId::new(10).unwrap();

    let webhook = channel
        .create_webhook(&http, "Alerts")
        .avatar(PNG)
        .reason("Monitoring")
        .await
        .unwrap();
    let in_channel = channel.fetch_webhooks(&http).await.unwrap();
    let in_guild = GuildId::new(9)
        .unwrap()
        .fetch_webhooks(&http)
        .await
        .unwrap();

    assert_eq!(webhook.name.as_deref(), Some("Alerts"));
    assert_eq!((in_channel.len(), in_guild.len()), (1, 1));
    let posts = discord.calls_to(Method::Post, CHANNEL_WEBHOOKS);
    assert_eq!(
        body(&posts[0]),
        json!({"name": "Alerts", "avatar": "data:image/png;base64,iVBORw0KGgphYg=="})
    );
    assert_eq!(posts[0].headers["x-audit-log-reason"], "Monitoring");
}

#[tokio::test(start_paused = true)]
async fn bad_invites_and_webhook_names_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let channel = ChannelId::new(10).unwrap();

    let uses = channel
        .create_invite(&http)
        .max_uses(101)
        .await
        .unwrap_err();
    assert!(uses.is_user(), "{uses}");
    let code = GuildId::new(9)
        .unwrap()
        .delete_invite(&http, "https://discord.gg/")
        .await
        .unwrap_err();
    assert!(code.is_user(), "{code}");
    for name in ["", "My Discord Bridge", "CLYDE", &"x".repeat(81)] {
        let error = channel.create_webhook(&http, name).await.unwrap_err();
        assert!(error.is_user(), "{name}: {error}");
    }
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_sticker_is_uploaded_as_a_form() {
    let discord = MockDiscord::new();
    let json = r#"{"id": "8", "name": "hello", "description": "A crab", "tags": "wave",
        "type": 2, "format_type": 1, "available": true, "guild_id": "9"}"#;
    discord.respond(Method::Post, STICKERS, MockResponse::json(201, json));
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();

    let sticker = guild
        .create_sticker(&http, "hello", "wave", PNG)
        .description("A crab")
        .reason("Event")
        .await
        .unwrap();
    assert_eq!(sticker.id.get(), 8);
    let calls = discord.calls_to(Method::Post, STICKERS);
    let sent = String::from_utf8_lossy(&calls[0].body);
    for part in [
        "name=\"name\"\r\n\r\nhello\r\n",
        "name=\"tags\"\r\n\r\nwave\r\n",
        "name=\"description\"\r\n\r\nA crab\r\n",
        "name=\"file\"; filename=\"sticker.png\"\r\nContent-Type: image/png\r\n\r\n",
    ] {
        assert!(sent.contains(part), "{part:?} is missing in {sent}");
    }
}

#[tokio::test(start_paused = true)]
async fn stickers_discord_would_reject_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let mut large = PNG.to_vec();
    large.resize(512 * 1024 + 1, 0);
    for request in [
        guild.create_sticker(&http, "x", "wave", PNG),
        guild.create_sticker(&http, "hello", "", PNG),
        guild
            .create_sticker(&http, "hello", "wave", PNG)
            .description("x"),
        guild.create_sticker(&http, "hello", "wave", large),
        guild.create_sticker(&http, "hello", "wave", b"plain text".as_slice()),
    ] {
        let error = request.await.unwrap_err();
        assert!(error.is_user(), "{error}");
    }
    assert!(discord.calls().is_empty());
}

#[tokio::test]
async fn guild_settings_and_the_bots_profile_send_only_what_was_set() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let channel = ChannelId::new(10).unwrap();
    let picture = "data:image/png;base64,iVBORw0KGgphYg==";

    // The mock has no answers: only the requests matter here.
    let _ = guild
        .edit(&http)
        .name("Crab Club")
        .icon(PNG)
        .clear_banner()
        .system_channel(channel)
        .clear_afk_channel()
        .afk_timeout(rda::model::guild::AfkTimeout::FiveMinutes)
        .discovery_splash(PNG)
        .features([rda::model::guild::GuildFeature::InvitesDisabled])
        .system_channel_flags(
            rda::model::flags::SystemChannelFlags::SUPPRESS_GUILD_REMINDER_NOTIFICATIONS,
        )
        .reason("New season")
        .await;
    let _ = rda::ext::edit_profile(&http)
        .avatar(PNG)
        .clear_banner()
        .await;
    let _ = rda::ext::edit_profile(&http).username("Crab").await;
    let _ = guild
        .edit_my_profile(&http)
        .nickname("Helper")
        .clear_bio()
        .avatar(PNG)
        .reason("Rebrand")
        .await;

    let calls = discord.calls();
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[0].template, Some("/guilds/{guild_id}"));
    assert_eq!(
        body(&calls[0]),
        json!({
            "name": "Crab Club", "icon": picture, "banner": null,
            "system_channel_id": "10", "afk_channel_id": null, "afk_timeout": 300,
            "discovery_splash": picture, "features": ["INVITES_DISABLED"],
            "system_channel_flags": 4
        })
    );
    assert!(calls[0].headers.contains_key("x-audit-log-reason"));
    assert_eq!(calls[1].template, Some("/users/@me"));
    assert_eq!(body(&calls[1]), json!({"avatar": picture, "banner": null}));
    assert_eq!(body(&calls[2]), json!({"username": "Crab"}));
    assert_eq!(
        body(&calls[3]),
        json!({"nick": "Helper", "bio": null, "avatar": picture})
    );

    for error in [
        guild.edit(&http).name("x").await.unwrap_err(),
        guild.edit(&http).icon(b"text".to_vec()).await.unwrap_err(),
        rda::ext::edit_profile(&http)
            .username("x")
            .await
            .unwrap_err(),
        guild
            .edit_my_profile(&http)
            .nickname("x".repeat(33))
            .await
            .unwrap_err(),
    ] {
        assert!(error.is_user(), "{error}");
    }
    assert_eq!(discord.calls().len(), 4);
}

#[tokio::test]
async fn a_single_ban_is_found_or_none() {
    const BAN: &str = "/guilds/{guild_id}/bans/{user_id}";
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let user = UserId::new(5).unwrap();
    let ban = json!({"reason": "Spam", "user": {
        "id": "5", "username": "crab", "discriminator": "0", "global_name": null,
        "avatar": null
    }});
    discord.respond(Method::Get, BAN, MockResponse::json(200, ban.to_string()));
    discord.respond(
        Method::Get,
        BAN,
        MockResponse::error(404, 10026, "Unknown Ban"),
    );
    discord.respond(
        Method::Get,
        BAN,
        MockResponse::error(403, 50013, "Missing Permissions"),
    );

    let found = guild.fetch_ban(&http, user).await.unwrap().unwrap();
    assert_eq!(found.reason.as_deref(), Some("Spam"));
    assert!(guild.fetch_ban(&http, user).await.unwrap().is_none());
    let error = guild.fetch_ban(&http, user).await.unwrap_err();
    assert_eq!(error.discord_code(), Some(50013));
}

#[tokio::test]
async fn stickers_are_edited_and_deleted() {
    const STICKER: &str = "/guilds/{guild_id}/stickers/{sticker_id}";
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let sticker = rda::model::id::StickerId::new(12).unwrap();
    discord.respond(Method::Get, STICKERS, MockResponse::json(200, "[]"));
    discord.respond(Method::Delete, STICKER, MockResponse::no_content());

    assert!(guild.fetch_stickers(&http).await.unwrap().is_empty());
    let _ = guild
        .edit_sticker(&http, sticker)
        .name("hello")
        .clear_description()
        .await;
    guild
        .delete_sticker(&http, sticker)
        .reason("Old")
        .await
        .unwrap();
    let calls = discord.calls();
    assert_eq!(calls[1].template, Some(STICKER));
    assert_eq!(
        body(&calls[1]),
        json!({"name": "hello", "description": null})
    );
    assert!(calls[2].headers.contains_key("x-audit-log-reason"));

    for error in [
        guild
            .edit_sticker(&http, sticker)
            .name("x")
            .await
            .unwrap_err(),
        guild
            .edit_sticker(&http, sticker)
            .tags("")
            .await
            .unwrap_err(),
        guild
            .edit_sticker(&http, sticker)
            .description("x")
            .await
            .unwrap_err(),
    ] {
        assert!(error.is_user(), "{error}");
    }
    assert_eq!(discord.calls().len(), 3);
}

#[tokio::test]
async fn overwrites_followers_and_voice_statuses_reach_their_endpoints() {
    const FOLLOWERS: &str = "/channels/{channel_id}/followers";
    const STATUS: &str = "/channels/{channel_id}/voice-status";
    const OVERWRITE: &str = "/channels/{channel_id}/permissions/{overwrite_id}";
    let discord = MockDiscord::new();
    let http = client(&discord);
    let channel = ChannelId::new(10).unwrap();
    let target = ChannelId::new(11).unwrap();
    let role = RoleId::new(3).unwrap();
    discord.respond(Method::Delete, OVERWRITE, MockResponse::no_content());
    discord.respond(
        Method::Post,
        FOLLOWERS,
        MockResponse::json(200, r#"{"channel_id": "10", "webhook_id": "20"}"#),
    );
    discord.respond_always(Method::Put, STATUS, MockResponse::no_content());

    channel
        .delete_overwrite(&http, role)
        .reason("Done")
        .await
        .unwrap();
    let followed = channel.follow(&http, target).await.unwrap();
    assert_eq!(followed.webhook_id.get(), 20);
    channel.set_voice_status(&http, "Ode to Joy").await.unwrap();
    channel.set_voice_status(&http, "").await.unwrap();
    let error = channel
        .set_voice_status(&http, "x".repeat(501))
        .await
        .unwrap_err();
    assert!(error.is_user());

    let calls = discord.calls();
    assert!(calls[0].path_and_query.ends_with("/permissions/3"));
    assert_eq!(body(&calls[1]), json!({"webhook_channel_id": "11"}));
    assert_eq!(body(&calls[2]), json!({"status": "Ode to Joy"}));
    assert_eq!(body(&calls[3]), json!({"status": null}));
    assert_eq!(calls.len(), 4);
}

#[tokio::test]
async fn every_other_guild_setting_reaches_its_own_field() {
    use rda::model::guild::UserNotificationSettings;

    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let channel = |id| ChannelId::new(id).unwrap();

    // The mock has no answers: only the requests matter here.
    let _ = guild
        .edit(&http)
        .afk_channel(channel(11))
        .rules_channel(channel(12))
        .updates_channel(channel(13))
        .alerts_channel(channel(14))
        .default_notifications(UserNotificationSettings::OnlyMentions)
        .boost_progress_bar(true)
        .await;
    // Taking something away wins over an image set before.
    let _ = guild
        .edit(&http)
        .splash(PNG)
        .clear_splash()
        .discovery_splash(PNG)
        .clear_discovery_splash()
        .clear_system_channel()
        .clear_alerts_channel()
        .await;
    let calls = discord.calls();
    assert_eq!(
        body(&calls[0]),
        json!({
            "afk_channel_id": "11", "rules_channel_id": "12", "public_updates_channel_id": "13",
            "safety_alerts_channel_id": "14", "default_message_notifications": 1,
            "premium_progress_bar_enabled": true
        })
    );
    assert_eq!(
        body(&calls[1]),
        json!({
            "splash": null, "discovery_splash": null, "system_channel_id": null,
            "safety_alerts_channel_id": null
        })
    );
}

#[tokio::test]
async fn the_application_links_its_pages_and_loses_its_cover() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let _ = rda::ext::edit_application(&http)
        .cover_image(PNG)
        .clear_cover_image()
        .custom_install_url("https://example.com/add")
        .role_connections_url("https://example.com/link")
        .await;
    assert_eq!(
        body(&discord.calls()[0]),
        json!({
            "cover_image": null, "custom_install_url": "https://example.com/add",
            "role_connections_verification_url": "https://example.com/link"
        })
    );
}

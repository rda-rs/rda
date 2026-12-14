//! Role and channel position helpers of `rda::ext` against a mock Discord.

use std::sync::Arc;

use rda::ext::{ChannelIdExt as _, GuildIdExt as _};
use rda::helpers::positions::Placement;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId, RoleId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};
use serde_json::{Value, json};

const GUILD_FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
const ROLES: &str = "/guilds/{guild_id}/roles";
const CHANNELS: &str = "/guilds/{guild_id}/channels";
const BOT_USER: &str = r#"{"id": "7", "username": "bot", "discriminator": "0", "avatar": null, "global_name": null, "flags": 0, "public_flags": 0, "bot": true, "mfa_enabled": true, "premium_type": 0, "locale": "en-US"}"#;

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

fn role(id: u64, position: i64) -> Value {
    json!({
        "id": id.to_string(), "name": format!("role {id}"), "color": 0,
        "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null},
        "hoist": false, "position": position, "permissions": "0", "managed": false,
        "mentionable": false, "flags": 0
    })
}

/// Guild 9, owned by someone else, with @everyone and roles 10, 11 and
/// 12 at positions 1 to 3; the bot (user 7) holds role 12.
fn mock_roles(discord: &MockDiscord) {
    let mut guild: Value = serde_json::from_str(GUILD_FIXTURE).unwrap();
    guild["id"] = json!("9");
    guild["roles"] = json!([role(9, 0), role(10, 1), role(11, 2), role(12, 3)]);
    discord.respond_always(
        Method::Get,
        "/guilds/{guild_id}",
        MockResponse::json(200, guild.to_string()),
    );
    discord.respond_always(Method::Get, "/users/@me", MockResponse::json(200, BOT_USER));
    discord.respond_always(
        Method::Get,
        "/guilds/{guild_id}/members/{user_id}",
        MockResponse::json(
            200,
            r#"{"user": {"id": "7", "username": "bot", "discriminator": "0"},
                "roles": ["12"], "joined_at": "2026-01-01T00:00:00Z", "deaf": false,
                "mute": false, "flags": 0}"#,
        ),
    );
    discord.respond_always(Method::Patch, ROLES, MockResponse::json(200, "[]"));
}

fn body(discord: &MockDiscord, method: Method, template: &str) -> Vec<Value> {
    discord
        .calls_to(method, template)
        .iter()
        .map(|call| serde_json::from_slice(&call.body).unwrap())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_role_move_sends_only_the_roles_that_change() {
    let discord = MockDiscord::new();
    mock_roles(&discord);
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let id = |id| RoleId::new(id).unwrap();

    let sent = guild
        .set_role_position(&http, id(10), Placement::Above(id(11)))
        .reason("Reorder")
        .await
        .unwrap();

    assert_eq!(sent.len(), 2);
    assert_eq!(
        body(&discord, Method::Patch, ROLES),
        [json!([{"id": "11", "position": 1}, {"id": "10", "position": 2}])]
    );
    let calls = discord.calls_to(Method::Patch, ROLES);
    assert_eq!(calls[0].headers["x-audit-log-reason"], "Reorder");
}

#[tokio::test(start_paused = true)]
async fn a_role_move_past_the_bots_highest_role_is_refused_locally() {
    let discord = MockDiscord::new();
    mock_roles(&discord);
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let id = |id| RoleId::new(id).unwrap();

    let error = guild
        .set_role_position(&http, id(10), Placement::Index(0))
        .await
        .unwrap_err();

    assert!(error.is_user(), "{error}");
    assert!(error.to_string().contains("bot's highest role"), "{error}");
    assert!(discord.calls_to(Method::Patch, ROLES).is_empty());

    // Already in place: nothing is sent.
    let sent = guild
        .set_role_position(&http, id(11), Placement::Below(id(12)))
        .await
        .unwrap();
    assert!(sent.is_empty());
    assert!(discord.calls_to(Method::Patch, ROLES).is_empty());
}

fn channel(id: u64, kind: u8, position: i64) -> Value {
    json!({
        "id": id.to_string(), "type": kind, "guild_id": "9", "name": format!("c{id}"),
        "position": position, "parent_id": null, "flags": 0, "permission_overwrites": []
    })
}

#[tokio::test(start_paused = true)]
async fn a_channel_move_stays_within_its_group() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/channels/{channel_id}",
        MockResponse::json(200, channel(22, 0, 2).to_string()),
    );
    let channels = json!([
        channel(20, 0, 0),
        channel(21, 5, 1),
        channel(22, 0, 2),
        channel(30, 2, 0),
    ]);
    discord.respond_always(
        Method::Get,
        CHANNELS,
        MockResponse::json(200, channels.to_string()),
    );
    discord.respond_always(Method::Patch, CHANNELS, MockResponse::no_content());
    let http = client(&discord);
    let id = |id| ChannelId::new(id).unwrap();

    id(22)
        .set_position(&http, Placement::Above(id(20)))
        .await
        .unwrap();
    assert_eq!(
        body(&discord, Method::Patch, CHANNELS),
        [json!([
            {"id": "22", "position": 0},
            {"id": "20", "position": 1},
            {"id": "21", "position": 2}
        ])]
    );

    let error = id(22)
        .set_position(&http, Placement::Below(id(30)))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("another category or group"),
        "{error}"
    );
    assert_eq!(discord.calls_to(Method::Patch, CHANNELS).len(), 1);
}

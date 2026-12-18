//! Guild resource helpers of `rda::ext` (roles) against a mock Discord.

use std::sync::Arc;

use rda::ext::GuildIdExt as _;
use rda::model::permissions::Permissions;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::color::Color;
use rda_model::id::{GuildId, RoleId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockCall, MockDiscord, MockResponse};
use serde_json::json;

const ROLES: &str = "/guilds/{guild_id}/roles";
const ROLE: &str = "/guilds/{guild_id}/roles/{role_id}";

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
        json!({"name": "Moderator", "colors": {"primary_color": 0x12_3456}, "unicode_emoji": null})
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

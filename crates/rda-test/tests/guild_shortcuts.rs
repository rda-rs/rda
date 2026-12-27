//! Helpers of `GuildIdExt` that read before they write.

use rda::prelude::*;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};
use serde_json::{Value, json};
use std::sync::Arc;

const MEMBER: &str = "/guilds/{guild_id}/members/{user_id}";
#[cfg(feature = "gateway")]
const GUILD: &str = "/guilds/{guild_id}";

fn client(discord: &MockDiscord) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&runtime, Arc::new(RealClock::new()))
        .unwrap()
        .0
}

fn guild() -> GuildId {
    GuildId::new(9).unwrap()
}

fn user(id: u64) -> UserId {
    UserId::new(id).unwrap()
}

fn role(id: u64) -> RoleId {
    RoleId::new(id).unwrap()
}

fn member(roles: &Value) -> MockResponse {
    let member = json!({"user": {"id": "5", "username": "a", "discriminator": "0"},
        "roles": roles, "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false,
        "flags": 0});
    MockResponse::json(200, member.to_string())
}

fn body(discord: &MockDiscord, route: &str, index: usize) -> Value {
    serde_json::from_slice(&discord.calls_to(Method::Patch, route)[index].body).unwrap()
}

#[tokio::test(start_paused = true)]
async fn roles_are_swapped_in_one_request() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, MEMBER, member(&json!(["1", "2"])));
    discord.respond_always(Method::Patch, MEMBER, member(&json!(["2", "3"])));
    let http = client(&discord);

    guild()
        .change_roles(&http, user(5), [role(3)], [role(1), role(4)])
        .reason("Another color")
        .await
        .unwrap();
    assert_eq!(body(&discord, MEMBER, 0), json!({"roles": ["2", "3"]}));

    // Nothing to change: the member has the one and lacks the other.
    let same = guild().change_roles(&http, user(5), [role(2)], [role(4)]);
    assert_eq!(same.await.unwrap().roles, [role(1), role(2)]);
    assert_eq!(discord.calls_to(Method::Patch, MEMBER).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn those_who_are_in_no_voice_channel_are_left_out_of_a_move() {
    let discord = MockDiscord::new();
    let not_connected = r#"{"code": 40032, "message": "Target user is not connected to voice."}"#;
    discord.respond(Method::Patch, MEMBER, member(&json!([])));
    discord.respond(
        Method::Patch,
        MEMBER,
        MockResponse::json(400, not_connected),
    );
    let left = r#"{"code": 10007, "message": "Unknown Member"}"#;
    discord.respond(Method::Patch, MEMBER, MockResponse::json(404, left));
    discord.respond(Method::Patch, MEMBER, member(&json!([])));
    let http = client(&discord);

    let to = ChannelId::new(70).unwrap();
    let users = [user(5), user(6), user(8), user(7)];
    let moved = guild().move_members(&http, users, to).reason("Stage");
    assert_eq!(moved.await.unwrap(), [user(5), user(7)]);
    for call in discord.calls_to(Method::Patch, MEMBER) {
        assert_eq!(call.headers["x-audit-log-reason"], "Stage");
    }
    assert_eq!(body(&discord, MEMBER, 0), json!({"channel_id": "70"}));

    // The channel is gone: nobody can be moved, which is no empty success.
    let gone = r#"{"code": 10003, "message": "Unknown Channel"}"#;
    discord.respond(Method::Patch, MEMBER, MockResponse::json(404, gone));
    let failed = guild().move_members(&http, users, to).await.unwrap_err();
    assert!(failed.is_not_found());
}

#[tokio::test(start_paused = true)]
async fn a_member_who_left_is_none() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, MEMBER, member(&json!([])));
    let gone = r#"{"code": 10007, "message": "Unknown Member"}"#;
    discord.respond(Method::Get, MEMBER, MockResponse::json(404, gone));
    let denied = r#"{"code": 50001, "message": "Missing Access"}"#;
    discord.respond(Method::Get, MEMBER, MockResponse::json(403, denied));
    let http = client(&discord);

    let member = guild().fetch_member(&http, user(5)).await.unwrap();
    assert_eq!(member.unwrap().user.id, user(5));
    assert!(
        guild()
            .fetch_member(&http, user(5))
            .await
            .unwrap()
            .is_none()
    );
    guild().fetch_member(&http, user(5)).await.unwrap_err();
}

#[cfg(feature = "gateway")]
#[tokio::test(start_paused = true)]
async fn turning_invites_off_keeps_the_other_features() {
    let discord = MockDiscord::new();
    let mut server = rda_test::client::TestGuild::new(9).json();
    server["features"] = json!(["COMMUNITY", "NEWS"]);
    let answer = MockResponse::json(200, server.to_string());
    discord.respond_always(Method::Get, GUILD, answer.clone());
    discord.respond_always(Method::Patch, GUILD, answer);
    let http = client(&discord);

    let disabled = guild().disable_invites(&http).reason("Raid").await;
    assert!(disabled.unwrap());
    let change = &discord.calls_to(Method::Patch, GUILD)[0];
    assert_eq!(change.headers["x-audit-log-reason"], "Raid");
    let features = json!(["COMMUNITY", "NEWS", "INVITES_DISABLED"]);
    assert_eq!(body(&discord, GUILD, 0), json!({"features": features}));
    assert!(!guild().enable_invites(&http).await.unwrap());
    assert_eq!(discord.calls_to(Method::Patch, GUILD).len(), 1);
}

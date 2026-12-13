//! Moderation helpers of `rda::ext` and audit log reasons against a mock
//! Discord.

use std::sync::Arc;
use std::time::Duration;

use rda::ext::GuildIdExt as _;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{GuildId, UserId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const BULK_BAN: &str = "/guilds/{guild_id}/bulk-ban";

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

fn users(range: std::ops::RangeInclusive<u64>) -> Vec<UserId> {
    range.map(|id| UserId::new(id).unwrap()).collect()
}

fn ids(json: &serde_json::Value) -> Vec<u64> {
    json.as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().parse().unwrap())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_bulk_ban_sends_batches_of_200_with_the_reason() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        BULK_BAN,
        MockResponse::json(
            200,
            r#"{"banned_users": ["1", "2"], "failed_users": ["3"]}"#,
        ),
    );
    let http = client(&discord);
    let mut list = users(1..=250);
    list.push(UserId::new(1).unwrap());

    let outcome = GuildId::new(9)
        .unwrap()
        .bulk_ban(&http, list)
        .delete_messages(Duration::from_secs(3600))
        .reason("Raid: spam links / 50%")
        .await
        .unwrap();

    let calls = discord.calls_to(Method::Post, BULK_BAN);
    assert_eq!(calls.len(), 2, "250 distinct users need two requests");
    let first: serde_json::Value = serde_json::from_slice(&calls[0].body).unwrap();
    let second: serde_json::Value = serde_json::from_slice(&calls[1].body).unwrap();
    assert_eq!(ids(&first["user_ids"]).len(), 200);
    assert_eq!(ids(&second["user_ids"]), (201..=250).collect::<Vec<_>>());
    assert_eq!(first["delete_message_seconds"], 3600);
    assert_eq!(
        calls[0].headers["x-audit-log-reason"], "Raid%3A%20spam%20links%20%2F%2050%25",
        "the reason is sent URL-encoded"
    );
    assert_eq!(outcome.ok.len(), 4, "both answers are merged");
    assert_eq!(outcome.failed.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn nobody_banned_is_an_outcome_not_an_error() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        BULK_BAN,
        MockResponse::error(500, 500_000, "Failed to ban users"),
    );
    let http = client(&discord);
    let outcome = GuildId::new(9)
        .unwrap()
        .bulk_ban(&http, users(1..=2))
        .await
        .unwrap();
    assert!(outcome.ok.is_empty());
    assert_eq!(outcome.failed, users(1..=2));
    assert!(
        discord.calls_to(Method::Post, BULK_BAN)[0]
            .headers
            .get("x-audit-log-reason")
            .is_none(),
        "no reason, no header"
    );
}

#[tokio::test(start_paused = true)]
async fn invalid_settings_send_nothing() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let too_long = guild
        .bulk_ban(&http, users(1..=1))
        .delete_messages(Duration::from_secs(8 * 24 * 3600))
        .await;
    assert!(too_long.is_err());
    let reason = guild
        .bulk_ban(&http, users(1..=1))
        .reason("x".repeat(513))
        .await;
    assert!(reason.is_err(), "a reason over 512 characters is refused");
    assert!(discord.calls().is_empty());
}

const BAN: &str = "/guilds/{guild_id}/bans/{user_id}";
const MEMBER: &str = "/guilds/{guild_id}/members/{user_id}";
const MEMBER_JSON: &str = r#"{"user": {"id": "5", "username": "a", "discriminator": "0"},
    "roles": [], "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false, "flags": 0}"#;

#[tokio::test(start_paused = true)]
async fn ban_kick_and_timeout_send_their_requests() {
    let discord = MockDiscord::new();
    discord.respond(Method::Put, BAN, MockResponse::no_content());
    discord.respond(Method::Delete, MEMBER, MockResponse::no_content());
    discord.respond_always(Method::Patch, MEMBER, MockResponse::json(200, MEMBER_JSON));
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let user = UserId::new(5).unwrap();

    guild
        .ban(&http, user)
        .delete_messages(Duration::from_secs(60))
        .reason("Spam")
        .await
        .unwrap();
    let ban = &discord.calls_to(Method::Put, BAN)[0];
    let body: serde_json::Value = serde_json::from_slice(&ban.body).unwrap();
    assert_eq!(body["delete_message_seconds"], 60);
    assert_eq!(ban.headers["x-audit-log-reason"], "Spam");

    discord.respond(Method::Delete, BAN, MockResponse::no_content());
    guild.unban(&http, user).reason("Appeal").await.unwrap();
    let unban = &discord.calls_to(Method::Delete, BAN)[0];
    assert!(unban.body.is_empty(), "an unban sends no body");
    assert_eq!(unban.headers["x-audit-log-reason"], "Appeal");

    guild.kick(&http, user).await.unwrap();
    assert_eq!(discord.calls_to(Method::Delete, MEMBER).len(), 1);

    // The test clock stands at the Unix epoch.
    guild
        .timeout(&http, user, Duration::from_secs(600))
        .await
        .unwrap();
    guild.remove_timeout(&http, user).await.unwrap();
    let patches = discord.calls_to(Method::Patch, MEMBER);
    let set: serde_json::Value = serde_json::from_slice(&patches[0].body).unwrap();
    let cleared: serde_json::Value = serde_json::from_slice(&patches[1].body).unwrap();
    assert_eq!(
        set["communication_disabled_until"],
        "1970-01-01T00:10:00.000+00:00"
    );
    assert!(cleared["communication_disabled_until"].is_null());
    assert!(
        cleared.get("communication_disabled_until").is_some(),
        "sent as null"
    );
}

#[tokio::test(start_paused = true)]
async fn timeouts_beyond_28_days_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let user = UserId::new(5).unwrap();
    for duration in [Duration::ZERO, Duration::from_secs(28 * 24 * 3600 + 1)] {
        let error = guild.timeout(&http, user, duration).await.unwrap_err();
        assert!(error.is_user(), "{error}");
    }
    let error = guild
        .ban(&http, user)
        .delete_messages(Duration::from_secs(8 * 24 * 3600))
        .await
        .unwrap_err();
    assert!(!error.is_user());
    assert!(discord.calls().is_empty());
}

const GUILD_FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");

#[tokio::test(start_paused = true)]
async fn the_guild_helpers_find_the_owner_and_the_bot_and_leave() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        "/guilds/{guild_id}",
        MockResponse::json(200, GUILD_FIXTURE),
    );
    discord.respond(
        Method::Get,
        "/users/@me",
        MockResponse::json(
            200,
            r#"{"id": "7", "username": "bot", "discriminator": "0", "avatar": null, "global_name": null, "flags": 0, "public_flags": 0, "bot": true, "mfa_enabled": true, "premium_type": 0, "locale": "en-US"}"#,
        ),
    );
    discord.respond_always(Method::Get, MEMBER, MockResponse::json(200, MEMBER_JSON));
    discord.respond(
        Method::Delete,
        "/users/@me/guilds/{guild_id}",
        MockResponse::no_content(),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();

    guild.fetch_owner(&http).await.unwrap();
    guild.me(&http).await.unwrap();
    let members = discord.calls_to(Method::Get, MEMBER);
    assert!(
        members[0]
            .path_and_query
            .ends_with("/members/80351110224678912"),
        "{}",
        members[0].path_and_query
    );
    assert!(
        members[1].path_and_query.ends_with("/members/7"),
        "{}",
        members[1].path_and_query
    );

    guild.leave(&http).await.unwrap();
    assert_eq!(
        discord
            .calls_to(Method::Delete, "/users/@me/guilds/{guild_id}")
            .len(),
        1
    );
}

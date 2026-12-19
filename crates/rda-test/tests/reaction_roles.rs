//! The `ReactionRoles` plugin: reactions on a bound message add and
//! remove roles through a running client, against a fake gateway and a
//! mock Discord.

#![cfg(feature = "gateway")]

use std::sync::Arc;
use std::time::Duration;

use rda::client::{BuildError, Client};
use rda::plugin::{ReactionRoleMode, ReactionRoles};
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{MessageId, RoleId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::FakeGateway;
use rda_test::mock::{MockCall, MockDiscord, MockResponse};
use tokio::sync::oneshot;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);
const ROLE: &str = "/guilds/{guild_id}/members/{user_id}/roles/{role_id}";
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;

fn message(id: u64) -> MessageId {
    MessageId::new(id).unwrap()
}

fn role(id: u64) -> RoleId {
    RoleId::new(id).unwrap()
}

/// A reaction event: `user` (a bot when `bot`, holding `roles`) reacted
/// with `emoji` (JSON) on message `message` of guild 9.
fn reaction(message: u64, user: u64, emoji: &str, roles: &[u64], bot: bool) -> String {
    let roles: Vec<String> = roles.iter().map(|role| format!(r#""{role}""#)).collect();
    format!(
        r#"{{"user_id": "{user}", "channel_id": "10", "message_id": "{message}",
        "guild_id": "9", "emoji": {emoji}, "burst": false, "type": 0,
        "member": {{"user": {{"id": "{user}", "username": "u", "discriminator": "0",
        "bot": {bot}}}, "roles": [{}], "joined_at": "2026-01-01T00:00:00Z",
        "deaf": false, "mute": false, "flags": 0, "pending": false}}}}"#,
        roles.join(",")
    )
}

fn removal(message: u64, user: u64, emoji: &str) -> String {
    format!(
        r#"{{"user_id": "{user}", "channel_id": "10", "message_id": "{message}",
        "guild_id": "9", "emoji": {emoji}, "burst": false, "type": 0}}"#
    )
}

/// Runs `plugin` in a client, sends `events` (name and JSON) one by one,
/// waits until the role requests reach `expected` in number, and returns
/// them as `(method, path)`.
async fn role_calls(
    plugin: ReactionRoles,
    events: &[(&str, String)],
    expected: usize,
) -> Vec<(Method, String)> {
    let client = Client::builder(Token::new("test.token").unwrap())
        .plugin(plugin)
        .build()
        .unwrap();
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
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
    discord.respond_always(Method::Put, ROLE, MockResponse::no_content());
    discord.respond_always(Method::Delete, ROLE, MockResponse::no_content());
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

    let calls = || -> Vec<MockCall> {
        let mut calls = discord.calls_to(Method::Put, ROLE);
        calls.extend(discord.calls_to(Method::Delete, ROLE));
        calls
    };
    for (event, data) in events {
        connection.dispatch(event, data).await.unwrap();
    }
    let clock = RealClock::new();
    timeout(LIMIT, async {
        while calls().len() < expected {
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the role requests are sent");
    // Give a wrongly sent extra request time to show up.
    clock.sleep(Duration::from_millis(100)).await;

    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(result.is_ok(), "{:?}", result.err().map(|e| e.to_string()));
    let mut calls: Vec<(Method, String)> = calls()
        .into_iter()
        .map(|call| (call.method, call.path_and_query))
        .collect();
    calls.sort_by(|a, b| a.1.cmp(&b.1));
    calls
}

const GAMES: &str = r#"{"id": null, "name": "🎮"}"#;
const NEWS: &str = r#"{"id": "70", "name": "news"}"#;
const OTHER: &str = r#"{"id": null, "name": "👍"}"#;

#[tokio::test]
async fn reactions_add_and_remove_the_bound_roles() {
    let plugin = ReactionRoles::new()
        .message(message(100))
        .bind("🎮", role(20))
        .bind(rda_model::id::EmojiId::new(70).unwrap(), role(21))
        .message(message(101))
        .mode(ReactionRoleMode::AddOnly)
        .bind("🎮", role(22));
    let add = "MESSAGE_REACTION_ADD";
    let remove = "MESSAGE_REACTION_REMOVE";
    let events = [
        (add, reaction(100, 7, GAMES, &[], false)),
        // A custom emoji matches by ID.
        (add, reaction(100, 8, NEWS, &[], false)),
        // Ignored: an unbound emoji, another message, a bot, a role the
        // member already has.
        (add, reaction(100, 7, OTHER, &[], false)),
        (add, reaction(555, 7, GAMES, &[], false)),
        (add, reaction(100, 3, GAMES, &[], true)),
        (add, reaction(100, 9, GAMES, &[20], false)),
        (remove, removal(100, 8, NEWS)),
        // An add-only message keeps the role on removal.
        (add, reaction(101, 7, GAMES, &[], false)),
        (remove, removal(101, 7, GAMES)),
    ];
    let calls = role_calls(plugin, &events, 4).await;

    let path = |user: u64, role: u64| format!("/api/v10/guilds/9/members/{user}/roles/{role}");
    assert_eq!(
        calls,
        vec![
            (Method::Put, path(7, 20)),
            (Method::Put, path(7, 22)),
            (Method::Put, path(8, 21)),
            (Method::Delete, path(8, 21)),
        ]
    );
}

#[tokio::test]
async fn a_unique_message_keeps_one_role_per_member() {
    let plugin = ReactionRoles::new()
        .message(message(100))
        .mode(ReactionRoleMode::Unique)
        .bind("🟥", role(30))
        .bind("🟦", role(31))
        .bind("🟩", role(32))
        .reason("Color pick");
    let blue = r#"{"id": null, "name": "🟦"}"#;
    // The member has red and green and picks blue.
    let events = [(
        "MESSAGE_REACTION_ADD",
        reaction(100, 7, blue, &[30, 32], false),
    )];
    let calls = role_calls(plugin, &events, 3).await;

    let path = |role: u64| format!("/api/v10/guilds/9/members/7/roles/{role}");
    assert_eq!(
        calls,
        vec![
            (Method::Delete, path(30)),
            (Method::Put, path(31)),
            (Method::Delete, path(32)),
        ]
    );
}

fn problems(result: std::result::Result<Client, BuildError>) -> Vec<String> {
    result.expect_err("an invalid setup").problems().to_vec()
}

#[test]
fn bad_bindings_are_build_errors() {
    let build = |plugin: ReactionRoles| {
        Client::builder(Token::new("test.token").unwrap())
            .plugin(plugin)
            .build()
    };
    let cases = [
        (
            ReactionRoles::new().bind("🎮", role(20)),
            "before any `message`",
        ),
        (ReactionRoles::new().message(message(1)), "no bindings"),
        (
            ReactionRoles::new()
                .message(message(1))
                .bind("🎮", role(20))
                .message(message(1))
                .bind("📰", role(21)),
            "named twice",
        ),
        (
            ReactionRoles::new()
                .message(message(1))
                .bind("🎮", role(20))
                .bind("🎮", role(21)),
            "bound twice",
        ),
    ];
    for (plugin, expected) in cases {
        let problems = problems(build(plugin));
        assert!(
            problems.iter().any(|problem| problem.contains(expected)),
            "{problems:?}"
        );
    }
    let client = build(
        ReactionRoles::new()
            .message(message(1))
            .bind("🎮", role(20)),
    )
    .unwrap();
    let intents = client.intents();
    assert!(intents.contains(rda_model::gateway::Intents::GUILD_MESSAGE_REACTIONS));
}

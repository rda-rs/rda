//! Pagers over pinned messages and reactions, and bulk deletes of old
//! messages, against a mock Discord.

use std::sync::Arc;

use rda::ext::{ChannelIdExt as _, MessageExt as _};
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, MessageId};
use rda_model::json::FromJson as _;
use rda_model::message::{Message, ReactionType};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const PINS: &str = "/channels/{channel_id}/messages/pins";
const REACTIONS: &str = "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}";
const BULK: &str = "/channels/{channel_id}/messages/bulk-delete";
const ONE: &str = "/channels/{channel_id}/messages/{message_id}";

/// 2026-06-01T00:00:00Z.
const NOW_MILLIS: i64 = 1_780_272_000_000;

fn client(discord: &MockDiscord) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(NOW_MILLIS))),
        )
        .unwrap();
    http
}

fn message_json(id: u64) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "10", "author": {{"id": "2", "username": "a",
        "discriminator": "0"}}, "content": "m{id}", "timestamp": "2026-01-01T00:00:00Z",
        "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
        "mention_roles": [], "attachments": [], "embeds": [], "pinned": true, "type": 0}}"#
    )
}

fn pins(ids_and_days: &[(u64, u32)], has_more: bool) -> MockResponse {
    let items: Vec<String> = ids_and_days
        .iter()
        .map(|(id, day)| {
            format!(
                r#"{{"pinned_at": "2026-05-{day:02}T00:00:00Z", "message": {}}}"#,
                message_json(*id)
            )
        })
        .collect();
    MockResponse::json(
        200,
        format!(
            r#"{{"items": [{}], "has_more": {has_more}}}"#,
            items.join(",")
        ),
    )
}

fn users(ids: impl IntoIterator<Item = u64>) -> MockResponse {
    let users: Vec<String> = ids
        .into_iter()
        .map(|id| format!(r#"{{"id": "{id}", "username": "u{id}", "discriminator": "0"}}"#))
        .collect();
    MockResponse::json(200, format!("[{}]", users.join(",")))
}

#[tokio::test(start_paused = true)]
async fn pins_are_paged_by_their_pin_time() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, PINS, pins(&[(1, 20), (2, 10)], true));
    discord.respond(Method::Get, PINS, pins(&[(3, 5)], false));
    let http = client(&discord);

    let all = ChannelId::new(10)
        .unwrap()
        .pinned_messages(&http)
        .page_size(2)
        .collect()
        .await
        .unwrap();
    let ids: Vec<u64> = all.iter().map(|pin| pin.message.id.get()).collect();
    assert_eq!(ids, [1, 2, 3]);
    let calls = discord.calls_to(Method::Get, PINS);
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/channels/10/messages/pins?limit=2"
    );
    assert!(
        calls[1]
            .path_and_query
            .ends_with("before=2026-05-10T00%3A00%3A00.000%2B00%3A00"),
        "{}",
        calls[1].path_and_query
    );
}

#[tokio::test(start_paused = true)]
async fn reaction_users_are_paged_after_the_last_user() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, REACTIONS, users([4, 5]));
    discord.respond(Method::Get, REACTIONS, users([6]));
    let http = client(&discord);
    let message = Message::from_json(&mut message_json(7).into_bytes()).unwrap();

    let reacted = message
        .reaction_users(&http, "👍")
        .page_size(2)
        .kind(ReactionType::Burst)
        .collect()
        .await
        .unwrap();
    assert_eq!(reacted.len(), 3);
    let calls = discord.calls_to(Method::Get, REACTIONS);
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/channels/10/messages/7/reactions/%F0%9F%91%8D?limit=2&type=1"
    );
    assert_eq!(
        calls[1].path_and_query,
        "/api/v10/channels/10/messages/7/reactions/%F0%9F%91%8D?limit=2&after=5&type=1"
    );
}

#[tokio::test(start_paused = true)]
async fn messages_older_than_two_weeks_are_deleted_one_by_one() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, BULK, MockResponse::no_content());
    discord.respond_always(Method::Delete, ONE, MockResponse::no_content());
    let http = client(&discord);
    let snowflake = |days_ago: i64| {
        let millis = NOW_MILLIS - days_ago * 86_400_000 - 1_420_070_400_000;
        MessageId::new(u64::try_from(millis).unwrap() << 22).unwrap()
    };
    let (recent_a, recent_b, old) = (snowflake(1), snowflake(13), snowflake(15));

    ChannelId::new(10)
        .unwrap()
        .bulk_delete(&http, [recent_a, old, recent_b])
        .await
        .unwrap();
    let bulk = discord.calls_to(Method::Post, BULK);
    assert_eq!(bulk.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&bulk[0].body).unwrap();
    assert_eq!(
        body["messages"],
        serde_json::json!([recent_a.to_string(), recent_b.to_string()])
    );
    let single = discord.calls_to(Method::Delete, ONE);
    assert_eq!(single.len(), 1);
    assert!(
        single[0]
            .path_and_query
            .ends_with(&format!("/messages/{old}"))
    );
}

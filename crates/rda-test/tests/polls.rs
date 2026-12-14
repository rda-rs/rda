//! Polls against a mock Discord: sending one with a message, the limits
//! checked before sending, ending a poll and paging through its voters.

use std::sync::Arc;
use std::time::Duration;

use rda::ext::{ChannelIdExt as _, MessageExt as _};
use rda_base::time::Wall;
use rda_http::builders::Reply;
use rda_http::builders::poll::Poll;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, EmojiId, UserId};
use rda_model::json::FromJson as _;
use rda_model::message::Message;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const MESSAGES: &str = "/channels/{channel_id}/messages";
const EXPIRE: &str = "/channels/{channel_id}/polls/{message_id}/expire";
const VOTERS: &str = "/channels/{channel_id}/polls/{message_id}/answers/{answer_id}";

fn message_json(id: u64, channel: u64) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "{channel}", "author": {{"id": "2", "username": "a",
        "discriminator": "0"}}, "content": "", "timestamp": "2026-01-01T00:00:00Z",
        "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
        "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0}}"#
    )
}

fn message(id: u64, channel: u64) -> Message {
    Message::from_json(&mut message_json(id, channel).into_bytes()).unwrap()
}

/// A message with a poll, ended (`finalized`) or still running.
fn poll_message(id: u64, channel: u64, finalized: bool) -> Message {
    let poll = format!(
        r#""poll": {{"question": {{"text": "Lunch?"}}, "answers": [{{"answer_id": 1,
        "poll_media": {{"text": "Pizza"}}}}], "expiry": "2026-01-02T00:00:00Z",
        "allow_multiselect": false, "layout_type": 1,
        "results": {{"is_finalized": {finalized}, "answer_counts": []}}}}, "type": 0}}"#
    );
    let json = message_json(id, channel).replace(r#""type": 0}"#, &poll);
    Message::from_json(&mut json.into_bytes()).unwrap()
}

/// A page of voters with the user IDs `ids`.
fn voters(ids: impl IntoIterator<Item = u64>) -> MockResponse {
    let users: Vec<String> = ids
        .into_iter()
        .map(|id| format!(r#"{{"id": "{id}", "username": "u{id}", "discriminator": "0"}}"#))
        .collect();
    MockResponse::json(200, format!(r#"{{"users": [{}]}}"#, users.join(",")))
}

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

#[tokio::test(start_paused = true)]
async fn a_poll_is_sent_with_the_message() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message_json(30, 10)),
    );
    let http = client(&discord);
    let poll = Poll::new("Which day works?")
        .answer("Friday")
        .answer_with_emoji("Saturday", "🎉")
        .answer_with_emoji("Sunday", EmojiId::new(41_771_983_429_993_937).unwrap())
        .duration(Duration::from_secs(72 * 3600))
        .multiselect();

    ChannelId::new(10)
        .unwrap()
        .send(&http, Reply::new().content("Game night").poll(poll))
        .await
        .unwrap();

    let calls = discord.calls_to(Method::Post, MESSAGES);
    let body: serde_json::Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!(body["content"], "Game night");
    assert_eq!(
        body["poll"],
        serde_json::json!({
            "question": {"text": "Which day works?"},
            "answers": [
                {"poll_media": {"text": "Friday"}},
                {"poll_media": {"text": "Saturday", "emoji": {"name": "🎉"}}},
                {"poll_media": {"text": "Sunday", "emoji": {"id": "41771983429993937"}}},
            ],
            "duration": 72,
            "allow_multiselect": true,
        })
    );
}

#[tokio::test(start_paused = true)]
async fn a_poll_over_the_limits_is_not_sent() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let channel = ChannelId::new(10).unwrap();
    let eleven = (1..=11).fold(Poll::new("Pick one"), |poll, n| {
        poll.answer(format!("Option {n}"))
    });
    let invalid = [
        eleven,
        Poll::new("No answers"),
        Poll::new("Q").answer("a".repeat(56)),
        Poll::new("q".repeat(301)).answer("A"),
        Poll::new("Q")
            .answer("A")
            .duration(Duration::from_secs(769 * 3600)),
        Poll::new("Q")
            .answer("A")
            .duration(Duration::from_secs(90 * 60)),
    ];
    for poll in invalid {
        let error = channel
            .send(&http, Reply::new().poll(poll))
            .await
            .unwrap_err();
        assert_eq!(*error.kind(), rda::ErrorKind::InvalidMessage, "{error}");
    }
    assert!(discord.calls().is_empty(), "nothing reached Discord");

    let error = message(5, 10)
        .edit(&http, Reply::new().poll(Poll::new("Q").answer("A")))
        .await
        .unwrap_err();
    assert_eq!(*error.kind(), rda::ErrorKind::InvalidMessage);
    assert!(
        discord.calls().is_empty(),
        "a sent message cannot get a poll"
    );
}

#[tokio::test(start_paused = true)]
async fn ending_a_poll_expires_it() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        EXPIRE,
        MockResponse::json(200, message_json(5, 10)),
    );
    let http = client(&discord);

    let ended = poll_message(5, 10, false).end_poll(&http).await.unwrap();
    assert_eq!(ended.id.get(), 5);
    let calls = discord.calls_to(Method::Post, EXPIRE);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/channels/10/polls/5/expire"
    );
}

#[tokio::test(start_paused = true)]
async fn polls_that_cannot_be_ended_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let no_poll = message(5, 10).end_poll(&http).await.unwrap_err();
    assert!(no_poll.is_user());
    let ended = poll_message(5, 10, true).end_poll(&http).await.unwrap_err();
    assert_eq!(ended.user_message(), Some("This poll has already ended."));
    assert!(discord.calls_to(Method::Post, EXPIRE).is_empty());
}

#[tokio::test(start_paused = true)]
async fn voters_are_paged_with_after_until_a_short_page() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, VOTERS, voters(1..=100));
    // A repeated user at the boundary is given only once.
    discord.respond(Method::Get, VOTERS, voters([100, 101, 102]));
    let http = client(&discord);

    let users = message(5, 10)
        .poll_voters(&http, 2)
        .collect()
        .await
        .unwrap();
    let ids: Vec<u64> = users.iter().map(|user| user.id.get()).collect();
    assert_eq!(ids, (1..=102).collect::<Vec<_>>());

    let calls = discord.calls_to(Method::Get, VOTERS);
    assert_eq!(calls.len(), 2, "the short second page ends the walk");
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/channels/10/polls/5/answers/2?limit=100"
    );
    assert_eq!(
        calls[1].path_and_query,
        "/api/v10/channels/10/polls/5/answers/2?limit=100&after=100"
    );
}

#[tokio::test(start_paused = true)]
async fn a_limit_stops_the_walk_and_trims_the_last_page() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, VOTERS, voters(11..=20));
    discord.respond(Method::Get, VOTERS, voters(21..=23));
    let http = client(&discord);

    let mut pager = http
        .answer_voters(ChannelId::new(10).unwrap(), message(5, 10).id, 1)
        .after(UserId::new(10).unwrap())
        .page_size(10)
        .limit(13);
    let mut ids = Vec::new();
    while let Some(user) = pager.next().await {
        ids.push(user.unwrap().id.get());
    }
    assert_eq!(ids, (11..=23).collect::<Vec<_>>());
    assert!(pager.next().await.is_none(), "an ended walk stays ended");

    let calls = discord.calls_to(Method::Get, VOTERS);
    assert_eq!(calls.len(), 2);
    assert!(calls[0].path_and_query.ends_with("?limit=10&after=10"));
    assert!(calls[1].path_and_query.ends_with("?limit=3&after=20"));
}

#[tokio::test(start_paused = true)]
async fn a_failed_page_ends_the_walk_with_its_error() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        VOTERS,
        MockResponse::error(404, 10008, "Unknown Message"),
    );
    let http = client(&discord);

    let mut pager = message(5, 10).poll_voters(&http, 1);
    assert!(pager.next().await.unwrap().is_err());
    assert!(pager.next().await.is_none());
    assert_eq!(discord.calls().len(), 1);
}

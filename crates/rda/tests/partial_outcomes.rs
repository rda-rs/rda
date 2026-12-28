//! What helpers that take several requests say when one in the middle fails.

#![cfg(feature = "framework")]

use std::sync::Arc;

use rda::ext::{ChannelIdExt as _, GuildIdExt as _, Purge};
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId, MessageId, UserId};
use rda_model::message::Message;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const MESSAGES: &str = "/channels/{channel_id}/messages";
const MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";
const BULK_DELETE: &str = "/channels/{channel_id}/messages/bulk-delete";
const MEMBER: &str = "/guilds/{guild_id}/members/{user_id}";

const MEMBER_BODY: &str = r#"{"user": {"id": "5", "username": "a", "discriminator": "0"},
    "roles": [], "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false,
    "flags": 0}"#;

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

fn denied() -> MockResponse {
    MockResponse::error(403, 50013, "Missing Permissions")
}

/// A page of the messages with these IDs.
fn page(ids: impl Iterator<Item = u64>) -> MockResponse {
    let messages: Vec<String> = ids
        .map(|id| {
            format!(
                r#"{{"id": "{id}", "channel_id": "20", "author": {{"id": "2", "username": "a",
                "discriminator": "0"}}, "content": "hi", "timestamp": "2026-01-01T00:00:00Z",
                "edited_timestamp": null, "tts": false, "mention_everyone": false,
                "mentions": [], "mention_roles": [], "attachments": [], "embeds": [],
                "pinned": false, "type": 0}}"#
            )
        })
        .collect();
    MockResponse::json(200, format!("[{}]", messages.join(",")))
}

/// A purge of the messages 1 to 250, which takes three bulk deletes, and
/// Discord's answers to these.
fn purge(answers: [MockResponse; 3]) -> (MockDiscord, Purge) {
    let discord = MockDiscord::new();
    for ids in [151..=250, 51..=150, 1..=50] {
        discord.respond(Method::Get, MESSAGES, page(ids.rev()));
    }
    for answer in answers {
        discord.respond(Method::Post, BULK_DELETE, answer);
    }
    let http = client(&discord);
    let purge = ChannelId::new(20).unwrap().purge(&http, 250);
    (discord, purge)
}

fn ids(messages: &[Message]) -> Vec<u64> {
    messages.iter().map(|message| message.id.get()).collect()
}

#[tokio::test(start_paused = true)]
async fn a_purge_that_fails_halfway_says_what_is_deleted() {
    let gone = MockResponse::no_content;
    let (discord, whole) = purge([gone(), gone(), gone()]);
    let outcome = whole.outcome().await.unwrap();
    assert_eq!(ids(&outcome.ok), (1..=250).rev().collect::<Vec<_>>());
    assert!(outcome.failed.is_empty());
    assert_eq!(discord.calls_to(Method::Post, BULK_DELETE).len(), 3);

    let (discord, half) = purge([gone(), denied(), gone()]);
    let outcome = half.outcome().await.unwrap();
    assert_eq!(ids(&outcome.ok), (151..=250).rev().collect::<Vec<_>>());
    assert_eq!(ids(&outcome.failed), (1..=150).rev().collect::<Vec<_>>());
    // It stops at the failure.
    assert_eq!(discord.calls_to(Method::Post, BULK_DELETE).len(), 2);

    // Awaiting the purge itself gives the error, and so does an outcome
    // without anything deleted.
    let (_discord, half) = purge([gone(), denied(), gone()]);
    assert_eq!(half.await.unwrap_err().discord_code(), Some(50013));
    let (_discord, nothing) = purge([denied(), gone(), gone()]);
    let error = nothing.outcome().await.unwrap_err();
    assert_eq!(error.discord_code(), Some(50013));
}

#[tokio::test(start_paused = true)]
async fn a_message_somebody_else_deleted_counts_as_neither() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, MESSAGES, page(1..=1));
    let gone = MockResponse::error(404, 10008, "Unknown Message");
    discord.respond(Method::Delete, MESSAGE, gone);
    let http = client(&discord);

    let purge = ChannelId::new(20).unwrap().purge(&http, 1);
    let outcome = purge.outcome().await.unwrap();
    assert!(outcome.ok.is_empty() && outcome.failed.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_bulk_delete_that_fails_halfway_says_what_is_deleted() {
    let messages: Vec<MessageId> = (1..=250).map(|id| MessageId::new(id).unwrap()).collect();
    let channel = ChannelId::new(20).unwrap();
    let discord = MockDiscord::new();
    let http = client(&discord);

    discord.respond(Method::Post, BULK_DELETE, MockResponse::no_content());
    discord.respond(Method::Post, BULK_DELETE, denied());
    let outcome = channel.bulk_delete(&http, messages.clone()).outcome();
    let outcome = outcome.await.unwrap();
    assert_eq!(outcome.ok, messages[..100]);
    assert_eq!(outcome.failed, messages[100..]);
    // It stops at the failure.
    assert_eq!(discord.calls_to(Method::Post, BULK_DELETE).len(), 2);

    // Nothing was deleted: the caller gets the reason.
    discord.respond(Method::Post, BULK_DELETE, denied());
    let error = channel.bulk_delete(&http, messages).outcome();
    let error = error.await.unwrap_err();
    assert_eq!(error.discord_code(), Some(50013));
}

#[tokio::test(start_paused = true)]
async fn a_move_that_fails_halfway_says_who_was_moved() {
    let users = [5, 6, 7, 8].map(|id| UserId::new(id).unwrap());
    let [first, not_in_voice, refused, left] = users;
    let (guild, stage) = (GuildId::new(9).unwrap(), ChannelId::new(70).unwrap());
    let moved = || MockResponse::json(200, MEMBER_BODY);
    let absent = || MockResponse::error(400, 40032, "Target user is not connected to voice.");

    let discord = MockDiscord::new();
    for answer in [moved(), absent(), denied()] {
        discord.respond(Method::Patch, MEMBER, answer);
    }
    let http = client(&discord);
    let outcome = guild.move_members(&http, users, stage).outcome();
    let outcome = outcome.await.unwrap();
    assert_eq!(outcome.ok, [first]);
    assert_eq!(outcome.failed, [not_in_voice, refused, left]);
    assert_eq!(discord.calls_to(Method::Patch, MEMBER).len(), 3);

    // Nobody was moved: the reason is worth more than two lists.
    discord.respond(Method::Patch, MEMBER, denied());
    let error = guild.move_members(&http, users, stage).outcome();
    let error = error.await.unwrap_err();
    assert_eq!(error.discord_code(), Some(50013));
}

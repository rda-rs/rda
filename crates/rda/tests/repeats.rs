//! Which requests the helpers of `rda::ext` send again when Discord fails.

#![cfg(feature = "framework")]

use std::sync::Arc;

use rda::ext::{ChannelIdExt as _, GuildIdExt as _, UserIdExt as _};
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId, MessageId, ScheduledEventId, UserId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const EVENT: &str = "/guilds/{guild_id}/scheduled-events/{guild_scheduled_event_id}";

const EVENT_BODY: &str = r#"{"id": "12", "guild_id": "9", "channel_id": null, "creator_id": null,
    "name": "Meetup", "description": null, "scheduled_start_time": "2027-01-01T18:00:00+00:00",
    "scheduled_end_time": "2027-01-01T20:00:00+00:00", "privacy_level": 2, "status": 1,
    "entity_type": 3, "entity_id": null, "entity_metadata": {"location": "Town hall"},
    "image": null, "recurrence_rule": null, "guild_scheduled_event_exceptions": []}"#;

const DMS: &str = "/users/@me/channels";
const MESSAGES: &str = "/channels/{channel_id}/messages";
const BULK_DELETE: &str = "/channels/{channel_id}/messages/bulk-delete";

const DM_BODY: &str = r#"{"id": "70", "type": 1, "last_message_id": null, "flags": 0,
    "recipients": [{"id": "7", "username": "u", "discriminator": "0"}]}"#;

const MESSAGE_BODY: &str = r#"{"id": "5", "channel_id": "70", "author": {"id": "2",
    "username": "a", "discriminator": "0"}, "content": "hi",
    "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null, "tts": false,
    "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
    "embeds": [], "pinned": false, "type": 0}"#;

/// Makes the first `method` request to `template` fail, and answers the
/// others with `response`.
fn fail_once(
    discord: &MockDiscord,
    method: Method,
    template: &'static str,
    response: MockResponse,
) {
    discord.respond(method, template, MockResponse::json(502, "{}"));
    discord.respond_always(method, template, response);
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
async fn an_edit_of_an_event_is_sent_again_unless_it_changes_the_status() {
    let answer = || MockResponse::json(200, EVENT_BODY);
    let guild = GuildId::new(9).unwrap();
    let event = ScheduledEventId::new(12).unwrap();

    let discord = MockDiscord::new();
    fail_once(&discord, Method::Patch, EVENT, answer());
    let http = client(&discord);
    guild
        .edit_scheduled_event(&http, event)
        .name("Meetup")
        .await
        .unwrap();
    assert_eq!(discord.calls_to(Method::Patch, EVENT).len(), 2);

    // The event may have started already: starting it again would fail.
    let discord = MockDiscord::new();
    fail_once(&discord, Method::Patch, EVENT, answer());
    let http = client(&discord);
    let error = guild
        .edit_scheduled_event(&http, event)
        .start()
        .await
        .unwrap_err();
    let status = error.http_error().and_then(|error| error.status());
    assert_eq!(status, Some(502), "{error}");
    assert_eq!(discord.calls_to(Method::Patch, EVENT).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn opening_a_dm_is_tried_again() {
    let discord = MockDiscord::new();
    fail_once(
        &discord,
        Method::Post,
        DMS,
        MockResponse::json(200, DM_BODY),
    );
    discord.respond_always(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, MESSAGE_BODY),
    );
    let http = client(&discord);

    UserId::new(7).unwrap().send(&http, "hi").await.unwrap();
    assert_eq!(discord.calls_to(Method::Post, DMS).len(), 2);
    assert_eq!(discord.calls_to(Method::Post, MESSAGES).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_bulk_delete_is_sent_again() {
    let discord = MockDiscord::new();
    fail_once(
        &discord,
        Method::Post,
        BULK_DELETE,
        MockResponse::no_content(),
    );
    let http = client(&discord);
    // IDs from after the client's clock, so none counts as too old.
    let messages = [1, 2].map(|id| MessageId::new(id << 22).unwrap());

    ChannelId::new(20)
        .unwrap()
        .bulk_delete(&http, messages)
        .await
        .unwrap();
    let calls = discord.calls_to(Method::Post, BULK_DELETE);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].body, calls[1].body);
}

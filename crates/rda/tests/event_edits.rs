//! What becomes of a change to a scheduled event when Discord fails.

#![cfg(feature = "framework")]

use std::sync::Arc;

use rda::ext::GuildIdExt as _;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{GuildId, ScheduledEventId};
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

/// A client for a Discord that fails once and then answers with the event.
fn client(discord: &MockDiscord) -> Http {
    discord.respond(Method::Patch, EVENT, MockResponse::json(502, "{}"));
    discord.respond_always(Method::Patch, EVENT, MockResponse::json(200, EVENT_BODY));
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
async fn an_edit_is_sent_again_unless_it_changes_the_status() {
    let guild = GuildId::new(9).unwrap();
    let event = ScheduledEventId::new(12).unwrap();

    let discord = MockDiscord::new();
    let http = client(&discord);
    guild
        .edit_scheduled_event(&http, event)
        .name("Meetup")
        .await
        .unwrap();
    assert_eq!(discord.calls_to(Method::Patch, EVENT).len(), 2);

    // The event may have started already: starting it again would fail.
    let discord = MockDiscord::new();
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

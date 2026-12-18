//! Guild feature helpers of `rda::ext` (scheduled events, auto
//! moderation, stage instances, soundboard, onboarding and the welcome
//! screen) against a mock Discord.

use std::sync::Arc;

use rda::ext::{EventLocation, GuildIdExt as _};
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId, ScheduledEventId, UserId};
use rda_model::secret::Token;
use rda_model::timestamp::Timestamp;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockCall, MockDiscord, MockResponse};
use serde_json::json;

const EVENTS: &str = "/guilds/{guild_id}/scheduled-events";
const EVENT: &str = "/guilds/{guild_id}/scheduled-events/{guild_scheduled_event_id}";
const EVENT_USERS: &str = "/guilds/{guild_id}/scheduled-events/{guild_scheduled_event_id}/users";
/// The first bytes of a PNG file, enough for its type to be recognized.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nab";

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

fn time(text: &str) -> Timestamp {
    Timestamp::parse(text).unwrap()
}

fn event_json() -> String {
    json!({
        "id": "12", "guild_id": "9", "channel_id": null, "creator_id": null,
        "name": "Meetup", "description": null,
        "scheduled_start_time": "2027-01-01T18:00:00+00:00",
        "scheduled_end_time": "2027-01-01T20:00:00+00:00",
        "privacy_level": 2, "status": 1, "entity_type": 3, "entity_id": null,
        "entity_metadata": {"location": "Town hall"}, "image": null,
        "recurrence_rule": null, "guild_scheduled_event_exceptions": []
    })
    .to_string()
}

#[tokio::test(start_paused = true)]
async fn scheduled_events_are_created_for_each_location() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, EVENTS, MockResponse::json(200, event_json()));
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let (start, end) = (time("2027-01-01T18:00:00Z"), time("2027-01-01T20:00:00Z"));
    let stage = ChannelId::new(20).unwrap();
    let voice = ChannelId::new(21).unwrap();

    guild
        .create_scheduled_event(&http, "Meetup", start, EventLocation::external("Town hall"))
        .end(end)
        .description("Snacks provided")
        .image(PNG)
        .reason("Monthly")
        .await
        .unwrap();
    guild
        .create_scheduled_event(&http, "Talk", start, EventLocation::Stage(stage))
        .await
        .unwrap();
    guild
        .create_scheduled_event(&http, "Games", start, EventLocation::Voice(voice))
        .end(end)
        .await
        .unwrap();

    let posts = discord.calls_to(Method::Post, EVENTS);
    assert_eq!(
        body(&posts[0]),
        json!({
            "name": "Meetup", "privacy_level": 2, "entity_type": 3,
            "entity_metadata": {"location": "Town hall"},
            "scheduled_start_time": "2027-01-01T18:00:00.000+00:00",
            "scheduled_end_time": "2027-01-01T20:00:00.000+00:00",
            "description": "Snacks provided",
            "image": "data:image/png;base64,iVBORw0KGgphYg=="
        })
    );
    assert_eq!(posts[0].headers["x-audit-log-reason"], "Monthly");
    assert_eq!(
        body(&posts[1]),
        json!({
            "name": "Talk", "privacy_level": 2, "entity_type": 1, "channel_id": "20",
            "scheduled_start_time": "2027-01-01T18:00:00.000+00:00"
        })
    );
    assert_eq!(body(&posts[2])["entity_type"], 2);
    assert_eq!(body(&posts[2])["channel_id"], "21");
    assert_eq!(
        body(&posts[2])["scheduled_end_time"],
        "2027-01-01T20:00:00.000+00:00"
    );
}

#[tokio::test(start_paused = true)]
async fn bad_scheduled_events_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let event = ScheduledEventId::new(12).unwrap();
    let start = time("2027-01-01T18:00:00Z");
    let place = || EventLocation::external("Town hall");

    let errors = [
        // An external event needs an end time.
        guild
            .create_scheduled_event(&http, "Meetup", start, place())
            .await
            .unwrap_err(),
        guild
            .create_scheduled_event(&http, "", start, place())
            .end(start)
            .await
            .unwrap_err(),
        guild
            .create_scheduled_event(&http, "Meetup", start, EventLocation::external(""))
            .end(start)
            .await
            .unwrap_err(),
        guild
            .create_scheduled_event(&http, "Meetup", start, place())
            .end(start)
            .description("x".repeat(1001))
            .await
            .unwrap_err(),
        guild
            .create_scheduled_event(&http, "Meetup", start, place())
            .end(start)
            .image(b"plain text".to_vec())
            .await
            .unwrap_err(),
        guild
            .edit_scheduled_event(&http, event)
            .location(place())
            .await
            .unwrap_err(),
        guild
            .edit_scheduled_event(&http, event)
            .name("x".repeat(101))
            .await
            .unwrap_err(),
    ];
    for error in errors {
        assert!(error.is_user(), "{error}");
    }
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn scheduled_events_are_edited_moved_and_their_status_changed() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, EVENT, MockResponse::json(200, event_json()));
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let event = ScheduledEventId::new(12).unwrap();

    guild
        .edit_scheduled_event(&http, event)
        .name("Big meetup")
        .clear_description()
        .location(EventLocation::external("Park"))
        .end_time(time("2027-01-01T22:00:00Z"))
        .reason("Moved outside")
        .await
        .unwrap();
    guild
        .edit_scheduled_event(&http, event)
        .location(EventLocation::Voice(ChannelId::new(21).unwrap()))
        .start_time(time("2027-01-02T18:00:00Z"))
        .await
        .unwrap();
    guild
        .edit_scheduled_event(&http, event)
        .cancel()
        .start()
        .await
        .unwrap();
    guild
        .edit_scheduled_event(&http, event)
        .complete()
        .clear_recurrence()
        .await
        .unwrap();

    let edits = discord.calls_to(Method::Patch, EVENT);
    assert_eq!(
        edits[0].path_and_query,
        "/api/v10/guilds/9/scheduled-events/12"
    );
    assert_eq!(
        body(&edits[0]),
        json!({
            "name": "Big meetup", "description": null,
            "scheduled_end_time": "2027-01-01T22:00:00.000+00:00",
            "entity_type": 3, "channel_id": null,
            "entity_metadata": {"location": "Park"}
        })
    );
    assert_eq!(edits[0].headers["x-audit-log-reason"], "Moved%20outside");
    assert_eq!(
        body(&edits[1]),
        json!({
            "scheduled_start_time": "2027-01-02T18:00:00.000+00:00",
            "entity_type": 2, "channel_id": "21", "entity_metadata": null
        })
    );
    assert_eq!(body(&edits[2]), json!({"status": 2}));
    assert_eq!(
        body(&edits[3]),
        json!({"status": 3, "recurrence_rule": null})
    );
}

#[tokio::test(start_paused = true)]
async fn scheduled_events_are_fetched_deleted_and_their_users_paged() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        EVENTS,
        MockResponse::json(200, format!("[{}]", event_json())),
    );
    discord.respond(Method::Get, EVENT, MockResponse::json(200, event_json()));
    discord.respond(Method::Delete, EVENT, MockResponse::no_content());
    let subscriber = |id: u64| {
        json!({
            "guild_scheduled_event_id": "12", "user_id": id.to_string(), "response": 1,
            "user": {"id": id.to_string(), "username": "user", "discriminator": "0",
                "global_name": null, "avatar": null}
        })
    };
    discord.respond(
        Method::Get,
        EVENT_USERS,
        MockResponse::json(200, json!([subscriber(5), subscriber(6)]).to_string()),
    );
    discord.respond(
        Method::Get,
        EVENT_USERS,
        MockResponse::json(200, json!([subscriber(7)]).to_string()),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let event = ScheduledEventId::new(12).unwrap();

    let listed = guild
        .fetch_scheduled_events(&http)
        .with_user_count()
        .await
        .unwrap();
    guild.fetch_scheduled_event(&http, event).await.unwrap();
    guild.delete_scheduled_event(&http, event).await.unwrap();
    let users = guild
        .scheduled_event_users(&http, event)
        .with_member()
        .page_size(2)
        .collect()
        .await
        .unwrap();

    assert_eq!(listed.len(), 1);
    let gets = discord.calls_to(Method::Get, EVENTS);
    assert_eq!(
        gets[0].path_and_query,
        "/api/v10/guilds/9/scheduled-events?with_user_count=true"
    );
    let get = discord.calls_to(Method::Get, EVENT);
    assert_eq!(
        get[0].path_and_query,
        "/api/v10/guilds/9/scheduled-events/12"
    );
    assert_eq!(discord.calls_to(Method::Delete, EVENT).len(), 1);
    let ids: Vec<_> = users.iter().map(|user| user.user_id).collect();
    assert_eq!(
        ids,
        [5, 6, 7].map(|id| UserId::new(id).unwrap()),
        "every page, in order"
    );
    let pages = discord.calls_to(Method::Get, EVENT_USERS);
    assert_eq!(
        pages[0].path_and_query,
        "/api/v10/guilds/9/scheduled-events/12/users?after=1&limit=2&with_member=true"
    );
    assert_eq!(
        pages[1].path_and_query,
        "/api/v10/guilds/9/scheduled-events/12/users?after=6&limit=2&with_member=true"
    );
}

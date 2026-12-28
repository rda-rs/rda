//! Join requests, single occurrences of events, role counts, the widget,
//! integrations, limited invites, copied and synced channels, pauses during a
//! raid, stage speakers and lobbies, against a mock Discord.

use rda_base::time::Wall;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use std::sync::Arc;
use std::time::Duration;

use rda::ext::{ChannelIdExt as _, GuildIdExt as _, LobbyIdExt as _, create_lobby, invite_users};
use rda_http::api::BulkUpdateLobbyMemberRequest;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::guild::GuildJoinRequestApplicationStatus;
use rda_model::id::{
    ChannelId, GuildId, Id, IntegrationId, LobbyId, RoleId, ScheduledEventId, UserId,
};
use rda_model::secret::Token;
use rda_model::timestamp::Timestamp;
use rda_test::mock::{MockDiscord, MockResponse};
use serde_json::{Value, json};

const GUILD_FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");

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

fn guild() -> GuildId {
    GuildId::new(9).unwrap()
}

fn ok(body: &Value) -> MockResponse {
    MockResponse::json(200, body.to_string())
}

#[tokio::test(start_paused = true)]
async fn join_requests_are_listed_approved_and_rejected() {
    const LIST: &str = "/guilds/{guild_id}/requests";
    const ONE: &str = "/guilds/{guild_id}/requests/{request_id}";
    let discord = MockDiscord::new();
    let request = json!({"id": "70", "created_at": "2026-01-01T00:00:00Z", "reviewed_at": null,
        "application_status": "SUBMITTED", "rejection_reason": null, "guild_id": "9",
        "user_id": "7", "user": null, "form_responses": null, "actioned_by_user": null});
    let page = json!({"guild_join_requests": [request], "total": 1, "limit": 5});
    discord.respond_always(Method::Get, LIST, ok(&page));
    discord.respond_always(Method::Patch, ONE, ok(&request));
    let http = client(&discord);

    guild()
        .fetch_join_requests(&http)
        .status(GuildJoinRequestApplicationStatus::Submitted)
        .limit(5)
        .after(Id::new(3).unwrap())
        .await
        .unwrap();
    let id = Id::new(70).unwrap();
    guild().approve_join_request(&http, id).await.unwrap();
    guild()
        .reject_join_request(&http, id)
        .because("Too new")
        .await
        .unwrap();
    let too_long = guild()
        .reject_join_request(&http, id)
        .because("x".repeat(161));
    assert!(too_long.await.unwrap_err().to_string().contains("160"));
    assert!(guild().fetch_join_requests(&http).limit(0).await.is_err());

    let path = &discord.calls_to(Method::Get, LIST)[0].path_and_query;
    assert_eq!(
        path,
        "/api/v10/guilds/9/requests?limit=5&status=SUBMITTED&after=3"
    );
    let decisions = discord.calls_to(Method::Patch, ONE);
    assert_eq!(decisions.len(), 2);
    assert_eq!(decisions[0].json(), json!({"action": "APPROVED"}));
    assert_eq!(
        decisions[1].json(),
        json!({"action": "REJECTED", "rejection_reason": "Too new"})
    );
}

#[tokio::test(start_paused = true)]
async fn one_occurrence_is_canceled_moved_and_restored() {
    const ALL: &str = "/guilds/{guild_id}/scheduled-events/{guild_scheduled_event_id}/exceptions";
    const ONE: &str =
        "/guilds/{guild_id}/scheduled-events/{guild_scheduled_event_id}/exceptions/{exception_id}";
    let discord = MockDiscord::new();
    let exception = json!({"event_id": "4", "event_exception_id": "44",
        "scheduled_start_time": null, "scheduled_end_time": null, "is_canceled": true});
    discord.respond_always(Method::Post, ALL, ok(&exception));
    discord.respond_always(Method::Patch, ONE, ok(&exception));
    discord.respond_always(Method::Delete, ONE, MockResponse::no_content());
    let http = client(&discord);
    let event = ScheduledEventId::new(4).unwrap();
    let at = |seconds: i64| Timestamp::from_unix_millis(seconds * 1000).unwrap();

    let change = guild()
        .edit_event_occurrence(&http, event, at(1_800_000_000))
        .cancel()
        .await
        .unwrap();
    guild()
        .edit_event_occurrence(&http, event, &change)
        .canceled(false)
        .start_time(at(1_800_003_600))
        .await
        .unwrap();
    guild()
        .restore_event_occurrence(&http, event, change.event_exception_id)
        .await
        .unwrap();
    let backwards = guild()
        .edit_event_occurrence(&http, event, &change)
        .start_time(at(20))
        .end_time(at(10));
    assert!(backwards.await.is_err());

    let made = discord.calls_to(Method::Post, ALL)[0].json();
    assert_eq!(made["is_canceled"], true);
    assert!(
        made["original_scheduled_start_time"]
            .as_str()
            .unwrap()
            .starts_with("2027-01-15T08:00:00")
    );
    let edits = discord.calls_to(Method::Patch, ONE);
    assert_eq!(edits.len(), 1);
    assert!(edits[0].path_and_query.ends_with("/exceptions/44"));
    assert_eq!(edits[0].json()["is_canceled"], false);
    assert_eq!(discord.calls_to(Method::Delete, ONE).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn role_counts_the_widget_and_integrations() {
    const COUNTS: &str = "/guilds/{guild_id}/roles/member-counts";
    const VANITY: &str = "/guilds/{guild_id}/vanity-url";
    const WIDGET: &str = "/guilds/{guild_id}/widget";
    const INTEGRATION: &str = "/guilds/{guild_id}/integrations/{integration_id}";
    let discord = MockDiscord::new();
    let settings = json!({"enabled": true, "channel_id": null});
    discord.respond_always(Method::Get, COUNTS, ok(&json!({"30": 1337, "31": 2})));
    discord.respond_always(Method::Get, VANITY, ok(&json!({"code": "abc", "uses": 12})));
    discord.respond_always(Method::Get, WIDGET, ok(&settings));
    discord.respond_always(Method::Patch, WIDGET, ok(&settings));
    discord.respond_always(Method::Delete, INTEGRATION, MockResponse::no_content());
    let http = client(&discord);

    let counts = guild().fetch_role_member_counts(&http).await.unwrap();
    assert_eq!(counts[&RoleId::new(30).unwrap()], 1337);
    assert_eq!(counts.len(), 2);
    assert_eq!(guild().fetch_vanity_url(&http).await.unwrap().uses, 12);
    assert!(guild().fetch_widget(&http).await.unwrap().enabled);
    guild()
        .edit_widget(&http)
        .enabled(true)
        .clear_channel()
        .reason("Website")
        .await
        .unwrap();
    let edit = &discord.calls_to(Method::Patch, WIDGET)[0];
    assert_eq!(edit.json(), settings);
    assert_eq!(edit.headers["x-audit-log-reason"], "Website");
    let integration = IntegrationId::new(8).unwrap();
    guild()
        .delete_integration(&http, integration)
        .reason("Unused")
        .await
        .unwrap();
    let removed = &discord.calls_to(Method::Delete, INTEGRATION)[0];
    assert_eq!(removed.path_and_query, "/api/v10/guilds/9/integrations/8");
    assert_eq!(removed.headers["x-audit-log-reason"], "Unused");
}

#[tokio::test(start_paused = true)]
async fn invites_can_be_limited_to_users() {
    const INVITES: &str = "/channels/{channel_id}/invites";
    const USERS: &str = "/invites/{code}/target-users";
    const ADD: &str = "/invites/{code}/target-users/bulk-add";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, INVITES, MockResponse::json(403, "{}"));
    discord.respond_always(
        Method::Get,
        USERS,
        MockResponse::json(200, "user_id\n7\n8\n"),
    );
    discord.respond_always(Method::Put, USERS, MockResponse::no_content());
    discord.respond_always(Method::Post, ADD, MockResponse::no_content());
    let http = client(&discord);
    let user = |id: u64| UserId::new(id).unwrap();

    let channel = ChannelId::new(5).unwrap();
    // Only the request matters here.
    let _ = channel
        .create_invite(&http)
        .only_users([user(7), user(8)])
        .role(RoleId::new(30).unwrap())
        .await;
    assert_eq!(
        discord.calls_to(Method::Post, INVITES)[0].json(),
        json!({"target_user_ids": ["7", "8"], "role_ids": ["30"]})
    );
    let too_many = channel
        .create_invite(&http)
        .only_users((1..=1001).map(user));
    assert!(too_many.await.is_err());

    let guests = invite_users(&http, "https://discord.gg/abc123");
    assert_eq!(guests.fetch().await.unwrap(), [user(7), user(8)]);
    guests.add((1..=1500).map(user)).await.unwrap();
    let batches: Vec<_> = discord
        .calls_to(Method::Post, ADD)
        .iter()
        .map(|call| call.json()["user_ids"].as_array().unwrap().len())
        .collect();
    assert_eq!(batches, [1000, 500]);
    guests.replace([user(7)]).await.unwrap();
    assert!(guests.replace([]).await.is_err());
    assert_eq!(discord.calls_to(Method::Put, USERS).len(), 1);
    assert!(invite_users(&http, "a/../b").fetch().await.is_err());
}

#[tokio::test(start_paused = true)]
async fn a_channel_is_copied_with_its_settings() {
    const CHANNEL: &str = "/channels/{channel_id}";
    const CHANNELS: &str = "/guilds/{guild_id}/channels";
    let discord = MockDiscord::new();
    let original = json!({"id": "5", "guild_id": "9", "type": 15, "name": "help", "position": 3,
        "flags": 18, "topic": "Ask here", "nsfw": false, "parent_id": "2",
        "rate_limit_per_user": 10, "last_message_id": "77",
        "default_reaction_emoji": {"emoji_id": null, "emoji_name": "✅"},
        "available_tags": [{"id": "60", "name": "Solved", "moderated": true,
            "emoji_id": null, "emoji_name": null}],
        "permission_overwrites": [{"id": "9", "type": 0, "allow": "0", "deny": "1024"}]});
    discord.respond_always(Method::Get, CHANNEL, ok(&original));
    let mut created = original.clone();
    created["id"] = json!("6");
    created["flags"] = json!(0);
    discord.respond_always(Method::Post, CHANNELS, ok(&created));
    created["flags"] = json!(16);
    discord.respond_always(Method::Patch, CHANNEL, ok(&created));
    let http = client(&discord);

    let channel = ChannelId::new(5).unwrap();
    let copied = channel
        .clone_channel(&http)
        .name("help-2")
        .reason("Second one")
        .await
        .unwrap();
    assert_eq!(copied.id.get(), 6);
    assert_eq!(copied.flags, rda_model::flags::ChannelFlags::REQUIRE_TAG);
    // Tags are required in the copy too; other flags stay behind.
    let flags = &discord.calls_to(Method::Patch, CHANNEL)[0];
    assert_eq!(flags.json(), json!({"flags": 16}));
    let copy = &discord.calls_to(Method::Post, CHANNELS)[0];
    assert_eq!(copy.headers["x-audit-log-reason"], "Second%20one");
    assert_eq!(
        copy.json(),
        json!({"name": "help-2", "type": 15, "position": 3, "topic": "Ask here", "nsfw": false,
            "parent_id": "2", "rate_limit_per_user": 10,
            "default_reaction_emoji": {"emoji_name": "✅"},
            "available_tags": [{"name": "Solved", "moderated": true}],
            "permission_overwrites": [{"id": "9", "type": 0, "allow": "0", "deny": "1024"}]})
    );

    let dm = json!({"id": "5", "type": 1, "flags": 0, "last_message_id": null,
        "recipients": []});
    discord.respond_always(Method::Get, CHANNEL, ok(&dm));
    assert!(channel.clone_channel(&http).await.is_err());
    assert_eq!(discord.calls_to(Method::Post, CHANNELS).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_channel_takes_over_the_permissions_of_its_category() {
    const CHANNEL: &str = "/channels/{channel_id}";
    let discord = MockDiscord::new();
    let channel = |id: &str, kind: u8, parent: Value, overwrites: Value| {
        ok(
            &json!({"id": id, "guild_id": "9", "type": kind, "name": "x", "position": 3,
            "flags": 0, "parent_id": parent, "permission_overwrites": overwrites}),
        )
    };
    let private = json!([{"id": "9", "type": 0, "allow": "0", "deny": "1024"}]);
    discord.respond(Method::Get, CHANNEL, channel("5", 0, json!("2"), json!([])));
    discord.respond(
        Method::Get,
        CHANNEL,
        channel("2", 4, Value::Null, private.clone()),
    );
    discord.respond(
        Method::Patch,
        CHANNEL,
        channel("5", 0, json!("2"), private.clone()),
    );
    let http = client(&discord);

    let id = ChannelId::new(5).unwrap();
    let synced = id.sync_overwrites(&http).reason("Reset").await.unwrap();
    assert_eq!(synced.id, id);
    let calls = discord.calls_to(Method::Patch, CHANNEL);
    assert_eq!(calls[0].headers["x-audit-log-reason"], "Reset");
    assert_eq!(calls[0].json(), json!({"permission_overwrites": private}));

    discord.respond(
        Method::Get,
        CHANNEL,
        channel("5", 0, Value::Null, json!([])),
    );
    assert!(id.sync_overwrites(&http).await.is_err());
    assert_eq!(discord.calls_to(Method::Patch, CHANNEL).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn invites_and_direct_messages_are_paused_for_a_time() {
    const ACTIONS: &str = "/guilds/{guild_id}/incident-actions";
    let discord = MockDiscord::new();
    let answer = json!({"invites_disabled_until": "1970-01-01T01:00:00+00:00",
        "dms_disabled_until": null});
    discord.respond_always(Method::Put, ACTIONS, ok(&answer));
    let http = client(&discord);

    let hour = Duration::from_secs(60 * 60);
    let change = || guild().edit_incident_actions(&http);
    let now = change().pause_invites(hour).resume_dms().await.unwrap();
    assert!(now.invites_disabled_until.is_some());
    let sent = discord.calls_to(Method::Put, ACTIONS)[0].json();
    assert_eq!(sent["dms_disabled_until"], Value::Null);
    assert_eq!(sent.as_object().unwrap().len(), 2);
    let until: Timestamp = serde_json::from_value(sent["invites_disabled_until"].clone()).unwrap();
    assert_eq!(until.as_unix_millis(), 3_600_000);

    // Discord ends what the body leaves out, so the other pause is kept.
    let mut server: Value = serde_json::from_str(GUILD_FIXTURE).unwrap();
    server["incidents_data"] = json!({"dms_disabled_until": "1970-01-01T02:00:00+00:00",
        "invites_disabled_until": "1970-01-01T01:00:00+00:00"});
    discord.respond_always(Method::Get, "/guilds/{guild_id}", ok(&server));
    change().resume_invites().await.unwrap();
    let sent = discord.calls_to(Method::Put, ACTIONS)[1].json();
    assert_eq!(sent["invites_disabled_until"], Value::Null);
    let until: Timestamp = serde_json::from_value(sent["dms_disabled_until"].clone()).unwrap();
    assert_eq!(until.as_unix_millis(), 7_200_000);

    assert!(change().pause_dms(hour * 25).await.is_err());
    assert!(change().pause_dms(Duration::ZERO).await.is_err());
    assert_eq!(discord.calls_to(Method::Put, ACTIONS).len(), 2);

    // Naming neither keeps both.
    change().await.unwrap();
    let sent = discord.calls_to(Method::Put, ACTIONS)[2].json();
    assert_eq!(sent.as_object().unwrap().len(), 2);
    assert!(sent["dms_disabled_until"].is_string());
    assert!(sent["invites_disabled_until"].is_string());
}

#[tokio::test(start_paused = true)]
async fn people_are_made_speakers_on_a_stage() {
    const MEMBER: &str = "/guilds/{guild_id}/voice-states/{user_id}";
    const ME: &str = "/guilds/{guild_id}/voice-states/@me";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, MEMBER, MockResponse::no_content());
    discord.respond_always(Method::Patch, ME, MockResponse::no_content());
    let http = client(&discord);

    let user = UserId::new(7).unwrap();
    guild().set_stage_speaker(&http, user, true).await.unwrap();
    let calls = discord.calls_to(Method::Patch, MEMBER);
    assert_eq!(calls[0].json(), json!({"suppress": false}));

    guild().set_my_stage_speaker(&http, false).await.unwrap();
    guild().request_to_speak(&http, true).await.unwrap();
    guild().request_to_speak(&http, false).await.unwrap();
    let mine: Vec<Value> = discord
        .calls_to(Method::Patch, ME)
        .iter()
        .map(|call| call.json())
        .collect();
    assert_eq!(mine[0], json!({"suppress": true}));
    assert!(mine[1]["request_to_speak_timestamp"].is_string());
    assert_eq!(mine[2], json!({"request_to_speak_timestamp": null}));
}

#[tokio::test(start_paused = true)]
async fn previews_regions_and_sticker_packs_are_fetched() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        "/guilds/{guild_id}/preview",
        ok(
            &json!({"id": "9", "name": "Club", "icon": null, "splash": null,
            "discovery_splash": null, "home_header": null, "emojis": [], "features": [],
            "approximate_member_count": 60, "approximate_presence_count": 20,
            "description": null, "stickers": []}),
        ),
    );
    discord.respond(
        Method::Get,
        "/guilds/{guild_id}/regions",
        ok(
            &json!([{"id": "rotterdam", "name": "Rotterdam", "optimal": true,
            "deprecated": false, "custom": false}]),
        ),
    );
    discord.respond(
        Method::Get,
        "/sticker-packs",
        ok(
            &json!({"sticker_packs": [{"id": "1", "stickers": [], "name": "Wumpus",
            "sku_id": "2", "cover_sticker_id": null, "description": null,
            "banner_asset_id": null}]}),
        ),
    );
    let http = client(&discord);
    let preview = guild().fetch_preview(&http).await.unwrap();
    assert_eq!(preview.approximate_member_count, 60);
    let regions = guild().fetch_voice_regions(&http).await.unwrap();
    assert!(regions[0].optimal);
    let packs = rda::ext::fetch_sticker_packs(&http).await.unwrap();
    assert_eq!(packs[0].name.as_str(), "Wumpus");
}

#[tokio::test(start_paused = true)]
async fn lobbies_are_made_filled_and_deleted() {
    const LOBBY: &str = "/lobbies/{lobby_id}";
    const BULK: &str = "/lobbies/{lobby_id}/members/bulk";
    let discord = MockDiscord::new();
    let lobby = json!({"id": "80", "application_id": "3", "metadata": {"map": "desert"},
        "members": [], "flags": 0});
    discord.respond_always(Method::Post, "/lobbies", ok(&lobby));
    discord.respond_always(Method::Patch, LOBBY, ok(&lobby));
    discord.respond_always(Method::Delete, LOBBY, MockResponse::no_content());
    discord.respond_always(
        Method::Post,
        BULK,
        ok(&json!([{"id": "7", "metadata": null, "flags": 0}])),
    );
    let http = client(&discord);
    let user = |id: u64| UserId::new(id).unwrap();

    let made = create_lobby(&http)
        .member(user(7))
        .metadata("map", "desert")
        .idle_timeout(Duration::from_secs(60))
        .await
        .unwrap();
    assert_eq!(made.id, LobbyId::new(80).unwrap());
    assert_eq!(
        discord.calls_to(Method::Post, "/lobbies")[0].json(),
        json!({"members": [{"id": "7"}], "metadata": {"map": "desert"},
            "idle_timeout_seconds": 60})
    );
    made.id
        .edit_lobby(&http)
        .metadata("map", "ice")
        .await
        .unwrap();
    assert_eq!(
        discord.calls_to(Method::Patch, LOBBY)[0].json(),
        json!({"metadata": {"map": "ice"}})
    );
    let members = (1..=30).map(|id| BulkUpdateLobbyMemberRequest::new(user(id).cast()));
    let saved = made.id.update_lobby_members(&http, members).await.unwrap();
    assert_eq!(saved.len(), 2, "one from each of the two answers");
    let sizes: Vec<_> = discord
        .calls_to(Method::Post, BULK)
        .iter()
        .map(|call| call.json().as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [25, 5]);
    made.id.delete_lobby(&http).await.unwrap();

    let crowd = (1..=26).fold(create_lobby(&http), |lobby, id| lobby.member(user(id)));
    assert!(crowd.await.is_err());
    let forever = create_lobby(&http).idle_timeout(Duration::from_secs(604_801));
    assert!(forever.await.is_err());
    let wordy = create_lobby(&http).metadata("a", "x".repeat(1000));
    assert!(wordy.await.is_err());
    assert_eq!(discord.calls_to(Method::Post, "/lobbies").len(), 1);
}

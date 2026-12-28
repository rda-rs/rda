//! Guild feature helpers of `rda::ext` (scheduled events, auto
//! moderation, stage instances, soundboard, onboarding and the welcome
//! screen) against a mock Discord.

use std::sync::Arc;
use std::time::Duration;

use rda::ext::{
    AutoModAction, AutoModTrigger, ChannelIdExt as _, EventLocation, GuildIdExt as _, PromptDraft,
    PromptOptionDraft, WelcomeChannel,
};
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::automod::AutomodKeywordPresetType;
use rda_model::guild::GuildOnboardingMode;
use rda_model::id::{
    AutoModerationRuleId, ChannelId, EmojiId, GuildId, RoleId, ScheduledEventId, SoundboardSoundId,
    UserId,
};
use rda_model::secret::Token;
use rda_model::timestamp::Timestamp;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockCall, MockDiscord, MockResponse};
use serde_json::json;

const EVENTS: &str = "/guilds/{guild_id}/scheduled-events";
const EVENT: &str = "/guilds/{guild_id}/scheduled-events/{guild_scheduled_event_id}";
const EVENT_USERS: &str = "/guilds/{guild_id}/scheduled-events/{guild_scheduled_event_id}/users";
const RULES: &str = "/guilds/{guild_id}/auto-moderation/rules";
const RULE: &str = "/guilds/{guild_id}/auto-moderation/rules/{rule_id}";
const STAGES: &str = "/stage-instances";
const STAGE: &str = "/stage-instances/{channel_id}";
const SOUNDS: &str = "/guilds/{guild_id}/soundboard-sounds";
const SOUND: &str = "/guilds/{guild_id}/soundboard-sounds/{sound_id}";
const DEFAULT_SOUNDS: &str = "/soundboard-default-sounds";
const SEND_SOUND: &str = "/channels/{channel_id}/send-soundboard-sound";
const ONBOARDING: &str = "/guilds/{guild_id}/onboarding";
const WELCOME_SCREEN: &str = "/guilds/{guild_id}/welcome-screen";
/// The first bytes of an MP3 file with an ID3 tag.
const MP3: &[u8] = b"ID3\x04";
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
        .end_time(end)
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
        .end_time(end)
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
            .end_time(start)
            .await
            .unwrap_err(),
        guild
            .create_scheduled_event(&http, "Meetup", start, EventLocation::external(""))
            .end_time(start)
            .await
            .unwrap_err(),
        guild
            .create_scheduled_event(&http, "Meetup", start, place())
            .end_time(start)
            .description("x".repeat(1001))
            .await
            .unwrap_err(),
        guild
            .create_scheduled_event(&http, "Meetup", start, place())
            .end_time(start)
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
async fn recurrence_rules_are_checked_against_what_discord_accepts() {
    use rda_http::api::{ByNWeekday, RecurrenceRule};
    use rda_model::scheduled_event::{
        RecurrenceRuleFrequency as Frequency, RecurrenceRuleMonth as Month,
        RecurrenceRuleWeekday as Day,
    };

    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, EVENTS, MockResponse::json(200, event_json()));
    discord.respond_always(Method::Patch, EVENT, MockResponse::json(200, event_json()));
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let event = ScheduledEventId::new(12).unwrap();
    let start = time("2027-01-01T18:00:00Z");
    let rule = |frequency| RecurrenceRule::new(frequency, 1, start);
    let every = |interval, frequency| RecurrenceRule::new(frequency, interval, start);
    let create = |rule: RecurrenceRule| {
        guild
            .create_scheduled_event(&http, "Meetup", start, EventLocation::external("Hall"))
            .end_time(start)
            .recurrence(rule)
    };

    let accepted = [
        rule(Frequency::Daily).by_weekday([Day::Sunday, Day::Monday]),
        rule(Frequency::Daily).by_weekday([
            Day::Sunday,
            Day::Monday,
            Day::Tuesday,
            Day::Wednesday,
            Day::Thursday,
        ]),
        every(2, Frequency::Weekly).by_weekday([Day::Wednesday]),
        rule(Frequency::Monthly).by_n_weekday([ByNWeekday::new(Day::Wednesday, 4)]),
        rule(Frequency::Yearly)
            .by_month([Month::July])
            .by_month_day([24]),
        rule(Frequency::Daily),
    ];
    for rule in accepted {
        create(rule).await.unwrap();
    }
    let refused = [
        rule(Frequency::Daily).count(3),
        rule(Frequency::Weekly).by_year_day([5]),
        rule(Frequency::Daily).by_weekday([Day::Monday, Day::Wednesday]),
        rule(Frequency::Weekly).by_weekday([Day::Monday, Day::Friday]),
        rule(Frequency::Monthly).by_weekday([Day::Monday]),
        rule(Frequency::Monthly).by_n_weekday([ByNWeekday::new(Day::Monday, 6)]),
        rule(Frequency::Weekly).by_n_weekday([ByNWeekday::new(Day::Monday, 1)]),
        rule(Frequency::Yearly).by_month([Month::July]),
        rule(Frequency::Monthly)
            .by_month([Month::July])
            .by_month_day([24]),
        rule(Frequency::Weekly)
            .by_weekday([Day::Monday])
            .by_n_weekday([ByNWeekday::new(Day::Monday, 1)]),
        every(2, Frequency::Daily),
        every(3, Frequency::Weekly),
    ];
    for rule in refused {
        let error = create(rule).await.unwrap_err();
        assert!(error.is_user(), "{error}");
    }
    let edit = guild
        .edit_scheduled_event(&http, event)
        .recurrence(rule(Frequency::Weekly).by_weekday([]))
        .await
        .unwrap_err();
    assert!(edit.is_user(), "{edit}");
    guild
        .edit_scheduled_event(&http, event)
        .recurrence(rule(Frequency::Weekly).by_weekday([Day::Friday]))
        .await
        .unwrap();

    assert_eq!(discord.calls_to(Method::Post, EVENTS).len(), 6);
    let edits = discord.calls_to(Method::Patch, EVENT);
    assert_eq!(edits.len(), 1);
    assert_eq!(
        body(&edits[0])["recurrence_rule"],
        json!({
            "by_weekday": [4],
            "frequency": 2,
            "interval": 1,
            "start": "2027-01-01T18:00:00.000+00:00"
        })
    );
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

fn rule_json() -> String {
    json!({
        "id": "30", "guild_id": "9", "name": "No invites", "creator_id": "1",
        "event_type": 1, "trigger_type": 1,
        "trigger_metadata": {"keyword_filter": ["discord.gg/*"], "regex_patterns": [],
            "allow_list": []},
        "actions": [{"type": 1, "metadata": {}}],
        "enabled": true, "exempt_roles": [], "exempt_channels": []
    })
    .to_string()
}

#[tokio::test(start_paused = true)]
async fn automod_rules_are_created_for_each_trigger() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, RULES, MockResponse::json(200, rule_json()));
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let log = ChannelId::new(40).unwrap();
    let (staff, bots) = (RoleId::new(5).unwrap(), RoleId::new(6).unwrap());

    guild
        .create_automod_rule(
            &http,
            "No invites",
            AutoModTrigger::keywords(["discord.gg/*"])
                .regex([r"(?i)free\s+nitro"])
                .allow(["discord.gg/rda"]),
        )
        .action(AutoModAction::block_with("No invites, please."))
        .action(AutoModAction::alert(log))
        .action(AutoModAction::timeout(Duration::from_secs(600)))
        .enabled(true)
        .exempt_roles([staff, bots, staff])
        .exempt_channels([log])
        .reason("Invite spam")
        .await
        .unwrap();
    guild
        .create_automod_rule(&http, "Spam", AutoModTrigger::spam())
        .action(AutoModAction::block())
        .await
        .unwrap();
    guild
        .create_automod_rule(
            &http,
            "Words",
            AutoModTrigger::presets([
                AutomodKeywordPresetType::Slurs,
                AutomodKeywordPresetType::Profanity,
                AutomodKeywordPresetType::Slurs,
            ])
            .allow(["darn"]),
        )
        .action(AutoModAction::block())
        .await
        .unwrap();
    guild
        .create_automod_rule(
            &http,
            "Mentions",
            AutoModTrigger::mention_spam(10).raid_protection(true),
        )
        .action(AutoModAction::block())
        .await
        .unwrap();

    let posts = discord.calls_to(Method::Post, RULES);
    assert_eq!(
        body(&posts[0]),
        json!({
            "name": "No invites", "event_type": 1, "trigger_type": 1,
            "trigger_metadata": {"keyword_filter": ["discord.gg/*"],
                "regex_patterns": [r"(?i)free\s+nitro"], "allow_list": ["discord.gg/rda"]},
            "actions": [
                {"type": 1, "metadata": {"custom_message": "No invites, please."}},
                {"type": 2, "metadata": {"channel_id": "40"}},
                {"type": 3, "metadata": {"duration_seconds": 600}}
            ],
            "enabled": true, "exempt_roles": ["5", "6"], "exempt_channels": ["40"]
        })
    );
    assert_eq!(posts[0].headers["x-audit-log-reason"], "Invite%20spam");
    assert_eq!(
        body(&posts[1]),
        json!({
            "name": "Spam", "event_type": 1, "trigger_type": 3,
            "actions": [{"type": 1, "metadata": {}}]
        })
    );
    assert_eq!(
        body(&posts[2])["trigger_metadata"],
        json!({"presets": [3, 1], "allow_list": ["darn"]})
    );
    assert_eq!(body(&posts[2])["trigger_type"], 4);
    assert_eq!(
        body(&posts[3])["trigger_metadata"],
        json!({"mention_total_limit": 10, "mention_raid_protection_enabled": true})
    );
    assert_eq!(body(&posts[3])["trigger_type"], 5);
}

#[tokio::test(start_paused = true)]
async fn member_profile_rules_check_profiles_and_block_interactions() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, RULES, MockResponse::json(200, rule_json()));
    discord.respond_always(Method::Patch, RULE, MockResponse::json(200, rule_json()));
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let log = ChannelId::new(40).unwrap();
    let rule = AutoModerationRuleId::new(30).unwrap();

    guild
        .create_automod_rule(
            &http,
            "Profiles",
            AutoModTrigger::member_profile(["*discord.gg*"])
                .regex([r"free\s+nitro"])
                .allow(["discord.gg/rda"]),
        )
        .action(AutoModAction::block_interactions())
        .action(AutoModAction::alert(log))
        .await
        .unwrap();
    guild
        .edit_automod_rule(&http, rule)
        .trigger(AutoModTrigger::member_profile(["spam*"]))
        .await
        .unwrap();
    let timeout = guild
        .create_automod_rule(&http, "Profiles", AutoModTrigger::member_profile(["a"]))
        .action(AutoModAction::timeout(Duration::from_secs(60)))
        .await
        .unwrap_err();
    let allow = guild
        .create_automod_rule(
            &http,
            "Profiles",
            AutoModTrigger::member_profile(["a"]).allow(vec!["b"; 101]),
        )
        .action(AutoModAction::block_interactions())
        .await
        .unwrap_err();

    assert!(timeout.is_user(), "{timeout}");
    assert!(allow.is_user(), "{allow}");
    let posts = discord.calls_to(Method::Post, RULES);
    assert_eq!(posts.len(), 1);
    assert_eq!(
        body(&posts[0]),
        json!({
            "name": "Profiles", "event_type": 2, "trigger_type": 6,
            "trigger_metadata": {"keyword_filter": ["*discord.gg*"],
                "regex_patterns": [r"free\s+nitro"], "allow_list": ["discord.gg/rda"]},
            "actions": [{"type": 4}, {"type": 2, "metadata": {"channel_id": "40"}}]
        })
    );
    assert_eq!(
        body(&discord.calls_to(Method::Patch, RULE)[0]),
        json!({"trigger_metadata": {"keyword_filter": ["spam*"]}})
    );
}

#[tokio::test(start_paused = true)]
async fn automod_rules_are_listed_edited_and_deleted() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        RULES,
        MockResponse::json(200, format!("[{}]", rule_json())),
    );
    discord.respond(Method::Get, RULE, MockResponse::json(200, rule_json()));
    discord.respond_always(Method::Patch, RULE, MockResponse::json(200, rule_json()));
    discord.respond(Method::Delete, RULE, MockResponse::no_content());
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let rule = AutoModerationRuleId::new(30).unwrap();

    let listed = guild.fetch_automod_rules(&http).await.unwrap();
    guild.fetch_automod_rule(&http, rule).await.unwrap();
    guild
        .edit_automod_rule(&http, rule)
        .name("Invites")
        .trigger(AutoModTrigger::keywords(["discord.gg/*", "dsc.gg/*"]))
        .actions([AutoModAction::block()])
        .exempt_roles([])
        .reason("Wider")
        .await
        .unwrap();
    guild
        .edit_automod_rule(&http, rule)
        .enabled(false)
        .await
        .unwrap();
    guild
        .delete_automod_rule(&http, rule)
        .reason("Unused")
        .await
        .unwrap();

    assert_eq!(listed.len(), 1);
    let edits = discord.calls_to(Method::Patch, RULE);
    assert_eq!(
        edits[0].path_and_query,
        "/api/v10/guilds/9/auto-moderation/rules/30"
    );
    assert_eq!(
        body(&edits[0]),
        json!({
            "name": "Invites",
            "trigger_metadata": {"keyword_filter": ["discord.gg/*", "dsc.gg/*"]},
            "actions": [{"type": 1, "metadata": {}}], "exempt_roles": []
        })
    );
    assert_eq!(edits[0].headers["x-audit-log-reason"], "Wider");
    assert_eq!(body(&edits[1]), json!({"enabled": false}));
    let deletes = discord.calls_to(Method::Delete, RULE);
    assert_eq!(deletes[0].headers["x-audit-log-reason"], "Unused");
}

#[tokio::test(start_paused = true)]
async fn bad_automod_rules_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let rule = AutoModerationRuleId::new(30).unwrap();
    let block = AutoModAction::block;
    let create = |name: &str, trigger: AutoModTrigger| {
        guild.create_automod_rule(&http, name.to_owned(), trigger)
    };

    let errors = [
        // No action.
        create("Rule", AutoModTrigger::spam()).await.unwrap_err(),
        create("", AutoModTrigger::spam())
            .action(block())
            .await
            .unwrap_err(),
        create("Rule", AutoModTrigger::spam())
            .action(AutoModAction::timeout(Duration::from_secs(60)))
            .await
            .unwrap_err(),
        create("Rule", AutoModTrigger::keywords(["a"]))
            .action(AutoModAction::timeout(Duration::from_secs(2_419_201)))
            .await
            .unwrap_err(),
        create("Rule", AutoModTrigger::keywords(["x".repeat(61)]))
            .action(block())
            .await
            .unwrap_err(),
        create("Rule", AutoModTrigger::keywords(["a"]).regex(vec!["b"; 11]))
            .action(block())
            .await
            .unwrap_err(),
        create(
            "Rule",
            AutoModTrigger::keywords(["a"]).regex(["b".repeat(261)]),
        )
        .action(block())
        .await
        .unwrap_err(),
        create("Rule", AutoModTrigger::member_profile(["a"]).regex([""]))
            .action(block())
            .await
            .unwrap_err(),
        create("Rule", AutoModTrigger::spam().regex(["a"]))
            .action(block())
            .await
            .unwrap_err(),
        create("Rule", AutoModTrigger::mention_spam(51))
            .action(block())
            .await
            .unwrap_err(),
        create("Rule", AutoModTrigger::keywords(["a"]))
            .action(AutoModAction::block_with("x".repeat(151)))
            .await
            .unwrap_err(),
        create("Rule", AutoModTrigger::keywords(["a"]))
            .action(block())
            .action(block())
            .action(block())
            .action(block())
            .action(block())
            .action(block())
            .await
            .unwrap_err(),
        create("Rule", AutoModTrigger::keywords(["a"]))
            .action(block())
            .exempt_roles((1..=21).map(|id| RoleId::new(id).unwrap()))
            .await
            .unwrap_err(),
        guild
            .edit_automod_rule(&http, rule)
            .actions([])
            .await
            .unwrap_err(),
    ];
    for error in errors {
        assert!(error.is_user(), "{error}");
    }
    assert!(discord.calls().is_empty());
}

fn stage_json() -> String {
    json!({
        "id": "50", "guild_id": "9", "channel_id": "20", "topic": "Weekly Q&A",
        "privacy_level": 2, "discoverable_disabled": true, "guild_scheduled_event_id": "12"
    })
    .to_string()
}

#[tokio::test(start_paused = true)]
async fn stage_instances_are_started_changed_and_ended() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, STAGES, MockResponse::json(200, stage_json()));
    discord.respond(Method::Get, STAGE, MockResponse::json(200, stage_json()));
    discord.respond(Method::Patch, STAGE, MockResponse::json(200, stage_json()));
    discord.respond(Method::Delete, STAGE, MockResponse::no_content());
    let http = client(&discord);
    let stage = ChannelId::new(20).unwrap();

    let started = stage
        .create_stage_instance(&http, "Weekly Q&A")
        .notify_everyone()
        .scheduled_event(ScheduledEventId::new(12).unwrap())
        .reason("Weekly")
        .await
        .unwrap();
    stage.create_stage_instance(&http, "Plain").await.unwrap();
    stage.fetch_stage_instance(&http).await.unwrap();
    stage
        .edit_stage_instance(&http)
        .topic("Open questions")
        .reason("Next part")
        .await
        .unwrap();
    stage
        .delete_stage_instance(&http)
        .reason("Done")
        .await
        .unwrap();

    assert_eq!(&*started.topic, "Weekly Q&A");
    let posts = discord.calls_to(Method::Post, STAGES);
    assert_eq!(
        body(&posts[0]),
        json!({
            "channel_id": "20", "topic": "Weekly Q&A", "send_start_notification": true,
            "guild_scheduled_event_id": "12"
        })
    );
    assert_eq!(posts[0].headers["x-audit-log-reason"], "Weekly");
    assert_eq!(
        body(&posts[1]),
        json!({"channel_id": "20", "topic": "Plain"})
    );
    let edits = discord.calls_to(Method::Patch, STAGE);
    assert_eq!(edits[0].path_and_query, "/api/v10/stage-instances/20");
    assert_eq!(body(&edits[0]), json!({"topic": "Open questions"}));
    assert_eq!(edits[0].headers["x-audit-log-reason"], "Next%20part");
    let deletes = discord.calls_to(Method::Delete, STAGE);
    assert_eq!(deletes[0].headers["x-audit-log-reason"], "Done");
}

#[tokio::test(start_paused = true)]
async fn bad_stage_topics_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let stage = ChannelId::new(20).unwrap();

    for error in [
        stage.create_stage_instance(&http, "").await.unwrap_err(),
        stage
            .create_stage_instance(&http, "x".repeat(121))
            .await
            .unwrap_err(),
        stage
            .edit_stage_instance(&http)
            .topic("")
            .await
            .unwrap_err(),
    ] {
        assert!(error.is_user(), "{error}");
    }
    assert!(discord.calls().is_empty());
}

fn sound_json() -> String {
    json!({
        "name": "fanfare", "sound_id": "60", "volume": 0.8, "emoji_id": null,
        "emoji_name": "🎺", "guild_id": "9", "available": true
    })
    .to_string()
}

#[tokio::test(start_paused = true)]
async fn soundboard_sounds_are_listed_created_edited_and_deleted() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        SOUNDS,
        MockResponse::json(200, format!(r#"{{"items": [{}]}}"#, sound_json())),
    );
    discord.respond(
        Method::Get,
        DEFAULT_SOUNDS,
        MockResponse::json(200, format!("[{}]", sound_json())),
    );
    discord.respond(Method::Get, SOUND, MockResponse::json(200, sound_json()));
    discord.respond_always(Method::Post, SOUNDS, MockResponse::json(200, sound_json()));
    discord.respond_always(Method::Patch, SOUND, MockResponse::json(200, sound_json()));
    discord.respond(Method::Delete, SOUND, MockResponse::no_content());
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let sound = SoundboardSoundId::new(60).unwrap();

    let listed = guild.fetch_soundboard_sounds(&http).await.unwrap();
    let defaults = rda::ext::default_soundboard_sounds(&http).await.unwrap();
    guild.fetch_soundboard_sound(&http, sound).await.unwrap();
    guild
        .create_soundboard_sound(&http, "fanfare", MP3)
        .volume(0.8)
        .emoji("🎺")
        .reason("Celebrations")
        .await
        .unwrap();
    guild
        .create_soundboard_sound(&http, "horn", MP3)
        .emoji(EmojiId::new(7).unwrap())
        .await
        .unwrap();
    guild
        .edit_soundboard_sound(&http, sound)
        .name("trumpet")
        .volume(0.5)
        .emoji(EmojiId::new(7).unwrap())
        .reason("Quieter")
        .await
        .unwrap();
    guild
        .edit_soundboard_sound(&http, sound)
        .emoji("🎺")
        .clear_emoji()
        .await
        .unwrap();
    guild
        .delete_soundboard_sound(&http, sound)
        .reason("Unused")
        .await
        .unwrap();

    guild
        .create_soundboard_sound(&http, "written", MP3)
        .emoji("<:horn:392938283556143104>")
        .await
        .unwrap();
    guild
        .edit_soundboard_sound(&http, sound)
        .emoji("<a:horn:392938283556143104>")
        .await
        .unwrap();

    assert_eq!(listed[0].sound_id, sound);
    assert_eq!(defaults.len(), 1);
    let posts = discord.calls_to(Method::Post, SOUNDS);
    assert_eq!(
        body(&posts[0]),
        json!({
            "name": "fanfare", "sound": "data:audio/mpeg;base64,SUQzBA==", "volume": 0.8,
            "emoji_name": "🎺"
        })
    );
    assert_eq!(posts[0].headers["x-audit-log-reason"], "Celebrations");
    assert_eq!(body(&posts[1])["emoji_id"], "7");
    assert_eq!(body(&posts[2])["emoji_id"], "392938283556143104");
    let edits = discord.calls_to(Method::Patch, SOUND);
    assert_eq!(
        edits[0].path_and_query,
        "/api/v10/guilds/9/soundboard-sounds/60"
    );
    assert_eq!(
        body(&edits[0]),
        json!({"name": "trumpet", "volume": 0.5, "emoji_id": "7", "emoji_name": null})
    );
    assert_eq!(edits[0].headers["x-audit-log-reason"], "Quieter");
    assert_eq!(
        body(&edits[1]),
        json!({"emoji_id": null, "emoji_name": null})
    );
    assert_eq!(
        body(&edits[2]),
        json!({"emoji_id": "392938283556143104", "emoji_name": null})
    );
    let deletes = discord.calls_to(Method::Delete, SOUND);
    assert_eq!(deletes[0].headers["x-audit-log-reason"], "Unused");
}

#[tokio::test(start_paused = true)]
async fn soundboard_sounds_are_played_in_a_voice_channel() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, SEND_SOUND, MockResponse::no_content());
    let http = client(&discord);
    let voice = ChannelId::new(21).unwrap();
    let sound = SoundboardSoundId::new(60).unwrap();

    voice.send_soundboard_sound(&http, sound).await.unwrap();
    voice
        .send_soundboard_sound(&http, sound)
        .from_guild(GuildId::new(10).unwrap())
        .await
        .unwrap();

    let sends = discord.calls_to(Method::Post, SEND_SOUND);
    assert_eq!(
        sends[0].path_and_query,
        "/api/v10/channels/21/send-soundboard-sound"
    );
    assert_eq!(body(&sends[0]), json!({"sound_id": "60"}));
    assert_eq!(
        body(&sends[1]),
        json!({"sound_id": "60", "source_guild_id": "10"})
    );
}

#[tokio::test(start_paused = true)]
async fn bad_soundboard_sounds_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let sound = SoundboardSoundId::new(60).unwrap();
    let too_large = [MP3, &[0; 512 * 1024]].concat();

    for error in [
        guild
            .create_soundboard_sound(&http, "a", MP3)
            .await
            .unwrap_err(),
        guild
            .create_soundboard_sound(&http, "fanfare", b"RIFF\0\0\0\0WAVE".to_vec())
            .await
            .unwrap_err(),
        guild
            .create_soundboard_sound(&http, "fanfare", too_large)
            .await
            .unwrap_err(),
        guild
            .create_soundboard_sound(&http, "fanfare", MP3)
            .volume(1.5)
            .await
            .unwrap_err(),
        guild
            .edit_soundboard_sound(&http, sound)
            .volume(f64::NAN)
            .await
            .unwrap_err(),
        guild
            .edit_soundboard_sound(&http, sound)
            .name("x".repeat(33))
            .await
            .unwrap_err(),
    ] {
        assert!(error.is_user(), "{error}");
    }
    assert!(discord.calls().is_empty());
}

fn onboarding_json() -> String {
    json!({
        "guild_id": "9", "default_channel_ids": ["70"], "enabled": true, "mode": 0,
        "prompts": [{
            "id": "80", "type": 0, "title": "Pick a team", "single_select": true,
            "required": false, "in_onboarding": true,
            "options": [{
                "id": "81", "title": "Red", "description": null, "channel_ids": ["71"],
                "role_ids": ["5"], "emoji": {"id": "7", "name": "red", "animated": false}
            }]
        }]
    })
    .to_string()
}

#[tokio::test(start_paused = true)]
async fn onboarding_is_fetched_and_replaced_keeping_existing_prompts() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        ONBOARDING,
        MockResponse::json(200, onboarding_json()),
    );
    discord.respond_always(
        Method::Put,
        ONBOARDING,
        MockResponse::json(200, onboarding_json()),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let (gaming, news) = (ChannelId::new(72).unwrap(), ChannelId::new(73).unwrap());

    let current = guild.fetch_onboarding(&http).await.unwrap();
    let mut prompts: Vec<PromptDraft> = current.prompts.iter().map(PromptDraft::from).collect();
    prompts.push(
        PromptDraft::new("What do you play?")
            .dropdown()
            .required(true)
            .option(
                PromptOptionDraft::new("Games")
                    .description("Every game channel")
                    .emoji("🎮")
                    .channels([gaming, gaming])
                    .roles([RoleId::new(6).unwrap()]),
            )
            .option(PromptOptionDraft::new("Music").emoji("<a:notes:392938283556143104>")),
    );
    guild
        .edit_onboarding(&http)
        .prompts(prompts)
        .default_channels([news])
        .mode(GuildOnboardingMode::OnboardingAdvanced)
        .enabled(true)
        .reason("New prompt")
        .await
        .unwrap();

    let puts = discord.calls_to(Method::Put, ONBOARDING);
    assert_eq!(puts[0].path_and_query, "/api/v10/guilds/9/onboarding");
    assert_eq!(
        body(&puts[0]),
        json!({
            "prompts": [
                {
                    "id": "80", "title": "Pick a team", "type": 0, "single_select": true,
                    "required": false, "in_onboarding": true,
                    "options": [{
                        "id": "81", "title": "Red", "channel_ids": ["71"], "role_ids": ["5"],
                        "emoji_id": "7", "emoji_name": "red", "emoji_animated": false
                    }]
                },
                {
                    "id": "2", "title": "What do you play?", "type": 1, "required": true,
                    "options": [{
                        "title": "Games", "description": "Every game channel",
                        "channel_ids": ["72"], "role_ids": ["6"], "emoji_name": "🎮"
                    }, {
                        "title": "Music", "channel_ids": [], "role_ids": [], "emoji_id": "392938283556143104", "emoji_name": "notes",
                        "emoji_animated": true
                    }]
                }
            ],
            "default_channel_ids": ["73"], "enabled": true, "mode": 1
        })
    );
    assert_eq!(puts[0].headers["x-audit-log-reason"], "New%20prompt");
}

#[tokio::test(start_paused = true)]
async fn the_welcome_screen_is_fetched_and_edited() {
    let discord = MockDiscord::new();
    let screen = json!({
        "description": "A place for Rust bots",
        "welcome_channels": [{"channel_id": "70", "description": "Read the rules",
            "emoji_id": null, "emoji_name": "📜"}]
    })
    .to_string();
    discord.respond(
        Method::Get,
        WELCOME_SCREEN,
        MockResponse::json(200, screen.clone()),
    );
    discord.respond_always(
        Method::Patch,
        WELCOME_SCREEN,
        MockResponse::json(200, screen),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let rules = ChannelId::new(70).unwrap();

    let fetched = guild.fetch_welcome_screen(&http).await.unwrap();
    guild
        .edit_welcome_screen(&http)
        .enabled(true)
        .description("A place for Rust bots")
        .channels([
            WelcomeChannel::new(rules, "Read the rules").emoji("📜"),
            WelcomeChannel::new(ChannelId::new(71).unwrap(), "Say hello")
                .emoji((EmojiId::new(7).unwrap(), "wave")),
            WelcomeChannel::new(ChannelId::new(72).unwrap(), "Play")
                .emoji("<:dice:392938283556143104>"),
        ])
        .reason("Welcome")
        .await
        .unwrap();
    guild
        .edit_welcome_screen(&http)
        .clear_description()
        .await
        .unwrap();

    assert_eq!(fetched.welcome_channels.len(), 1);
    let edits = discord.calls_to(Method::Patch, WELCOME_SCREEN);
    assert_eq!(
        body(&edits[0]),
        json!({
            "description": "A place for Rust bots", "enabled": true,
            "welcome_channels": [
                {"channel_id": "70", "description": "Read the rules", "emoji_name": "📜"},
                {"channel_id": "71", "description": "Say hello", "emoji_id": "7",
                    "emoji_name": "wave"},
                {"channel_id": "72", "description": "Play", "emoji_id": "392938283556143104",
                    "emoji_name": "dice"}
            ]
        })
    );
    assert_eq!(edits[0].headers["x-audit-log-reason"], "Welcome");
    assert_eq!(body(&edits[1]), json!({"description": null}));
}

#[tokio::test(start_paused = true)]
async fn bad_onboarding_and_welcome_screens_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let channel = ChannelId::new(70).unwrap();
    let option = || PromptOptionDraft::new("Red");

    for error in [
        guild
            .edit_onboarding(&http)
            .prompts([PromptDraft::new("No options")])
            .await
            .unwrap_err(),
        guild
            .edit_onboarding(&http)
            .prompts([PromptDraft::new("").option(option())])
            .await
            .unwrap_err(),
        guild
            .edit_onboarding(&http)
            .prompts([PromptDraft::new("Team").option(PromptOptionDraft::new("x".repeat(51)))])
            .await
            .unwrap_err(),
        guild
            .edit_onboarding(&http)
            .prompts((0..16).map(|_| PromptDraft::new("Team").option(option())))
            .await
            .unwrap_err(),
        guild
            .edit_welcome_screen(&http)
            .description("x".repeat(141))
            .await
            .unwrap_err(),
        guild
            .edit_welcome_screen(&http)
            .channels((0..6).map(|_| WelcomeChannel::new(channel, "Rules")))
            .await
            .unwrap_err(),
        guild
            .edit_welcome_screen(&http)
            .channels([WelcomeChannel::new(channel, "")])
            .await
            .unwrap_err(),
    ] {
        assert!(error.is_user(), "{error}");
    }
    assert!(discord.calls().is_empty());
}

#[tokio::test]
async fn guild_templates_send_what_was_set() {
    const TEMPLATES: &str = "/guilds/{guild_id}/templates";
    const TEMPLATE: &str = "/guilds/{guild_id}/templates/{code}";
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let template = json!({
        "code": "hgM48av5Q69A", "name": "Study group", "description": null,
        "usage_count": 3, "creator_id": "5", "creator": null,
        "created_at": "2027-01-01T18:00:00+00:00",
        "updated_at": "2027-01-01T18:00:00+00:00", "source_guild_id": "9",
        "serialized_source_guild": {
            "name": "Course", "description": null, "region": null,
            "verification_level": 0, "default_message_notifications": 0,
            "explicit_content_filter": 0, "preferred_locale": "en-US",
            "afk_timeout": 300, "roles": [], "channels": [],
            "afk_channel_id": null, "system_channel_id": 2,
            "system_channel_flags": 0, "icon_hash": null
        },
        "is_dirty": true
    });
    let one = || MockResponse::json(200, template.to_string());
    discord.respond(
        Method::Get,
        TEMPLATES,
        MockResponse::json(200, format!("[{template}]")),
    );
    discord.respond(Method::Get, "/guilds/templates/{code}", one());
    discord.respond(Method::Post, TEMPLATES, one());
    discord.respond_always(Method::Patch, TEMPLATE, one());
    discord.respond(Method::Put, TEMPLATE, one());
    discord.respond(Method::Delete, TEMPLATE, one());
    let link = "https://discord.new/hgM48av5Q69A";

    assert_eq!(
        guild.fetch_templates(&http).await.unwrap()[0].usage_count,
        3
    );
    let found = rda::ext::fetch_template(&http, link).await.unwrap();
    assert_eq!(found.is_dirty, Some(true));
    guild
        .create_template(&http, "Study group")
        .description("For a course")
        .await
        .unwrap();
    guild
        .edit_template(&http, link)
        .name("Course")
        .await
        .unwrap();
    guild
        .edit_template(&http, link)
        .description("")
        .await
        .unwrap();
    guild.sync_template(&http, link).await.unwrap();
    guild.delete_template(&http, link).await.unwrap();

    let calls = discord.calls();
    assert_eq!(
        body(&calls[2]),
        json!({"name": "Study group", "description": "For a course"})
    );
    assert_eq!(body(&calls[3]), json!({"name": "Course"}));
    assert_eq!(body(&calls[4]), json!({"description": null}));
    assert!(calls[5].path_and_query.ends_with("/templates/hgM48av5Q69A"));
    assert_eq!(calls.len(), 7);

    // Refused before anything is sent.
    for error in [
        guild.create_template(&http, "").await.unwrap_err(),
        guild
            .create_template(&http, "Course")
            .description("x".repeat(121))
            .await
            .unwrap_err(),
        guild
            .edit_template(&http, link)
            .name("x".repeat(101))
            .await
            .unwrap_err(),
        guild.sync_template(&http, "../roles").await.unwrap_err(),
        guild.delete_template(&http, "").await.unwrap_err(),
    ] {
        assert!(error.is_user(), "{error}");
    }
    assert_eq!(discord.calls().len(), 7);
}

//! The permission preflight against a mock Discord: requests the cache
//! knows to fail are not sent, others are.
#![cfg(all(feature = "gateway", feature = "cache"))]

use std::sync::Arc;
use std::time::Duration;

use rda::cache::Cache;
use rda::error::ErrorKind;
use rda::ext::{AsHttp, ChannelIdExt as _, GuildIdExt as _, MessageExt as _};
use rda::helpers::preflight::{Preflighter, enforce};
use rda_base::time::{Clock, Wall};
use rda_http::api::BanUserFromGuildRequest;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::json::FromJson as _;
use rda_model::message::Message;
use rda_model::permissions::preflight::{MemberAction, Target};
use rda_model::permissions::{MemberView, Permissions};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const GUILD: u64 = 197_038_439_483_310_086;
const TEXT: u64 = 41_771_983_423_143_937;
const BOT: u64 = 80_351_110_224_678_912;
const BOT_ROLE: u64 = 20;
const MOD: u64 = 30;
const MESSAGES: &str = "/channels/{channel_id}/messages";
const PINS: &str = "/channels/{channel_id}/messages/pins/{message_id}";
const BANS: &str = "/guilds/{guild_id}/bans/{user_id}";
const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");

fn event(kind: EventKind, json: &str) -> DispatchEvent {
    DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
}

fn role(id: u64, position: i64, name: &str, permissions: Permissions) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":{position},"permissions":"{}","managed":false,"mentionable":false,"flags":0}}"#,
        permissions.bits()
    )
}

/// A cache where the bot, in a guild it does not own, has the "Bot" role
/// (Ban Members) below "Mod", and @everyone can view and send but not pin.
fn cache() -> Arc<Cache> {
    cache_with_features(r#""COMMUNITY""#)
}

/// Like [`cache`], with the guild's `features` list replaced by `features`
/// (JSON strings, comma-separated).
fn cache_with_features(features: &str) -> Arc<Cache> {
    build_cache(Cache::new(), features, Permissions::BAN_MEMBERS)
}

/// Like [`cache_with_features`] on `cache`, with `bot` as the
/// permissions of the bot's role.
fn build_cache(cache: Cache, features: &str, bot: Permissions) -> Arc<Cache> {
    cache.apply(&event(
        EventKind::Ready,
        &format!(
            r#"{{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[{{"id":"{GUILD}","unavailable":true}}],"user":{{"id":"{BOT}","username":"bot","discriminator":"0","global_name":null,"avatar":null}},"application":{{"id":"1","flags":0}}}}"#
        ),
    ));
    let roles = [
        role(
            GUILD,
            0,
            "@everyone",
            Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES,
        ),
        role(BOT_ROLE, 1, "Bot", bot),
        role(MOD, 2, "Mod", Permissions::empty()),
    ];
    let guild = FIXTURE
        .replace(r#""owner_id": "80351110224678912""#, r#""owner_id": "1""#)
        .replacen(
            r#""features": ["COMMUNITY"]"#,
            &format!(r#""features": [{features}]"#),
            1,
        )
        .replacen(
            "\n  \"roles\": [],",
            &format!("\n  \"roles\": [{}],", roles.join(",")),
            1,
        )
        .replacen(
            r#""roles": [], "joined_at""#,
            &format!(r#""roles": ["{BOT_ROLE}"], "joined_at""#),
            1,
        );
    cache.apply(&event(EventKind::GuildCreate, &guild));
    Arc::new(cache)
}

fn clock() -> Arc<dyn Clock> {
    Arc::new(TestClock::new(Wall::from_unix_millis(0)))
}

/// What a handler context is to the helpers: the REST client plus the
/// client's preflight.
struct Checked {
    http: Http,
    preflighter: Preflighter,
}

impl AsHttp for Checked {
    fn as_http(&self) -> &Http {
        &self.http
    }

    fn preflighter(&self) -> Option<Preflighter> {
        Some(self.preflighter.clone())
    }
}

fn checked(discord: &MockDiscord) -> Checked {
    checked_with(discord, cache())
}

fn checked_with(discord: &MockDiscord, cache: Arc<Cache>) -> Checked {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&runtime, clock())
        .unwrap();
    Checked {
        http,
        preflighter: Preflighter::new(cache, clock()),
    }
}

#[tokio::test(start_paused = true)]
async fn references_and_shared_values_keep_the_preflight() {
    fn generic(via: impl AsHttp) -> bool {
        via.preflighter().is_some()
    }

    let discord = MockDiscord::new();
    let via = Arc::new(checked(&discord));
    let checked: &Checked = &via;
    let twice: &&Checked = &checked;
    assert!(generic(checked) && generic(twice), "references");
    assert!(generic(Arc::clone(&via)) && generic(&via), "an `Arc`");
    let shared: Arc<dyn AsHttp + Send + Sync> = via;
    assert!(generic(&shared), "of any type");
    // The helpers take them like the value itself: nothing is sent without
    // the permission.
    let error = message(1, TEXT, 5).pin(&shared).await.unwrap_err();
    assert!(error.is_user(), "{error}");
    assert!(discord.calls().is_empty());
}

fn message_json(id: u64, channel: u64, author: u64) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "{channel}", "author": {{"id": "{author}", "username": "a",
        "discriminator": "0"}}, "content": "hi", "timestamp": "2026-01-01T00:00:00Z",
        "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
        "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0}}"#
    )
}

fn message(id: u64, channel: u64, author: u64) -> Message {
    Message::from_json(&mut message_json(id, channel, author).into_bytes()).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_denied_request_is_not_sent_and_says_what_is_missing() {
    let discord = MockDiscord::new();
    discord.respond(Method::Put, PINS, MockResponse::no_content());
    let via = checked(&discord);

    let error = message(5, TEXT, 2).pin(&via).await.unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::MissingPermissions { .. }));
    assert!(error.is_user());
    assert_eq!(
        error.user_message(),
        Some(format!("Pin Messages missing in <#{TEXT}>").as_str())
    );
    // Deleting another user's message needs Manage Messages.
    let error = message(5, TEXT, 2).delete(&via).await.unwrap_err();
    assert_eq!(
        error.user_message(),
        Some(format!("Manage Messages missing in <#{TEXT}>").as_str())
    );
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn after_the_bots_own_change_discord_decides() {
    const OVERWRITE: &str = "/channels/{channel_id}/permissions/{overwrite_id}";
    const ROLE: &str = "/guilds/{guild_id}/roles/{role_id}";
    let channel = ChannelId::new(TEXT).unwrap();
    let guild = GuildId::new(GUILD).unwrap();
    for template in [OVERWRITE, ROLE] {
        let discord = MockDiscord::new();
        discord.respond(Method::Delete, template, MockResponse::no_content());
        discord.respond_always(Method::Put, PINS, MockResponse::no_content());
        let via = checked(&discord);
        let pin = async || message(5, TEXT, 2).pin(&via).await;
        assert!(pin().await.is_err());

        // The cache has not heard of this change yet.
        let api = via.http.api();
        if template == OVERWRITE {
            let everyone = RoleId::new(GUILD).unwrap().cast();
            let request = api.delete_channel_permission_overwrite(channel, everyone);
            request.await.unwrap();
        } else {
            let request = api.delete_guild_role(guild, RoleId::new(9).unwrap());
            request.await.unwrap();
        }
        pin().await.unwrap();
        assert_eq!(discord.calls_to(Method::Put, PINS).len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn moderating_a_thread_needs_manage_threads() {
    let discord = MockDiscord::new();
    let via = checked(&discord);
    let thread = ChannelId::new(TEXT).unwrap();
    for edit in [
        thread.edit_thread(&via).locked(true),
        thread.edit_thread(&via).locked(false),
        thread.edit_thread(&via).slowmode(Duration::from_secs(5)),
        thread.edit_thread(&via).pinned(true),
    ] {
        let error = edit.await.unwrap_err();
        assert_eq!(
            error.user_message(),
            Some(format!("Manage Threads missing in <#{TEXT}>").as_str())
        );
    }
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn allowed_and_unknown_requests_are_sent() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message_json(30, TEXT, BOT)),
    );
    discord.respond(
        Method::Delete,
        "/channels/{channel_id}/messages/{message_id}",
        MockResponse::no_content(),
    );
    let via = checked(&discord);

    // Allowed: @everyone can send in the channel.
    ChannelId::new(TEXT)
        .unwrap()
        .send(&via, "hello")
        .await
        .unwrap();
    // Unknown: the cache does not have the channel, so Discord decides.
    ChannelId::new(777)
        .unwrap()
        .send(&via, "hello")
        .await
        .unwrap();
    // The bot's own message needs no Manage Messages.
    message(31, TEXT, BOT).delete(&via).await.unwrap();

    assert_eq!(discord.calls_to(Method::Post, MESSAGES).len(), 2);
    assert_eq!(discord.calls().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn the_bare_rest_client_never_checks() {
    let discord = MockDiscord::new();
    discord.respond(Method::Put, PINS, MockResponse::no_content());
    let via = checked(&discord);

    message(5, TEXT, 2).pin(&via.http).await.unwrap();
    assert_eq!(discord.calls().len(), 1);
}

/// A ban the way a helper does it: preflight, then the request.
async fn ban(via: &Checked, target: Target<'_>) -> rda::Result {
    let guild = GuildId::new(GUILD).unwrap();
    enforce(via.preflighter.member(guild, target, MemberAction::Ban))?;
    via.http
        .api()
        .ban_user_from_guild(guild, target.user_id(), BanUserFromGuildRequest::new())
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn bans_follow_the_role_hierarchy() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Put, BANS, MockResponse::no_content());
    let via = checked(&discord);
    let user = UserId::new(7).unwrap();

    // Denied: the target's Mod role is above the bot's Bot role.
    let mods = [RoleId::new(MOD).unwrap()];
    let error = ban(&via, Target::Member(MemberView::new(user, &mods)))
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::MissingPermissions { .. }));
    assert_eq!(
        error.user_message(),
        Some("target member's highest role 'Mod' is above the bot's highest role 'Bot'")
    );
    assert!(discord.calls().is_empty(), "the denied ban was not sent");

    // Allowed: a member without roles.
    ban(&via, Target::Member(MemberView::new(user, &[])))
        .await
        .unwrap();
    // Unknown: the target member is not cached; the ban is sent.
    ban(&via, Target::Unknown(UserId::new(8).unwrap()))
        .await
        .unwrap();
    assert_eq!(discord.calls_to(Method::Put, BANS).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_bulk_ban_needs_manage_guild_too() {
    let discord = MockDiscord::new();
    let via = checked(&discord);
    let error = GuildId::new(GUILD)
        .unwrap()
        .bulk_ban(&via, [UserId::new(9).unwrap()])
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::MissingPermissions { .. }));
    assert!(
        error.user_message().unwrap().contains("Manage Server"),
        "{:?}",
        error.user_message()
    );
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn kicking_and_timing_out_need_their_permissions() {
    let discord = MockDiscord::new();
    let via = checked(&discord);
    let guild = GuildId::new(GUILD).unwrap();
    let user = UserId::new(9).unwrap();
    let error = guild.kick(&via, user).await.unwrap_err();
    assert_eq!(error.user_message(), Some("Kick Members missing"));
    let error = guild
        .timeout(&via, user, std::time::Duration::from_secs(60))
        .await
        .unwrap_err();
    assert_eq!(error.user_message(), Some("Timeout Members missing"));
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn role_and_nickname_changes_need_their_permissions() {
    let discord = MockDiscord::new();
    let via = checked(&discord);
    let guild = GuildId::new(GUILD).unwrap();
    let user = UserId::new(9).unwrap();
    let role = rda_model::id::RoleId::new(MOD).unwrap();
    for error in [
        guild.add_role(&via, user, role).await.unwrap_err(),
        guild.remove_role(&via, user, role).await.unwrap_err(),
    ] {
        assert!(
            error.user_message().unwrap().contains("Manage Roles"),
            "{:?}",
            error.user_message()
        );
    }
    let error = guild
        .set_nickname(&via, user, Some("Klaus"))
        .await
        .unwrap_err();
    assert!(
        error.user_message().unwrap().contains("Manage Nicknames"),
        "{:?}",
        error.user_message()
    );
    // The cache knows the bot's ID: its own nickname needs Change Nickname.
    let me = UserId::new(BOT).unwrap();
    let error = guild
        .set_nickname(&via, me, Some("Helfer"))
        .await
        .unwrap_err();
    assert!(
        error.user_message().unwrap().contains("Change Nickname"),
        "{:?}",
        error.user_message()
    );
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn a_poll_needs_send_polls() {
    use rda_http::builders::Reply;
    use rda_http::builders::poll::Poll;

    let discord = MockDiscord::new();
    let via = checked(&discord);
    let poll = Poll::new("Lunch?").answer("Yes").answer("No");

    // @everyone can send messages but not polls.
    let error = ChannelId::new(TEXT)
        .unwrap()
        .send(&via, Reply::new().poll(poll))
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::MissingPermissions { .. }));
    assert_eq!(
        error.user_message(),
        Some(format!("Send Polls missing in <#{TEXT}>").as_str())
    );
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn a_prune_needs_manage_guild_and_kick_members_or_administrator() {
    let discord = MockDiscord::new();
    let guild = GuildId::new(GUILD).unwrap();

    let via = checked(&discord);
    let error = guild.prune(&via).days(7).dry_run().await.unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::MissingPermissions { .. }));
    let missing = error.user_message().unwrap();
    assert!(
        missing.contains("Manage Server") && missing.contains("Kick Members"),
        "{missing}"
    );

    let via = checked_with(&discord, cache_with_features(r#""PRUNE_REQUIRES_ADMIN""#));
    let error = guild.prune(&via).await.unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::MissingPermissions { .. }));
    assert!(
        error.user_message().unwrap().contains("Administrator"),
        "{:?}",
        error.user_message()
    );
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn reading_the_audit_log_needs_view_audit_log() {
    let discord = MockDiscord::new();
    let via = checked(&discord);
    let mut log = GuildId::new(GUILD).unwrap().audit_log(&via);
    let error = log.next().await.unwrap().unwrap_err();
    assert_eq!(error.user_message(), Some("View Audit Log missing"));
    assert!(log.next().await.is_none());
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn role_management_needs_manage_roles_and_the_granted_permissions() {
    let discord = MockDiscord::new();
    let via = checked(&discord);
    let guild = GuildId::new(GUILD).unwrap();
    let role = RoleId::new(MOD).unwrap();

    let error = guild
        .create_role(&via, "Helper")
        .permissions(Permissions::KICK_MEMBERS)
        .await
        .unwrap_err();
    let missing = error.user_message().unwrap();
    assert!(
        missing.contains("Manage Roles") && missing.contains("Kick Members"),
        "{missing}"
    );
    for error in [
        guild.edit_role(&via, role).name("Mods").await.unwrap_err(),
        guild.delete_role(&via, role).await.unwrap_err(),
    ] {
        assert!(matches!(error.kind(), ErrorKind::MissingPermissions { .. }));
        assert!(
            error.user_message().unwrap().contains("Manage Roles"),
            "{:?}",
            error.user_message()
        );
    }
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn invites_and_webhooks_need_their_permissions() {
    let discord = MockDiscord::new();
    let via = checked(&discord);
    let channel = ChannelId::new(TEXT).unwrap();

    let error = channel.create_invite(&via).await.unwrap_err();
    assert!(
        error
            .user_message()
            .unwrap()
            .contains("Create Instant Invite"),
        "{:?}",
        error.user_message()
    );
    for error in [
        channel.create_webhook(&via, "Alerts").await.unwrap_err(),
        channel.fetch_webhooks(&via).await.unwrap_err(),
        GuildId::new(GUILD)
            .unwrap()
            .fetch_webhooks(&via)
            .await
            .unwrap_err(),
    ] {
        assert!(matches!(error.kind(), ErrorKind::MissingPermissions { .. }));
        assert!(
            error.user_message().unwrap().contains("Manage Webhooks"),
            "{:?}",
            error.user_message()
        );
    }
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn an_external_scheduled_event_needs_create_events() {
    let discord = MockDiscord::new();
    let via = checked(&discord);
    let start = rda_model::timestamp::Timestamp::from_unix_millis(0).unwrap();

    let error = GuildId::new(GUILD)
        .unwrap()
        .create_scheduled_event(
            &via,
            "Meetup",
            start,
            rda::ext::EventLocation::external("Town hall"),
        )
        .end_time(start)
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::MissingPermissions { .. }));
    assert!(
        error.user_message().unwrap().contains("Create Events"),
        "{:?}",
        error.user_message()
    );
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn auto_moderation_needs_manage_guild_and_moderate_members_for_timeouts() {
    use rda::ext::{AutoModAction, AutoModTrigger};

    let discord = MockDiscord::new();
    let via = checked(&discord);
    let guild = GuildId::new(GUILD).unwrap();
    let rule = rda_model::id::AutoModerationRuleId::new(30).unwrap();

    let error = guild
        .create_automod_rule(
            &via,
            "No invites",
            AutoModTrigger::keywords(["discord.gg/*"]),
        )
        .action(AutoModAction::timeout(std::time::Duration::from_secs(60)))
        .await
        .unwrap_err();
    let missing = error.user_message().unwrap();
    assert!(
        missing.contains("Manage Server") && missing.contains("Timeout Members"),
        "{missing}"
    );
    for error in [
        guild.fetch_automod_rules(&via).await.unwrap_err(),
        guild.fetch_automod_rule(&via, rule).await.unwrap_err(),
        guild
            .edit_automod_rule(&via, rule)
            .enabled(false)
            .await
            .unwrap_err(),
        guild.delete_automod_rule(&via, rule).await.unwrap_err(),
    ] {
        assert!(matches!(error.kind(), ErrorKind::MissingPermissions { .. }));
        assert!(
            error.user_message().unwrap().contains("Manage Server"),
            "{:?}",
            error.user_message()
        );
    }
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn a_stage_needs_a_moderator() {
    let discord = MockDiscord::new();
    let via = checked(&discord);
    // The cache knows the channel; the bot has none of the moderator
    // permissions in it.
    let channel = ChannelId::new(TEXT).unwrap();

    for error in [
        channel
            .create_stage_instance(&via, "Weekly Q&A")
            .await
            .unwrap_err(),
        channel
            .edit_stage_instance(&via)
            .topic("Open questions")
            .await
            .unwrap_err(),
        channel.delete_stage_instance(&via).await.unwrap_err(),
    ] {
        let missing = error.user_message().unwrap();
        assert!(
            missing.contains("Manage Channels")
                && missing.contains("Mute Members")
                && missing.contains("Move Members"),
            "{missing}"
        );
    }
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn soundboard_sounds_need_create_expressions_and_use_soundboard() {
    let discord = MockDiscord::new();
    let via = checked(&discord);
    let sound = rda_model::id::SoundboardSoundId::new(60).unwrap();

    let error = GuildId::new(GUILD)
        .unwrap()
        .create_soundboard_sound(&via, "fanfare", b"ID3\x04".to_vec())
        .await
        .unwrap_err();
    assert!(
        error.user_message().unwrap().contains("Create Expressions"),
        "{:?}",
        error.user_message()
    );
    let error = ChannelId::new(TEXT)
        .unwrap()
        .send_soundboard_sound(&via, sound)
        .await
        .unwrap_err();
    let missing = error.user_message().unwrap();
    assert!(
        missing.contains("Speak") && missing.contains("Soundboard"),
        "{missing}"
    );
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

#[tokio::test(start_paused = true)]
async fn onboarding_and_the_welcome_screen_need_manage_guild() {
    let discord = MockDiscord::new();
    let via = checked(&discord);
    let guild = GuildId::new(GUILD).unwrap();

    let error = guild
        .edit_onboarding(&via)
        .enabled(false)
        .await
        .unwrap_err();
    let missing = error.user_message().unwrap();
    assert!(
        missing.contains("Manage Server") && missing.contains("Manage Roles"),
        "{missing}"
    );
    let error = guild
        .edit_welcome_screen(&via)
        .enabled(false)
        .await
        .unwrap_err();
    assert!(
        error.user_message().unwrap().contains("Manage Server"),
        "{:?}",
        error.user_message()
    );
    assert!(discord.calls().is_empty(), "nothing reached Discord");
}

const VOICE: u64 = 41_771_983_423_143_938;
const EVENT: &str = "/guilds/{guild_id}/scheduled-events/{guild_scheduled_event_id}";
const SOUND: &str = "/guilds/{guild_id}/soundboard-sounds/{sound_id}";

/// A cache like [`cache`] that also keeps soundboard sounds, with `bot`
/// as the bot role's permissions, holding an external event (10) and a
/// voice event (11) by `creator`, and a sound (60) uploaded by `creator`.
fn cache_with_creations(bot: Permissions, creator: u64) -> Arc<Cache> {
    let policy = rda::cache::CachePolicy::default().soundboard_sounds(true);
    let cache = build_cache(Cache::with_policy(policy), r#""COMMUNITY""#, bot);
    let scheduled = |id: u64, kind: u8, channel: &str, metadata: &str| {
        format!(
            r#"{{"id": "{id}", "guild_id": "{GUILD}", "channel_id": {channel},
            "creator_id": "{creator}", "name": "Meetup", "description": null,
            "scheduled_start_time": "2027-01-01T18:00:00+00:00",
            "scheduled_end_time": "2027-01-01T20:00:00+00:00", "privacy_level": 2,
            "status": 1, "entity_type": {kind}, "entity_id": null,
            "entity_metadata": {metadata}, "image": null, "recurrence_rule": null,
            "guild_scheduled_event_exceptions": []}}"#
        )
    };
    cache.apply(&event(
        EventKind::GuildScheduledEventCreate,
        &scheduled(10, 3, "null", r#"{"location": "Town hall"}"#),
    ));
    cache.apply(&event(
        EventKind::GuildScheduledEventCreate,
        &scheduled(11, 2, &format!(r#""{VOICE}""#), "null"),
    ));
    cache.apply(&event(
        EventKind::GuildSoundboardSoundCreate,
        &format!(
            r#"{{"name": "fanfare", "sound_id": "60", "volume": 1.0, "emoji_id": null,
            "emoji_name": null, "guild_id": "{GUILD}", "available": true,
            "user": {{"id": "{creator}", "username": "u", "discriminator": "0",
            "global_name": null, "avatar": null}}}}"#
        ),
    ));
    cache
}

#[tokio::test(start_paused = true)]
async fn editing_events_and_sounds_needs_manage_or_create_for_own_ones() {
    use rda_model::id::{ScheduledEventId, SoundboardSoundId};

    let guild = GuildId::new(GUILD).unwrap();
    let external = ScheduledEventId::new(10).unwrap();
    let voice = ScheduledEventId::new(11).unwrap();
    let sound = SoundboardSoundId::new(60).unwrap();
    let create = Permissions::CREATE_EVENTS | Permissions::CREATE_GUILD_EXPRESSIONS;

    // Someone else created them: Create permissions are not enough.
    let discord = MockDiscord::new();
    let via = checked_with(&discord, cache_with_creations(create, 1));
    let error = guild
        .edit_scheduled_event(&via, external)
        .name("Party")
        .await
        .unwrap_err();
    assert!(
        error.user_message().unwrap().contains("Manage Events"),
        "{:?}",
        error.user_message()
    );
    let error = guild.delete_scheduled_event(&via, voice).await.unwrap_err();
    let missing = error.user_message().unwrap();
    assert!(missing.contains("Manage Events"), "{missing}");
    let error = guild
        .delete_soundboard_sound(&via, sound)
        .await
        .unwrap_err();
    assert!(
        error.user_message().unwrap().contains("Manage Expressions"),
        "{:?}",
        error.user_message()
    );
    assert!(discord.calls().is_empty(), "nothing reached Discord");

    // The bot created them: Create Events (with View Channel and Connect
    // in the voice channel) and Create Expressions are enough.
    let discord = MockDiscord::new();
    discord.respond_always(Method::Delete, EVENT, MockResponse::no_content());
    discord.respond_always(Method::Delete, SOUND, MockResponse::no_content());
    let bot = create | Permissions::CONNECT;
    let via = checked_with(&discord, cache_with_creations(bot, BOT));
    guild.delete_scheduled_event(&via, external).await.unwrap();
    guild.delete_scheduled_event(&via, voice).await.unwrap();
    guild.delete_soundboard_sound(&via, sound).await.unwrap();
    assert_eq!(discord.calls().len(), 3);

    // Without Connect, the voice event's channel permissions are missing.
    let discord = MockDiscord::new();
    let via = checked_with(&discord, cache_with_creations(create, BOT));
    let error = guild.delete_scheduled_event(&via, voice).await.unwrap_err();
    let missing = error.user_message().unwrap();
    assert!(missing.contains("Connect"), "{missing}");

    // An event the cache does not have is left to Discord; a sound it
    // does not have needs one of the two expression permissions.
    discord.respond_always(Method::Delete, EVENT, MockResponse::no_content());
    let unknown = ScheduledEventId::new(99).unwrap();
    guild.delete_scheduled_event(&via, unknown).await.unwrap();
    let via = checked(&discord);
    let error = guild
        .delete_soundboard_sound(&via, SoundboardSoundId::new(99).unwrap())
        .await
        .unwrap_err();
    assert!(matches!(error.kind(), ErrorKind::MissingPermissions { .. }));
    assert_eq!(discord.calls().len(), 1);
}

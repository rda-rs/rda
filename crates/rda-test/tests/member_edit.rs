//! The member edit builder of `rda::ext` against a mock Discord: one
//! request for every change, local validation, and the permission
//! preflight per change.
#![cfg(all(feature = "gateway", feature = "cache"))]

use std::sync::Arc;
use std::time::Duration;

use rda::cache::{Cache, CachePolicy, MemberPolicy};
use rda::error::ErrorKind;
use rda::ext::{AsHttp, GuildIdExt as _};
use rda::helpers::preflight::Preflighter;
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::permissions::Permissions;
use rda_model::secret::Token;
use rda_model::timestamp::Timestamp;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const GUILD: u64 = 197_038_439_483_310_086;
const VOICE: u64 = 41_771_983_423_143_938;
const OTHER_VOICE: u64 = 777;
const BOT: u64 = 80_351_110_224_678_912;
const TARGET: u64 = 5;
const BOT_ROLE: u64 = 20;
const MOD: u64 = 30;
const HELPER: u64 = 10;
const MEMBER: &str = "/guilds/{guild_id}/members/{user_id}";
const MEMBER_JSON: &str = r#"{"user": {"id": "5", "username": "a", "discriminator": "0"},
    "roles": [], "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false, "flags": 0}"#;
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

/// A cache that keeps every member and voice state, where the bot (not
/// the owner) has the "Bot" role with `bot` permissions, between
/// "Helper" (below) and "Mod" (above). The target member has "Mod" and
/// sits in the guild's voice channel.
fn cache(bot: Permissions) -> Arc<Cache> {
    let cache = Cache::with_policy(
        CachePolicy::default()
            .members(MemberPolicy::all())
            .voice_states(true),
    );
    cache.apply(&event(
        EventKind::Ready,
        &format!(
            r#"{{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[{{"id":"{GUILD}","unavailable":true}}],"user":{{"id":"{BOT}","username":"bot","discriminator":"0","global_name":null,"avatar":null}},"application":{{"id":"1","flags":0}}}}"#
        ),
    ));
    let roles = [
        role(GUILD, 0, "@everyone", Permissions::VIEW_CHANNEL),
        role(HELPER, 1, "Helper", Permissions::empty()),
        role(BOT_ROLE, 2, "Bot", bot),
        role(MOD, 3, "Mod", Permissions::empty()),
    ];
    let guild = FIXTURE
        .replace(r#""owner_id": "80351110224678912""#, r#""owner_id": "1""#)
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
    cache.apply(&event(
        EventKind::GuildMemberAdd,
        &format!(
            r#"{{"guild_id":"{GUILD}","roles":["{MOD}"],"user":{{"id":"{TARGET}","username":"a","discriminator":"0","global_name":null,"avatar":null}},"nick":null,"avatar":null,"premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,"deaf":false,"mute":false,"flags":0}}"#
        ),
    ));
    cache.apply(&event(
        EventKind::VoiceStateUpdate,
        &format!(
            r#"{{"guild_id":"{GUILD}","channel_id":"{VOICE}","user_id":"{TARGET}","session_id":"s","deaf":false,"mute":false,"self_deaf":false,"self_mute":false,"self_video":false,"suppress":false}}"#
        ),
    ));
    Arc::new(cache)
}

fn clock() -> Arc<dyn Clock> {
    Arc::new(TestClock::new(Wall::from_unix_millis(0)))
}

fn http(discord: &MockDiscord) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&runtime, clock())
        .unwrap();
    http
}

/// A handler context to the helpers: the REST client plus a preflight.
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

fn checked(discord: &MockDiscord, bot: Permissions) -> Checked {
    Checked {
        http: http(discord),
        preflighter: Preflighter::new(cache(bot), clock()).member_updates(true),
    }
}

/// [`checked`] on a client without the GUILD_MEMBERS intent.
fn checked_without_updates(discord: &MockDiscord, bot: Permissions) -> Checked {
    let checked = checked(discord, bot);
    Checked {
        preflighter: checked.preflighter.member_updates(false),
        ..checked
    }
}

fn guild() -> GuildId {
    GuildId::new(GUILD).unwrap()
}

fn target() -> UserId {
    UserId::new(TARGET).unwrap()
}

fn role_id(id: u64) -> RoleId {
    RoleId::new(id).unwrap()
}

#[tokio::test(start_paused = true)]
async fn every_change_goes_out_in_one_request() {
    let discord = MockDiscord::new();
    discord.respond(Method::Patch, MEMBER, MockResponse::json(200, MEMBER_JSON));
    let http = http(&discord);
    let until = Timestamp::from_unix_millis(24 * 3600 * 1000).unwrap();

    let member = guild()
        .edit_member(&http, target())
        .nickname("Sleepy")
        .roles([role_id(HELPER), role_id(MOD), role_id(HELPER)])
        .mute(true)
        .deafen(false)
        .move_to(ChannelId::new(VOICE).unwrap())
        .timeout_until(until)
        .reason("Away")
        .await
        .unwrap();
    assert_eq!(member.user.id, target());

    let calls = discord.calls_to(Method::Patch, MEMBER);
    assert_eq!(calls.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!(body["nick"], "Sleepy");
    assert_eq!(
        body["roles"],
        serde_json::json!([HELPER.to_string(), MOD.to_string()])
    );
    assert_eq!(body["mute"], true);
    assert_eq!(body["deaf"], false);
    assert_eq!(body["channel_id"], VOICE.to_string());
    assert!(
        body["communication_disabled_until"]
            .as_str()
            .unwrap()
            .starts_with("1970-01-02T00:00:00")
    );
    assert_eq!(calls[0].headers["x-audit-log-reason"], "Away");
}

#[tokio::test(start_paused = true)]
async fn clearing_sends_nulls() {
    let discord = MockDiscord::new();
    discord.respond(Method::Patch, MEMBER, MockResponse::json(200, MEMBER_JSON));
    let http = http(&discord);

    guild()
        .edit_member(&http, target())
        .nickname("")
        .disconnect()
        .clear_timeout()
        .roles([])
        .await
        .unwrap();

    let body = discord.calls_to(Method::Patch, MEMBER)[0].json();
    assert!(body["nick"].is_null() && body.get("nick").is_some());
    assert!(body["channel_id"].is_null() && body.get("channel_id").is_some());
    assert!(body.get("communication_disabled_until").unwrap().is_null());
    assert_eq!(body["roles"], serde_json::json!([]));
    assert!(body.get("mute").is_none(), "unset fields are left out");
}

/// The options of a command that edits a member can all be left out.
#[tokio::test(start_paused = true)]
async fn an_edit_without_changes_is_no_error() {
    let discord = MockDiscord::new();
    let member = MockResponse::json(200, MEMBER_JSON);
    discord.respond_always(Method::Patch, MEMBER, member);
    let http = http(&discord);
    guild().edit_member(&http, target()).await.unwrap();
    let calls = discord.calls_to(Method::Patch, MEMBER);
    assert_eq!(calls[0].json(), serde_json::json!({}));
}

#[tokio::test(start_paused = true)]
async fn nick_is_short_for_nickname() {
    let discord = MockDiscord::new();
    let member = || MockResponse::json(200, MEMBER_JSON);
    discord.respond_always(Method::Patch, MEMBER, member());
    let http = http(&discord);
    let edit = || guild().edit_member(&http, target());

    edit().nickname("Sleepy").await.unwrap();
    edit().nickname("Sleepy").await.unwrap();
    edit().clear_nickname().await.unwrap();
    edit().clear_nickname().await.unwrap();

    let calls = discord.calls_to(Method::Patch, MEMBER);
    let bodies: Vec<_> = calls.iter().map(|call| call.json().to_string()).collect();
    let set = r#"{"nick":"Sleepy"}"#;
    let clear = r#"{"nick":null}"#;
    assert_eq!(bodies, [set, set, clear, clear]);
}

#[tokio::test(start_paused = true)]
async fn invalid_changes_send_nothing() {
    let discord = MockDiscord::new();
    let http = http(&discord);
    let edit = || guild().edit_member(&http, target());

    let long = edit().nickname("x".repeat(33)).await.unwrap_err();
    assert!(long.is_user());
    let late = Timestamp::from_unix_millis(29 * 24 * 3600 * 1000).unwrap();
    assert!(edit().timeout_until(late).await.unwrap_err().is_user());
    assert!(edit().timeout(Duration::ZERO).await.unwrap_err().is_user());
    assert!(discord.calls().is_empty());
}

fn denied(error: &rda::Error) -> bool {
    matches!(error.kind(), ErrorKind::MissingPermissions { .. })
}

#[tokio::test(start_paused = true)]
async fn voice_changes_are_checked_in_the_members_channel() {
    let discord = MockDiscord::new();
    let via = checked(&discord, Permissions::empty());
    let edit = || guild().edit_member(&via, target());

    let error = edit().mute(true).await.unwrap_err();
    assert!(denied(&error));
    assert_eq!(
        error.user_message(),
        Some(format!("Mute Members missing in <#{VOICE}>").as_str())
    );
    assert!(denied(&edit().deafen(true).await.unwrap_err()));
    assert!(denied(&edit().disconnect().await.unwrap_err()));
    assert!(denied(
        &edit()
            .move_to(ChannelId::new(OTHER_VOICE).unwrap())
            .await
            .unwrap_err()
    ));
    assert!(discord.calls().is_empty(), "nothing reached Discord");

    // With the permissions, a move into a channel the cache does not
    // know is left to Discord.
    discord.respond(Method::Patch, MEMBER, MockResponse::json(200, MEMBER_JSON));
    let via = checked(
        &discord,
        Permissions::MUTE_MEMBERS | Permissions::MOVE_MEMBERS | Permissions::CONNECT,
    );
    guild()
        .edit_member(&via, target())
        .mute(true)
        .move_to(ChannelId::new(OTHER_VOICE).unwrap())
        .await
        .unwrap();
    assert_eq!(discord.calls().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn role_changes_check_only_the_roles_that_change() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, MEMBER, MockResponse::json(200, MEMBER_JSON));
    let via = checked(&discord, Permissions::MANAGE_ROLES);
    let edit = || guild().edit_member(&via, target());

    // "Mod" ranks above the bot: taking it away is refused.
    let error = edit().roles([role_id(HELPER)]).await.unwrap_err();
    assert!(denied(&error));
    assert!(discord.calls().is_empty());
    // Keeping it is fine, and so is adding "Helper".
    edit().roles([role_id(MOD), role_id(HELPER)]).await.unwrap();
    assert_eq!(discord.calls().len(), 1);
    // Until the cache hears of that change, Discord decides.
    edit().roles([role_id(HELPER)]).await.unwrap();
    assert_eq!(discord.calls().len(), 2);

    // Without Manage Roles nothing goes.
    let via = checked(&discord, Permissions::empty());
    let error = guild()
        .edit_member(&via, target())
        .roles([role_id(MOD)])
        .await
        .unwrap_err();
    assert!(denied(&error));
    assert_eq!(discord.calls().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn nickname_and_timeout_apply_the_hierarchy() {
    let discord = MockDiscord::new();
    let via = checked(
        &discord,
        Permissions::MANAGE_NICKNAMES | Permissions::MODERATE_MEMBERS,
    );
    // The target's "Mod" role is above the bot's.
    assert!(denied(
        &guild()
            .edit_member(&via, target())
            .nickname("Calm")
            .await
            .unwrap_err()
    ));
    assert!(denied(
        &guild()
            .edit_member(&via, target())
            .timeout(Duration::from_secs(60))
            .await
            .unwrap_err()
    ));
    // The moderation shortcuts take the same path.
    assert!(denied(
        &guild()
            .set_nickname(&via, target(), Some("Calm"))
            .await
            .unwrap_err()
    ));
    assert!(discord.calls().is_empty());
}

const MEMBER_ROLE: &str = "/guilds/{guild_id}/members/{user_id}/roles/{role_id}";

#[tokio::test(start_paused = true)]
async fn shortcuts_send_one_field() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, MEMBER, MockResponse::json(200, MEMBER_JSON));
    let http = http(&discord);
    let voice = ChannelId::new(VOICE).unwrap();

    guild().move_member(&http, target(), voice).await.unwrap();
    guild().disconnect_member(&http, target()).await.unwrap();
    guild().server_mute(&http, target(), true).await.unwrap();
    guild().server_deafen(&http, target(), false).await.unwrap();
    guild()
        .set_roles(&http, target(), [role_id(HELPER)])
        .await
        .unwrap();

    let bodies: Vec<String> = discord
        .calls_to(Method::Patch, MEMBER)
        .iter()
        .map(|call| call.json().to_string())
        .collect();
    assert_eq!(
        bodies,
        [
            format!(r#"{{"channel_id":"{VOICE}"}}"#),
            r#"{"channel_id":null}"#.to_owned(),
            r#"{"mute":true}"#.to_owned(),
            r#"{"deaf":false}"#.to_owned(),
            format!(r#"{{"roles":["{HELPER}"]}}"#),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn adding_roles_to_a_cached_member_is_one_request() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, MEMBER, MockResponse::json(200, MEMBER_JSON));
    let via = checked(&discord, Permissions::MANAGE_ROLES);

    guild()
        .add_roles(&via, target(), [role_id(HELPER), role_id(HELPER)])
        .reason("Helping out")
        .await
        .unwrap();
    let calls = discord.calls_to(Method::Patch, MEMBER);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].json()["roles"],
        serde_json::json!([MOD.to_string(), HELPER.to_string()]),
        "the cached roles are kept"
    );
    assert_eq!(calls[0].headers["x-audit-log-reason"], "Helping%20out");

    // Roles the member has cost nothing; one above the bot is refused. A new
    // client, because this one does not trust the cache right after a change.
    let via = checked(&discord, Permissions::MANAGE_ROLES);
    guild()
        .add_roles(&via, target(), [role_id(MOD)])
        .await
        .unwrap();
    let error = guild()
        .add_roles(&via, target(), [role_id(HELPER), role_id(BOT_ROLE)])
        .await
        .unwrap_err();
    assert!(denied(&error));
    assert_eq!(discord.calls().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn adding_roles_without_the_member_is_one_request_per_role() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Put, MEMBER_ROLE, MockResponse::no_content());
    let http = http(&discord);

    guild()
        .add_roles(&http, target(), [role_id(HELPER), role_id(MOD)])
        .reason("Promoted")
        .await
        .unwrap();
    let calls = discord.calls_to(Method::Put, MEMBER_ROLE);
    assert_eq!(calls.len(), 2);
    assert!(
        calls[0]
            .path_and_query
            .ends_with(&format!("/roles/{HELPER}"))
    );
    assert!(calls[1].path_and_query.ends_with(&format!("/roles/{MOD}")));
    assert!(
        calls
            .iter()
            .all(|call| call.headers["x-audit-log-reason"] == "Promoted")
    );
    guild().add_roles(&http, target(), []).await.unwrap();
    assert_eq!(discord.calls().len(), 2, "no roles, no request");
}

/// Without the GUILD_MEMBERS intent nobody tells the bot that a member's
/// roles changed, so the cached list can be hours old.
#[tokio::test(start_paused = true)]
async fn a_role_list_that_may_be_old_is_not_sent_back() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Put, MEMBER_ROLE, MockResponse::no_content());
    discord.respond_always(Method::Delete, MEMBER_ROLE, MockResponse::no_content());
    let via = checked_without_updates(&discord, Permissions::MANAGE_ROLES);

    let roles = [role_id(HELPER)];
    guild().add_roles(&via, target(), roles).await.unwrap();
    // The cached list has no such role, but the member may.
    guild().remove_roles(&via, target(), roles).await.unwrap();
    assert!(discord.calls_to(Method::Patch, MEMBER).is_empty());
    assert_eq!(discord.calls_to(Method::Put, MEMBER_ROLE).len(), 1);
    assert_eq!(discord.calls_to(Method::Delete, MEMBER_ROLE).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn deleted_roles_are_left_out_of_the_list() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, MEMBER, MockResponse::json(200, MEMBER_JSON));
    let via = checked(&discord, Permissions::MANAGE_ROLES);
    via.preflighter.cache().apply(&event(
        EventKind::GuildRoleDelete,
        &format!(r#"{{"guild_id":"{GUILD}","role_id":"{MOD}"}}"#),
    ));

    let roles = [role_id(HELPER)];
    guild().add_roles(&via, target(), roles).await.unwrap();
    let calls = discord.calls_to(Method::Patch, MEMBER);
    assert_eq!(calls[0].json()["roles"], serde_json::json!(roles));
}

#[tokio::test(start_paused = true)]
async fn a_user_joins_after_a_login() {
    let discord = MockDiscord::new();
    discord.respond(Method::Put, MEMBER, MockResponse::json(201, MEMBER_JSON));
    discord.respond(Method::Put, MEMBER, MockResponse::no_content());
    let via = checked(
        &discord,
        Permissions::CREATE_INSTANT_INVITE | Permissions::MANAGE_ROLES,
    );
    let token = rda_http::oauth::AccessToken::new("user-token");
    let add = || guild().add_member(&via, target(), &token);

    let request = add().roles([role_id(HELPER)]);
    assert!(!format!("{request:?}").contains("user-token"));
    assert_eq!(request.await.unwrap().unwrap().user.id, target());
    assert!(add().await.unwrap().is_none(), "a member already");
    let calls = discord.calls_to(Method::Put, MEMBER);
    let body = serde_json::json!({"access_token": "user-token", "roles": [HELPER.to_string()]});
    assert_eq!(calls[0].json(), body);

    // Not sent: the preflight knows.
    assert!(denied(&add().nickname("Ada").await.unwrap_err()));
    assert!(denied(&add().roles([role_id(MOD)]).await.unwrap_err()));
    assert_eq!(discord.calls().len(), 2);
}

/// The client says by its intents whether the cached roles are current.
#[tokio::test]
async fn the_intents_decide_whether_a_cached_role_list_is_used() {
    use rda::client::ClientBuilder;
    use rda::event::{EventCtx, MessageCreate};
    use rda_model::gateway::Intents;
    use rda_test::client::{TestClient, TestGuild};

    async fn promote(_: MessageCreate, ctx: EventCtx) -> rda::Result {
        let guild = GuildId::new(100).unwrap();
        guild.add_roles(&ctx, target(), [role_id(11)]).await
    }
    let used = async |intents: Intents| {
        let server = TestGuild::new(100)
            .channel(20, "general")
            .role(11, "Helper", Permissions::empty())
            .member(TARGET);
        let setup = |client: ClientBuilder| {
            client
                .cache(CachePolicy::default().members(MemberPolicy::all()))
                .intents(intents)
                .on(promote)
        };
        let bot = TestClient::start_in([server], setup).await;
        bot.discord()
            .respond_always(Method::Put, MEMBER_ROLE, MockResponse::no_content());
        bot.discord()
            .respond_always(Method::Patch, MEMBER, MockResponse::json(200, MEMBER_JSON));
        bot.say(100, 20, 1, "hi").await;
        let lists = bot.discord().calls_to(Method::Patch, MEMBER).len();
        let single = bot.discord().calls_to(Method::Put, MEMBER_ROLE).len();
        bot.stop().await;
        (lists, single)
    };
    assert_eq!(used(Intents::empty()).await, (0, 1));
    assert_eq!(used(Intents::GUILD_MEMBERS).await, (1, 0));
}

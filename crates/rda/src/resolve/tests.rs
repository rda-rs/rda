use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_cache::ExternalStoreError;
use rda_http::transport::{Transport, TransportError};
use rda_model::channel::ChannelType;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::guild::{GuildMember, MemberData};

use super::*;

const FIXTURE: &str = include_str!("../../../rda-model/tests/fixtures/guild_create.json");
const GUILD: u64 = 197_038_439_483_310_086;
const TEXT: u64 = 41_771_983_423_143_937;
const VOICE: u64 = 41_771_983_423_143_938;
const THREAD: u64 = 41_771_983_423_143_939;
/// The user Discord says is in no voice channel.
const NOT_IN_VOICE: u64 = 404;

fn role_json(id: u64) -> String {
    format!(
        r#"{{"id":"{id}","name":"r{id}","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":1,"permissions":"0","managed":false,"mentionable":false,"flags":0}}"#
    )
}

/// A public thread in the text channel.
fn thread_json(id: u64) -> String {
    format!(
        r#"{{"id":"{id}","guild_id":"{GUILD}","type":11,"name":"t{id}","parent_id":"{TEXT}","owner_id":"9","message_count":0,"member_count":1,"flags":0,"rate_limit_per_user":0,"last_message_id":null,"total_message_sent":0,"thread_metadata":{{"archived":false,"auto_archive_duration":1440,"archive_timestamp":"2026-01-02T03:04:05.678+00:00","locked":false}}}}"#
    )
}

fn member_json(user: u64) -> String {
    format!(
        r#"{{"roles":[],"user":{{"id":"{user}","username":"u","discriminator":"0","global_name":null,"avatar":null}},"nick":"rest","avatar":null,"premium_since":null,"joined_at":"2026-01-02T03:04:05.678+00:00","pending":false,"deaf":false,"mute":false,"flags":0}}"#
    )
}

/// The fixture guild with roles @everyone and 7 and emoji 30, as REST
/// sends it.
fn guild_json() -> String {
    FIXTURE
        .replacen(
            "\n  \"roles\": [],",
            &format!("\n  \"roles\": [{},{}],", role_json(GUILD), role_json(7)),
            1,
        )
        .replacen(
            "\n  \"emojis\": [],",
            &format!("\n  \"emojis\": [{}],", emoji_json(30)),
            1,
        )
}

fn emoji_json(id: u64) -> String {
    format!(
        r#"{{"id":"{id}","name":"wave","roles":[],"require_colons":true,"managed":false,"animated":false,"available":true}}"#
    )
}

/// Discord: answers roles and members, and records the paths asked.
#[derive(Default)]
struct Discord {
    paths: Mutex<Vec<String>>,
}

impl Transport for Discord {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, std::result::Result<http::Response<Bytes>, TransportError>> {
        let path = request.uri().path().to_owned();
        self.paths.lock().unwrap().push(path.clone());
        let last = path.rsplit('/').next().unwrap_or("").parse().unwrap_or(1);
        let (status, body) = if path.contains("/roles/") {
            (200, role_json(last))
        } else if path == format!("/api/v10/guilds/{GUILD}") {
            (200, guild_json())
        } else if path.starts_with("/api/v10/channels/") {
            (200, thread_json(last))
        } else if path.contains("/emojis/") {
            (
                200,
                format!(
                    r#"{{"id":"{last}","name":"wave","roles":[],"require_colons":true,"managed":false,"animated":false,"available":true}}"#
                ),
            )
        } else if path.contains("/stickers/") {
            (
                200,
                format!(
                    r#"{{"id":"{last}","name":"hello","tags":"x","type":2,"format_type":1,"description":null,"available":true,"guild_id":"{GUILD}"}}"#
                ),
            )
        } else if path.contains("/voice-states/") && last == NOT_IN_VOICE {
            (
                404,
                r#"{"message":"Unknown Voice State","code":10065}"#.to_owned(),
            )
        } else if path.contains("/voice-states/") {
            (
                200,
                format!(
                    r#"{{"guild_id":"{GUILD}","channel_id":"{VOICE}","user_id":"{last}","session_id":"s","deaf":false,"mute":false,"self_deaf":false,"self_mute":false,"self_video":false,"suppress":false,"request_to_speak_timestamp":null}}"#
                ),
            )
        } else {
            (200, member_json(last))
        };
        let response = http::Response::builder()
            .status(status)
            .header("content-type", "application/json")
            .body(Bytes::from(body))
            .unwrap();
        Box::pin(async move { Ok(response) })
    }
}

/// A store with role 5 only, or one that always fails.
struct Store {
    failing: bool,
    asked: AtomicUsize,
}

impl ExternalStore for Store {
    fn guild(
        &self,
        _: GuildId,
    ) -> BoxFuture<'_, std::result::Result<Option<Guild>, ExternalStoreError>> {
        Box::pin(async { Ok(None) })
    }
    fn channel(
        &self,
        _: ChannelId,
    ) -> BoxFuture<'_, std::result::Result<Option<GuildChannel>, ExternalStoreError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(None) })
    }
    fn role(
        &self,
        _: GuildId,
        role: RoleId,
    ) -> BoxFuture<'_, std::result::Result<Option<GuildRole>, ExternalStoreError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let failing = self.failing;
        Box::pin(async move {
            if failing {
                return Err(ExternalStoreError::new("connection refused"));
            }
            Ok((role.get() == 5)
                .then(|| rda_model::json::from_slice(&mut role_json(5).into_bytes()).unwrap()))
        })
    }
    fn member(
        &self,
        _: GuildId,
        _: UserId,
    ) -> BoxFuture<'_, std::result::Result<Option<GuildMember>, ExternalStoreError>> {
        Box::pin(async { Ok(None) })
    }
}

fn setup(failing: bool) -> (Resolver, Arc<Cache>, Arc<Discord>, Arc<Store>) {
    let cache = Arc::new(Cache::new());
    let ready = r#"{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[],"user":{"id":"1","username":"b","discriminator":"0","global_name":null,"avatar":null},"application":{"id":"1","flags":0}}"#;
    cache.apply(
        &DispatchEvent::from_json(EventKind::Ready, &mut ready.as_bytes().to_vec()).unwrap(),
    );
    let event =
        DispatchEvent::from_json(EventKind::GuildCreate, &mut FIXTURE.as_bytes().to_vec()).unwrap();
    cache.apply(&event);
    let discord = Arc::new(Discord::default());
    let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
    let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
        .transport(discord.clone())
        .build(&runtime, Arc::new(rda_rt::tokio::RealClock::new()))
        .unwrap();
    let store = Arc::new(Store {
        failing,
        asked: AtomicUsize::new(0),
    });
    let resolver = Resolver::new(http)
        .cache(cache.clone())
        .external(store.clone());
    (resolver, cache, discord, store)
}

fn guild() -> GuildId {
    GuildId::new(GUILD).unwrap()
}

#[tokio::test]
async fn a_cached_guild_has_its_roles_and_emojis_like_a_fetched_one() {
    let (resolver, cache, discord, _) = setup(false);
    assert_ne!(guild_json(), FIXTURE, "the fixture's lists moved");
    let event = |kind, json: String| {
        cache.apply(&DispatchEvent::from_json(kind, &mut json.into_bytes()).unwrap());
    };
    for role in [GUILD, 7] {
        event(
            EventKind::GuildRoleCreate,
            format!(r#"{{"guild_id":"{GUILD}","role":{}}}"#, role_json(role)),
        );
    }
    event(
        EventKind::GuildEmojisUpdate,
        format!(r#"{{"guild_id":"{GUILD}","emojis":[{}]}}"#, emoji_json(30)),
    );
    let lists = |guild: &Guild| {
        let roles: Vec<u64> = guild.roles.iter().map(|role| role.id.get()).collect();
        let emojis: Vec<u64> = guild.emojis.iter().map(|emoji| emoji.id.get()).collect();
        (roles, emojis)
    };

    let cached = resolver.guild(guild()).await.unwrap();
    assert!(discord.paths.lock().unwrap().is_empty(), "answered locally");
    assert_eq!(lists(&cached), (vec![7, GUILD], vec![30]));
    assert_eq!(cached.stickers.as_deref().map(<[_]>::len), Some(0));

    let fetched = Resolver::new(resolver.http.clone())
        .guild(guild())
        .await
        .unwrap();
    assert_eq!(discord.paths.lock().unwrap().len(), 1, "fetched over REST");
    let (mut roles, emojis) = lists(&fetched);
    roles.sort_unstable();
    assert_eq!((roles, emojis), (vec![7, GUILD], vec![30]));
    assert_eq!(cached.name, fetched.name);
}

#[tokio::test]
async fn the_local_cache_answers_first_then_the_store_then_discord() {
    let (resolver, cache, discord, store) = setup(false);
    let text = resolver
        .channel(ChannelId::new(TEXT).unwrap())
        .await
        .unwrap();
    assert_eq!(text.name.as_ref(), "general");
    assert_eq!(store.asked.load(Ordering::SeqCst), 0, "answered locally");

    let five = resolver
        .role(guild(), RoleId::new(5).unwrap())
        .await
        .unwrap();
    assert_eq!(five.id.get(), 5);
    assert!(discord.paths.lock().unwrap().is_empty(), "the store had it");

    let six = RoleId::new(6).unwrap();
    assert_eq!(resolver.role(guild(), six).await.unwrap().id, six);
    assert_eq!(
        *discord.paths.lock().unwrap(),
        [format!("/api/v10/guilds/{GUILD}/roles/6")]
    );
    // The fetched role was offered to the cache, which took it.
    cache.run_commands(0);
    assert!(
        cache
            .guild(guild())
            .unwrap()
            .structure()
            .role(six)
            .is_some()
    );
    assert_eq!(resolver.role(guild(), six).await.unwrap().id, six);
    assert_eq!(discord.paths.lock().unwrap().len(), 1, "now local");

    let member = resolver
        .member(guild(), UserId::new(9).unwrap())
        .await
        .unwrap();
    assert!(matches!(member, AnyMember::Fetched(_)));
    assert_eq!((member.id().get(), member.nick()), (9, Some("rest")));
    assert_eq!(member.display_name(), "rest");
    assert!(member.joined_at().is_some());
}

#[tokio::test]
async fn threads_emojis_stickers_and_voice_states_follow_the_chain() {
    let (resolver, cache, discord, _) = setup(false);
    let cached = resolver
        .thread(ChannelId::new(THREAD).unwrap())
        .await
        .unwrap();
    assert_eq!(cached.name.as_ref(), "a thread");
    let either = resolver
        .any_channel(ChannelId::new(THREAD).unwrap())
        .await
        .unwrap();
    assert!(either.is_thread() && either.as_guild().is_none());
    assert_eq!((either.name(), either.guild_id()), ("a thread", guild()));
    let text = resolver
        .any_channel(ChannelId::new(TEXT).unwrap())
        .await
        .unwrap();
    assert_eq!(text.kind(), ChannelType::GuildText);
    assert!(discord.paths.lock().unwrap().is_empty(), "answered locally");

    // A thread only Discord has is fetched and offered to the cache.
    let other = ChannelId::new(THREAD + 10).unwrap();
    assert_eq!(
        resolver.thread(other).await.unwrap().parent_id,
        ChannelId::new(TEXT)
    );
    cache.run_commands(0);
    assert!(cache.guild(guild()).unwrap().thread(other).is_some());
    assert_eq!(resolver.thread(other).await.unwrap().id, other);
    assert_eq!(discord.paths.lock().unwrap().len(), 1, "now local");

    // Emojis and stickers come from Discord and stay out of the cache.
    let emoji = rda_model::id::EmojiId::new(30).unwrap();
    assert_eq!(resolver.emoji(guild(), emoji).await.unwrap().id, emoji);
    let sticker = rda_model::id::StickerId::new(31).unwrap();
    assert_eq!(
        resolver.sticker(guild(), sticker).await.unwrap().id,
        sticker
    );
    cache.run_commands(0);
    let structure = cache.guild(guild()).unwrap().structure();
    assert!(structure.emoji(emoji).is_none() && structure.sticker(sticker).is_none());

    let in_voice = resolver
        .voice_state(guild(), UserId::new(7).unwrap())
        .await
        .unwrap()
        .expect("in voice");
    assert_eq!(in_voice.channel_id, ChannelId::new(VOICE));
    let out = resolver
        .voice_state(guild(), UserId::new(NOT_IN_VOICE).unwrap())
        .await
        .unwrap();
    assert!(out.is_none(), "unknown voice state means not in voice");
    assert_eq!(
        discord.paths.lock().unwrap()[1..],
        [
            format!("/api/v10/guilds/{GUILD}/emojis/30"),
            format!("/api/v10/guilds/{GUILD}/stickers/31"),
            format!("/api/v10/guilds/{GUILD}/voice-states/7"),
            format!("/api/v10/guilds/{GUILD}/voice-states/{NOT_IN_VOICE}"),
        ]
    );
}

/// Discord for permission checks: fixed answers by path, 404 for the
/// rest, and the paths asked.
#[derive(Default)]
struct Routes {
    answers: Mutex<std::collections::HashMap<String, String>>,
    paths: Mutex<Vec<String>>,
}

impl Routes {
    fn answer(&self, path: &str, body: String) {
        self.answers
            .lock()
            .unwrap()
            .insert(format!("/api/v10{path}"), body);
    }

    fn asked(&self) -> Vec<String> {
        self.paths.lock().unwrap().clone()
    }
}

impl Transport for Routes {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, std::result::Result<http::Response<Bytes>, TransportError>> {
        let path = request.uri().path().to_owned();
        self.paths.lock().unwrap().push(path.clone());
        let (status, body) = match self.answers.lock().unwrap().get(&path) {
            Some(body) => (200, body.clone()),
            None => (
                404,
                r#"{"message":"Unknown Member","code":10007}"#.to_owned(),
            ),
        };
        let response = http::Response::builder()
            .status(status)
            .header("content-type", "application/json")
            .body(Bytes::from(body))
            .unwrap();
        Box::pin(async move { Ok(response) })
    }
}

fn http_with(transport: Arc<dyn Transport>) -> Http {
    let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
    let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(
        1_767_225_600_000, // 2026-01-01
    ));
    let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
        .transport(transport)
        .build(&runtime, Arc::new(clock))
        .unwrap();
    http
}

fn role_with(id: u64, permissions: Permissions) -> String {
    role_json(id).replace(
        r#""permissions":"0""#,
        &format!(r#""permissions":"{}""#, permissions.bits()),
    )
}

fn member_with(user: u64, roles: &[u64], until: Option<&str>) -> String {
    let roles: Vec<String> = roles.iter().map(|role| format!(r#""{role}""#)).collect();
    let until = until.map_or_else(|| "null".to_owned(), |until| format!(r#""{until}""#));
    member_json(user)
        .replace(
            r#""roles":[]"#,
            &format!(r#""roles":[{}]"#, roles.join(",")),
        )
        .replace(
            r#""flags":0}"#,
            &format!(r#""flags":0,"communication_disabled_until":{until}}}"#),
        )
}

const VIEW_AND_SEND: Permissions = Permissions::VIEW_CHANNEL.union(Permissions::SEND_MESSAGES);

#[tokio::test]
async fn permissions_come_from_the_cache_when_it_has_everything() {
    let routes = Arc::new(Routes::default());
    let cache = Arc::new(Cache::with_policy(
        rda_cache::CachePolicy::default().members(rda_cache::MemberPolicy::all()),
    ));
    let apply = |kind, json: String| {
        cache.apply(&DispatchEvent::from_json(kind, &mut json.into_bytes()).unwrap());
    };
    apply(EventKind::GuildCreate, FIXTURE.to_owned());
    for (role, permissions) in [
        (GUILD, VIEW_AND_SEND),
        (7, Permissions::empty()),
        (8, Permissions::ADMINISTRATOR),
    ] {
        apply(
            EventKind::GuildRoleCreate,
            format!(
                r#"{{"guild_id":"{GUILD}","role":{}}}"#,
                role_with(role, permissions)
            ),
        );
    }
    let add = |user, roles: &[u64], until| {
        let member = member_with(user, roles, until);
        apply(
            EventKind::GuildMemberAdd,
            format!(r#"{{"guild_id":"{GUILD}",{}"#, &member[1..]),
        );
    };
    add(5, &[7], None);
    add(6, &[8], Some("2100-01-01T00:00:00+00:00"));
    add(7, &[7], Some("2100-01-01T00:00:00+00:00"));
    add(8, &[7], Some("2020-01-01T00:00:00+00:00"));
    let resolver = Resolver::new(http_with(routes.clone())).cache(cache);
    let text = ChannelId::new(TEXT).unwrap();
    let of = async |user| {
        resolver
            .permissions_in(guild(), UserId::new(user).unwrap(), text)
            .await
            .unwrap()
    };

    assert_eq!(of(5).await, VIEW_AND_SEND);
    assert_eq!(
        of(6).await,
        Permissions::all(),
        "administrators are exempt from timeouts"
    );
    assert_eq!(
        of(7).await,
        Permissions::VIEW_CHANNEL,
        "a timed-out member only views"
    );
    assert_eq!(of(8).await, VIEW_AND_SEND, "a timeout in the past is over");
    assert!(
        routes.asked().is_empty(),
        "no request: {:?}",
        routes.asked()
    );
}

#[tokio::test]
async fn permissions_fall_back_to_discord_for_missing_pieces() {
    let routes = Arc::new(Routes::default());
    let guild_body = FIXTURE.replacen(
        "\n  \"roles\": [],",
        &format!(
            "\n  \"roles\": [{},{},{}],",
            role_with(GUILD, VIEW_AND_SEND),
            role_with(7, Permissions::empty()),
            role_with(8, Permissions::ADMINISTRATOR)
        ),
        1,
    );
    routes.answer(&format!("/guilds/{GUILD}"), guild_body);
    routes.answer(
        &format!("/guilds/{GUILD}/members/9"),
        member_with(9, &[7], None),
    );
    routes.answer(
        &format!("/guilds/{GUILD}/members/10"),
        member_with(10, &[8], None),
    );
    // The text channel denies sending to role 7.
    routes.answer(
        &format!("/channels/{TEXT}"),
        format!(
            r#"{{"id":"{TEXT}","guild_id":"{GUILD}","type":0,"name":"general","position":0,"flags":0,"permission_overwrites":[{{"id":"7","type":0,"allow":"0","deny":"2048"}}]}}"#
        ),
    );
    let private = THREAD + 1;
    routes.answer(
        &format!("/channels/{private}"),
        thread_json(private).replace(r#""type":11"#, r#""type":12"#),
    );
    // No cache: every piece is fetched.
    let resolver = Resolver::new(http_with(routes.clone()));
    let of = async |user, channel| {
        resolver
            .permissions_in(
                guild(),
                UserId::new(user).unwrap(),
                ChannelId::new(channel).unwrap(),
            )
            .await
    };

    assert_eq!(of(9, TEXT).await.unwrap(), Permissions::VIEW_CHANNEL);
    assert_eq!(of(10, TEXT).await.unwrap(), Permissions::all());
    // User 9 is not a member of the private thread (Discord answers
    // 404), so it may do nothing there.
    assert_eq!(of(9, private).await.unwrap(), Permissions::empty());
    let asked = routes.asked();
    assert!(
        asked.contains(&format!("/api/v10/channels/{private}/thread-members/9")),
        "{asked:?}"
    );
    // An administrator needs no thread membership.
    assert_eq!(of(10, private).await.unwrap(), Permissions::all());
    assert!(
        of(11, TEXT).await.unwrap_err().is_not_found(),
        "not a member"
    );
}

#[tokio::test]
async fn a_failing_store_falls_back_to_discord() {
    let (resolver, _, discord, store) = setup(true);
    let role = resolver
        .role(guild(), RoleId::new(5).unwrap())
        .await
        .unwrap();
    assert_eq!(role.id.get(), 5);
    assert_eq!(store.asked.load(Ordering::SeqCst), 1);
    assert_eq!(discord.paths.lock().unwrap().len(), 1);
}

/// A worker without the guild reads it from the projection another
/// process wrote, against a real Redis (`RDA_TEST_REDIS_URL`).
#[cfg(all(feature = "redis", not(target_arch = "wasm32")))]
#[tokio::test]
async fn a_worker_reads_what_the_projection_holds() {
    use rda_redis::{RedisCacheProjection, RedisStore};

    let Some(url) = crate::test_redis::url() else {
        return;
    };
    let prefix = crate::test_redis::prefix("resolve");
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    // The keys expire a minute after the test.
    let writer = RedisCacheProjection::new(store.clone()).ttl(std::time::Duration::from_secs(60));
    let event =
        DispatchEvent::from_json(EventKind::GuildCreate, &mut FIXTURE.as_bytes().to_vec()).unwrap();
    writer
        .apply(&[(&event, rda_cache::EventPosition::new(1, 1))])
        .await
        .unwrap();

    let discord = Arc::new(Discord::default());
    let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
    let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
        .transport(discord.clone())
        .build(&runtime, Arc::new(rda_rt::tokio::RealClock::new()))
        .unwrap();
    // An empty local cache: this worker does not hold the guild.
    let resolver = Resolver::new(http)
        .cache(Arc::new(Cache::new()))
        .external(Arc::new(RedisCacheProjection::new(store)));
    let text = resolver
        .channel(ChannelId::new(TEXT).unwrap())
        .await
        .unwrap();
    assert_eq!(text.guild_id, guild());
    let projected = resolver.guild(guild()).await.unwrap();
    assert_eq!(projected.id, guild());
    let thread = resolver
        .thread(ChannelId::new(THREAD).unwrap())
        .await
        .unwrap();
    assert_eq!(thread.guild_id, guild());
    assert!(discord.paths.lock().unwrap().is_empty(), "no REST request");
    crate::test_redis::delete_keys(&url, &prefix).await;
}

/// A resolver with no local cache, asking a mock Discord that knows the
/// guild (roles @everyone and 7), the text channel and every member,
/// on a test clock.
fn uncached() -> (
    Resolver,
    rda_test::mock::MockDiscord,
    rda_rt::test::TestClock,
) {
    use rda_http::route::Method;
    use rda_test::mock::{MockDiscord, MockResponse};

    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/guilds/{guild_id}",
        MockResponse::json(200, guild_json()),
    );
    discord.respond_always(
        Method::Get,
        "/channels/{channel_id}",
        MockResponse::json(
            200,
            format!(
                r#"{{"id":"{TEXT}","guild_id":"{GUILD}","type":0,"name":"general","position":0,"flags":0,"permission_overwrites":[],"nsfw":false,"parent_id":null,"topic":null,"rate_limit_per_user":0,"last_message_id":null}}"#
            ),
        ),
    );
    discord.respond_always(
        Method::Get,
        "/guilds/{guild_id}/members/{user_id}",
        MockResponse::json(200, member_with(5, &[7], None)),
    );
    let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
    let runtime = rda_rt::tokio::TokioRuntime::new(rda_rt::tokio::TaskTracker::new());
    let (http, _limiter) = Http::builder(rda_model::secret::Token::new("token").unwrap())
        .transport(discord.transport())
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    (Resolver::new(http), discord, clock)
}

fn requests(discord: &rda_test::mock::MockDiscord, template: &str) -> usize {
    discord
        .calls_to(rda_http::route::Method::Get, template)
        .len()
}

#[tokio::test(start_paused = true)]
async fn an_uncached_guild_is_fetched_once_until_its_time_is_up() {
    let (resolver, discord, clock) = uncached();
    let first = resolver.guild(guild()).await.unwrap();
    let second = resolver.guild(guild()).await.unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(requests(&discord, "/guilds/{guild_id}"), 1);
    // A role of the remembered guild needs no request either.
    let role = resolver
        .role(guild(), RoleId::new(7).unwrap())
        .await
        .unwrap();
    assert_eq!(role.name.as_ref(), "r7");
    assert!(
        discord
            .calls()
            .iter()
            .all(|call| !call.route().contains("roles"))
    );

    clock.advance(RestMemo::DEFAULT_TTL).await;
    resolver.guild(guild()).await.unwrap();
    assert_eq!(requests(&discord, "/guilds/{guild_id}"), 2, "expired");
}

#[tokio::test(start_paused = true)]
async fn permission_checks_in_an_uncached_guild_reuse_the_guild_and_channel() {
    let (resolver, discord, _clock) = uncached();
    let text = ChannelId::new(TEXT).unwrap();
    for _ in 0..3 {
        resolver
            .permissions_in(guild(), UserId::new(5).unwrap(), text)
            .await
            .unwrap();
    }
    assert_eq!(requests(&discord, "/guilds/{guild_id}"), 1);
    assert_eq!(requests(&discord, "/channels/{channel_id}"), 1);
    // Members are not remembered.
    assert_eq!(
        requests(&discord, "/guilds/{guild_id}/members/{user_id}"),
        3
    );
}

#[tokio::test(start_paused = true)]
async fn a_disabled_memo_asks_discord_every_time() {
    let (resolver, discord, _clock) = uncached();
    let resolver = resolver.memo(Arc::new(RestMemo::disabled()));
    resolver.guild(guild()).await.unwrap();
    resolver.guild(guild()).await.unwrap();
    assert_eq!(requests(&discord, "/guilds/{guild_id}"), 2);
}

/// Discord with answers that wait until the gate opens.
struct Held {
    routes: Routes,
    gate: Arc<tokio::sync::Semaphore>,
}

impl Transport for Held {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, std::result::Result<http::Response<Bytes>, TransportError>> {
        let answer = self.routes.send(request);
        let gate = Arc::clone(&self.gate);
        Box::pin(async move {
            gate.acquire().await.unwrap().forget();
            answer.await
        })
    }
}

#[tokio::test(start_paused = true)]
async fn an_answer_shared_with_a_request_from_before_a_change_is_not_kept() {
    let discord = Arc::new(Held {
        routes: Routes::default(),
        gate: Arc::new(tokio::sync::Semaphore::new(0)),
    });
    discord
        .routes
        .answer(&format!("/guilds/{GUILD}"), guild_json());
    let resolver = Resolver::new(http_with(discord.clone()));

    let before = resolver.guild(guild());
    let after = async {
        while discord.routes.asked().is_empty() {
            tokio::task::yield_now().await;
        }
        // A role changes while the first request is on its way.
        resolver.memo.forget_guild_structure(guild());
        let lookup = resolver.guild(guild());
        let open = async {
            for _ in 0..50 {
                tokio::task::yield_now().await;
            }
            discord.gate.add_permits(10);
        };
        tokio::join!(lookup, open).0
    };
    let (before, after) = tokio::join!(before, after);
    before.unwrap();
    after.unwrap();
    assert_eq!(discord.routes.asked().len(), 1, "one request for both");

    resolver.guild(guild()).await.unwrap();
    assert_eq!(discord.routes.asked().len(), 2, "the old answer is gone");
    resolver.guild(guild()).await.unwrap();
    assert_eq!(discord.routes.asked().len(), 2, "the new one is kept");
}

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
#[tokio::test(start_paused = true)]
async fn role_and_channel_events_make_the_memo_forget() {
    use rda_base::time::Mono;
    use rda_gateway::dispatch::{Dispatch, Envelope, Overflow, Payload};

    /// Takes every event.
    struct Accept;

    impl Dispatch for Accept {
        fn try_dispatch(&self, _: Envelope) -> std::result::Result<(), Overflow> {
            Ok(())
        }
    }

    let (resolver, discord, _clock) = uncached();
    let memo = Arc::new(RestMemo::default());
    let resolver = resolver.memo(Arc::clone(&memo));
    let invalidation = MemoInvalidation {
        memo,
        inner: Arc::new(Accept),
    };
    let dispatch = |kind, json: String| {
        let event = DispatchEvent::from_json(kind, &mut json.into_bytes()).unwrap();
        invalidation
            .try_dispatch(Envelope::new(0, Mono::ZERO, Payload::Event(event)))
            .unwrap();
    };
    let text = ChannelId::new(TEXT).unwrap();
    resolver.guild(guild()).await.unwrap();
    resolver.channel(text).await.unwrap();

    dispatch(
        EventKind::GuildRoleUpdate,
        format!(r#"{{"guild_id":"{GUILD}","role":{}}}"#, role_json(7)),
    );
    resolver.guild(guild()).await.unwrap();
    resolver.channel(text).await.unwrap();
    assert_eq!(requests(&discord, "/guilds/{guild_id}"), 2, "role changed");
    assert_eq!(
        requests(&discord, "/channels/{channel_id}"),
        1,
        "the channel stays"
    );

    dispatch(
        EventKind::ChannelUpdate,
        format!(
            r#"{{"id":"{TEXT}","guild_id":"{GUILD}","type":0,"name":"renamed","position":0,"flags":0,"permission_overwrites":[],"nsfw":false,"parent_id":null,"topic":null,"rate_limit_per_user":0,"last_message_id":null}}"#
        ),
    );
    resolver.channel(text).await.unwrap();
    assert_eq!(
        requests(&discord, "/channels/{channel_id}"),
        2,
        "channel changed"
    );
    resolver.guild(guild()).await.unwrap();
    assert_eq!(
        requests(&discord, "/guilds/{guild_id}"),
        2,
        "the guild stays"
    );

    dispatch(
        EventKind::GuildEmojisUpdate,
        format!(r#"{{"guild_id":"{GUILD}","emojis":[{}]}}"#, emoji_json(31)),
    );
    resolver.guild(guild()).await.unwrap();
    assert_eq!(
        requests(&discord, "/guilds/{guild_id}"),
        3,
        "emojis changed"
    );
    dispatch(
        EventKind::GuildStickersUpdate,
        format!(r#"{{"guild_id":"{GUILD}","stickers":[]}}"#),
    );
    resolver.guild(guild()).await.unwrap();
    assert_eq!(
        requests(&discord, "/guilds/{guild_id}"),
        4,
        "stickers changed"
    );
}

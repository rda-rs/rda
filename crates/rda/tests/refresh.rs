//! `helpers::refresh_guild` against a fake Discord REST API.

use std::sync::Arc;

use rda::helpers::refresh_guild;
use rda_base::time::Wall;
use rda_cache::{Cache, GuildCacheState};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const GUILD: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");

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

fn apply(cache: &Cache, kind: EventKind, json: &str) {
    cache.apply(&DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap());
}

#[tokio::test(start_paused = true)]
async fn a_suspect_guild_is_refetched_and_ready_again() {
    let discord = MockDiscord::new();
    let renamed = GUILD.replacen("Discord Testers", "Fetched", 1);
    discord.respond(
        Method::Get,
        "/guilds/{guild_id}",
        MockResponse::json(200, renamed),
    );
    discord.respond(
        Method::Get,
        "/guilds/{guild_id}/channels",
        MockResponse::json(
            200,
            r#"[{"id":"7","guild_id":"197038439483310086","type":0,"name":"new","position":0,"flags":0}]"#,
        ),
    );
    discord.respond(
        Method::Get,
        "/guilds/{guild_id}/threads/active",
        MockResponse::json(200, r#"{"threads":[],"members":[],"has_more":false}"#),
    );
    let member = r#"{"user":{"id":"80351110224678912","username":"bot","discriminator":"0"},"roles":[],"joined_at":"2026-01-02T03:04:05.678+00:00","deaf":false,"mute":false,"flags":0,"pending":false}"#;
    discord.respond(
        Method::Get,
        "/guilds/{guild_id}/members/{user_id}",
        MockResponse::json(200, member),
    );
    discord.respond(
        Method::Get,
        "/guilds/{guild_id}/voice-states/@me",
        MockResponse::json(
            200,
            r#"{"guild_id":"197038439483310086","channel_id":"5","user_id":"80351110224678912","session_id":"s","deaf":false,"mute":false,"self_deaf":true,"self_mute":false,"self_video":false,"suppress":false,"request_to_speak_timestamp":null}"#,
        ),
    );

    let cache = Cache::new();
    apply(
        &cache,
        EventKind::Ready,
        r#"{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[],"user":{"id":"80351110224678912","username":"bot","discriminator":"0","global_name":null,"avatar":null},"application":{"id":"1","flags":0}}"#,
    );
    apply(&cache, EventKind::GuildCreate, GUILD);
    let id = GuildId::new(197_038_439_483_310_086).unwrap();
    cache.mark_suspect(id);

    refresh_guild(&client(&discord), &cache, id).await.unwrap();
    assert_eq!(discord.calls().len(), 5);
    cache.run_commands(0);
    let guild = cache.guild(id).unwrap();
    assert_eq!(guild.state(), GuildCacheState::Partial);
    let structure = guild.structure();
    assert_eq!(structure.name(), "Fetched");
    assert!(structure.channel(ChannelId::new(7).unwrap()).is_some());
    assert!(cache.current_member(id).is_some());
    let bot = UserId::new(80_351_110_224_678_912).unwrap();
    let voice = guild.voice_state(bot).expect("the bot's voice state");
    assert_eq!(voice.channel_id, ChannelId::new(5));
}

#[tokio::test(start_paused = true)]
async fn a_bot_in_no_voice_channel_and_a_failed_voice_request_do_not_stop_a_refresh() {
    let discord = MockDiscord::new();
    let ok = |body: &str| MockResponse::json(200, body.to_owned());
    discord.respond_always(Method::Get, "/guilds/{guild_id}", ok(GUILD));
    discord.respond_always(Method::Get, "/guilds/{guild_id}/channels", ok("[]"));
    discord.respond_always(
        Method::Get,
        "/guilds/{guild_id}/threads/active",
        ok(r#"{"threads":[],"members":[],"has_more":false}"#),
    );
    discord.respond_always(
        Method::Get,
        "/guilds/{guild_id}/members/{user_id}",
        ok(r#"{"user":{"id":"80351110224678912","username":"bot","discriminator":"0"},"roles":[],"joined_at":"2026-01-02T03:04:05.678+00:00","deaf":false,"mute":false,"flags":0,"pending":false}"#),
    );
    discord.respond(
        Method::Get,
        "/guilds/{guild_id}/voice-states/@me",
        MockResponse::error(404, 10065, "Unknown Voice State"),
    );
    discord.respond(
        Method::Get,
        "/guilds/{guild_id}/voice-states/@me",
        MockResponse::error(403, 50001, "Missing Access"),
    );

    let cache = Cache::new();
    apply(
        &cache,
        EventKind::Ready,
        r#"{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[],"user":{"id":"80351110224678912","username":"bot","discriminator":"0","global_name":null,"avatar":null},"application":{"id":"1","flags":0}}"#,
    );
    apply(&cache, EventKind::GuildCreate, GUILD);
    let id = GuildId::new(197_038_439_483_310_086).unwrap();
    let bot = UserId::new(80_351_110_224_678_912).unwrap();
    apply(
        &cache,
        EventKind::VoiceStateUpdate,
        r#"{"guild_id":"197038439483310086","channel_id":"5","user_id":"80351110224678912","session_id":"s","deaf":false,"mute":false,"self_deaf":false,"self_mute":false,"self_video":false,"suppress":false,"request_to_speak_timestamp":null}"#,
    );
    let http = client(&discord);

    // Unknown Voice State: the bot left voice, so its state goes.
    cache.mark_suspect(id);
    refresh_guild(&http, &cache, id).await.unwrap();
    cache.run_commands(0);
    let guild = cache.guild(id).unwrap();
    assert_eq!(guild.state(), GuildCacheState::Partial);
    assert!(guild.voice_state(bot).is_none());

    // Any other failure of that request keeps the cache's copy and the
    // rest of the refresh.
    apply(
        &cache,
        EventKind::VoiceStateUpdate,
        r#"{"guild_id":"197038439483310086","channel_id":"5","user_id":"80351110224678912","session_id":"s","deaf":false,"mute":false,"self_deaf":false,"self_mute":false,"self_video":false,"suppress":false,"request_to_speak_timestamp":null}"#,
    );
    cache.mark_suspect(id);
    refresh_guild(&http, &cache, id).await.unwrap();
    cache.run_commands(0);
    assert_eq!(guild.state(), GuildCacheState::Partial);
    assert!(guild.voice_state(bot).is_some());
}

#[tokio::test(start_paused = true)]
async fn a_failed_request_queues_nothing() {
    let discord = MockDiscord::new();
    let cache = Cache::new();
    let id = GuildId::new(1).unwrap();
    let error = refresh_guild(&client(&discord), &cache, id)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("REST"), "{error}");
}

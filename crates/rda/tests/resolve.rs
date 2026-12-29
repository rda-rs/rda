//! The resolver chain as handlers see it: `ctx.resolve()` and a
//! `Resolver` parameter ask the client's cache, then the external store
//! given to the router, then a fake Discord REST API.
#![cfg(all(feature = "gateway", feature = "cache", not(target_arch = "wasm32")))]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use rda::__private::{InteractionWorker, WorkerConfig};
use rda::interaction::ctx::Ctx;
use rda::interaction::router::Router;
use rda::resolve::Resolver;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};
use rda_cache::{Cache, ExternalStore, ExternalStoreError};
use rda_gateway::shard::interaction::InteractionFrame;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::guild::{Emoji, Guild, GuildChannel, GuildMember, GuildRole};
use rda_model::id::{ChannelId, EmojiId, GuildId, RoleId, StickerId, UserId};
use rda_model::secret::Token;
use rda_model::voice::VoiceState;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
const GUILD: u64 = 197_038_439_483_310_086;
const TEXT: u64 = 41_771_983_423_143_937;
const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
const ROLE: &str = "/guilds/{guild_id}/roles/{role_id}";
const THREAD: u64 = 41_771_983_423_143_939;
const STICKER: &str = "/guilds/{guild_id}/stickers/{sticker_id}";
const VOICE_STATE: &str = "/guilds/{guild_id}/voice-states/{user_id}";

fn role_json(id: u64, name: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":1,"permissions":"0","managed":false,"mentionable":false,"flags":0}}"#
    )
}

/// Has role 5 and emoji 30 only, and counts the questions.
#[derive(Default)]
struct Projection {
    asked: Arc<AtomicUsize>,
}

impl ExternalStore for Projection {
    fn guild(&self, _: GuildId) -> BoxFuture<'_, Result<Option<Guild>, ExternalStoreError>> {
        Box::pin(async { Ok(None) })
    }

    fn channel(
        &self,
        _: ChannelId,
    ) -> BoxFuture<'_, Result<Option<GuildChannel>, ExternalStoreError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(None) })
    }

    fn role(
        &self,
        _: GuildId,
        role: RoleId,
    ) -> BoxFuture<'_, Result<Option<GuildRole>, ExternalStoreError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            Ok((role.get() == 5).then(|| {
                rda_model::json::from_slice(&mut role_json(5, "projected").into_bytes()).unwrap()
            }))
        })
    }

    fn member(
        &self,
        _: GuildId,
        _: UserId,
    ) -> BoxFuture<'_, Result<Option<GuildMember>, ExternalStoreError>> {
        Box::pin(async { Ok(None) })
    }

    fn emoji(
        &self,
        _: GuildId,
        emoji: EmojiId,
    ) -> BoxFuture<'_, Result<Option<Emoji>, ExternalStoreError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        let json = format!(
            r#"{{"id":"{emoji}","name":"projected","roles":[],"require_colons":true,"managed":false,"animated":false,"available":true}}"#
        );
        Box::pin(async move {
            Ok((emoji.get() == 30)
                .then(|| rda_model::json::from_slice(&mut json.into_bytes()).unwrap()))
        })
    }

    fn voice_state(
        &self,
        _: GuildId,
        _: UserId,
    ) -> BoxFuture<'_, Result<Option<VoiceState>, ExternalStoreError>> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Ok(None) })
    }
}

/// Names a cached thread, a projected emoji, a sticker only Discord has
/// and a voice channel
#[rda::command]
async fn expressions(ctx: Ctx, resolver: Resolver) -> rda::Result {
    let guild = GuildId::new(GUILD).unwrap();
    let thread = resolver.thread(ChannelId::new(THREAD).unwrap()).await?;
    let emoji = ctx
        .resolve()
        .emoji(guild, EmojiId::new(30).unwrap())
        .await?;
    let sticker = resolver.sticker(guild, StickerId::new(31).unwrap()).await?;
    let voice = resolver
        .voice_state(guild, UserId::new(42).unwrap())
        .await?;
    let channel = voice.and_then(|state| state.channel_id).map(|id| id.get());
    ctx.reply(format!(
        "{} {} {} {channel:?}",
        thread.name, emoji.name, sticker.name
    ))
    .await?;
    Ok(())
}

/// Names a cached channel, a projected role and a role only Discord has
#[rda::command]
async fn names(ctx: Ctx, resolver: Resolver) -> rda::Result {
    let guild = GuildId::new(GUILD).unwrap();
    let channel = ctx.resolve().channel(ChannelId::new(TEXT).unwrap()).await?;
    let projected = resolver.role(guild, RoleId::new(5).unwrap()).await?;
    let fetched = ctx.resolve().role(guild, RoleId::new(6).unwrap()).await?;
    ctx.reply(format!(
        "{} {} {}",
        channel.name, projected.name, fetched.name
    ))
    .await?;
    Ok(())
}

fn command_frame(clock: &dyn Clock, name: &str) -> InteractionFrame {
    let frame = format!(
        r#"{{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{{"id":"8","application_id":"3",
        "token":"tok","channel_id":"10","user":{{"id":"42","username":"u","discriminator":"0"}},
        "type":2,"data":{{"id":"4","name":"{name}","type":1}}}}}}"#
    );
    InteractionFrame::new(0, Bytes::from(frame), clock.mono(), None)
}

fn cache() -> Arc<Cache> {
    let cache = Arc::new(Cache::new());
    let ready = r#"{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[],"user":{"id":"1","username":"b","discriminator":"0","global_name":null,"avatar":null},"application":{"id":"1","flags":0}}"#;
    for (kind, json) in [(EventKind::Ready, ready), (EventKind::GuildCreate, FIXTURE)] {
        cache.apply(&DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap());
    }
    cache
}

#[tokio::test(start_paused = true)]
async fn handlers_resolve_through_the_cache_the_store_and_discord() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    discord.respond(
        Method::Get,
        ROLE,
        MockResponse::json(200, role_json(6, "fetched")),
    );
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let store = Projection::default();
    let asked = Arc::clone(&store.asked);
    let cache = cache();
    let router = Router::new(Arc::clone(&clock))
        .state(Arc::clone(&cache))
        .external_store(store)
        .register(names);
    let mut config = WorkerConfig::default();
    config.auto_defer = false;
    let worker = InteractionWorker::new(http, router, Arc::clone(&clock), tracker, config);

    worker.accept(command_frame(&*clock, "names"));
    RealClock::new().sleep(Duration::from_millis(10)).await;

    let answers = discord.calls_to(Method::Post, CALLBACK);
    assert_eq!(answers.len(), 1, "one answer");
    let body = String::from_utf8(answers[0].body.to_vec()).unwrap();
    assert!(body.contains("general projected fetched"), "{body}");
    // The channel came from the cache: the store was asked for the two
    // roles only, and Discord for the role the store lacked.
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    let fetched = discord.calls_to(Method::Get, ROLE);
    assert_eq!(fetched.len(), 1);
    assert!(
        fetched[0].path_and_query.ends_with("/roles/6"),
        "{}",
        fetched[0].path_and_query
    );
    // The fetched role was offered to the cache, which took it.
    cache.run_commands(0);
    let guild = cache.guild(GuildId::new(GUILD).unwrap()).unwrap();
    assert!(guild.structure().role(RoleId::new(6).unwrap()).is_some());
}

#[tokio::test(start_paused = true)]
async fn threads_emojis_stickers_and_voice_states_resolve_in_handlers() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    discord.respond(
        Method::Get,
        STICKER,
        MockResponse::json(
            200,
            format!(
                r#"{{"id":"31","name":"fetched","tags":"x","type":2,"format_type":1,"description":null,"available":true,"guild_id":"{GUILD}"}}"#
            ),
        ),
    );
    // discord: discord-api-docs topics/opcodes-and-status-codes (10065)
    discord.respond(
        Method::Get,
        VOICE_STATE,
        MockResponse::json(404, r#"{"message":"Unknown Voice State","code":10065}"#),
    );
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let store = Projection::default();
    let asked = Arc::clone(&store.asked);
    let router = Router::new(Arc::clone(&clock))
        .state(cache())
        .external_store(store)
        .register(expressions);
    let mut config = WorkerConfig::default();
    config.auto_defer = false;
    let worker = InteractionWorker::new(http, router, Arc::clone(&clock), tracker, config);

    worker.accept(command_frame(&*clock, "expressions"));
    RealClock::new().sleep(Duration::from_millis(10)).await;

    let answers = discord.calls_to(Method::Post, CALLBACK);
    assert_eq!(answers.len(), 1, "one answer");
    let body = String::from_utf8(answers[0].body.to_vec()).unwrap();
    assert!(body.contains("a thread projected fetched None"), "{body}");
    // The thread came from the cache; the store was asked for the emoji
    // (which it had) and the voice state (which it lacked).
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert_eq!(discord.calls_to(Method::Get, STICKER).len(), 1);
    assert_eq!(discord.calls_to(Method::Get, VOICE_STATE).len(), 1);
}

/// Looks for a cached thread, a cached channel and one that is gone
#[rda::command]
async fn find(ctx: Ctx, resolver: Resolver) -> rda::Result {
    let any_channel = |id| resolver.find_any_channel(ChannelId::new(id).unwrap());
    let thread = any_channel(THREAD).await?.expect("the thread is cached");
    let channel = any_channel(TEXT).await?.expect("the channel is cached");
    let gone = any_channel(77).await?;
    ctx.reply(format!(
        "{:?} {:?} {}",
        thread.as_thread().map(|thread| thread.name.to_string()),
        channel.as_thread().map(|thread| thread.name.to_string()),
        gone.is_none()
    ))
    .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_channel_that_is_gone_is_nothing_and_not_an_error() {
    let bot = rda_test::bot::TestBot::new(|router: Router| router.state(cache()).register(find));
    // discord: topics/opcodes-and-status-codes, code 10003.
    bot.discord().respond(
        Method::Get,
        "/channels/{channel_id}",
        MockResponse::json(404, r#"{"message":"Unknown Channel","code":10003}"#),
    );
    let answer = bot.slash("find").send().await;
    answer.assert_replied_with(r#"Some("a thread") None true"#);
}

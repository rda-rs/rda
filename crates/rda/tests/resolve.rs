//! The resolver chain as handlers see it: `ctx.resolve()` and a
//! `Resolver` parameter ask the client's cache, then the external store
//! given to the router, then a fake Discord REST API.
#![cfg(all(feature = "gateway", feature = "cache", not(target_arch = "wasm32")))]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bytes::Bytes;
use rda::interaction::ctx::Ctx;
use rda::interaction::router::Router;
use rda::interaction::{InteractionWorker, WorkerConfig};
use rda::resolve::Resolver;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};
use rda_cache::{Cache, ExternalStore, ExternalStoreError};
use rda_gateway::shard::interaction::InteractionFrame;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::guild::{Guild, GuildChannel, GuildMember, GuildRole};
use rda_model::id::{ChannelId, GuildId, RoleId, UserId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
const GUILD: u64 = 197_038_439_483_310_086;
const TEXT: u64 = 41_771_983_423_143_937;
const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
const ROLE: &str = "/guilds/{guild_id}/roles/{role_id}";

fn role_json(id: u64, name: &str) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":1,"permissions":"0","managed":false,"mentionable":false,"flags":0}}"#
    )
}

/// Has role 5 only, and counts the questions.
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

fn command_frame(clock: &dyn Clock) -> InteractionFrame {
    let frame = r#"{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{"id":"8","application_id":"3",
        "token":"tok","user":{"id":"42","username":"u","discriminator":"0"},
        "type":2,"data":{"id":"4","name":"names","type":1}}}"#;
    InteractionFrame::new(0, Bytes::from_static(frame.as_bytes()), clock.mono(), None)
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

    worker.accept(command_frame(&*clock));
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

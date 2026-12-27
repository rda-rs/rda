//! `GuildLeft`: servers the bot left, also while it was offline.

#![cfg(feature = "gateway")]

use std::pin::Pin;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rda::config::{ConfigSection, GuildConfig, GuildConfigs};
use rda::http::transport::{Transport, TransportError};
use rda::prelude::*;
use rda::store::Store;
use rda_base::time::Clock as _;
use rda_rt::tokio::RealClock;
use rda_test::client::{TestClient, TestGuild};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<u64>>>);

impl Seen {
    fn take(&self) -> Vec<u64> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

async fn left(left: GuildLeft, seen: State<Seen>) -> Result {
    seen.0.0.lock().unwrap().push(left.guild_id.get());
    Ok(())
}

/// Runs the bot in `guilds`, and lets it look for servers it left.
async fn run(store: &Store, seen: &Seen, guilds: &[u64]) -> TestClient {
    over(|mock| mock, store, seen, guilds).await
}

async fn over(
    through: impl FnOnce(Arc<dyn Transport>) -> Arc<dyn Transport>,
    store: &Store,
    seen: &Seen,
    guilds: &[u64],
) -> TestClient {
    let guilds = guilds.iter().map(|id| TestGuild::new(*id));
    let build = |client: ClientBuilder| client.store(store.clone()).state(seen.clone()).on(left);
    let bot = TestClient::start_through(through, guilds, build).await;
    RealClock::new().sleep(secs(1)).await;
    bot
}

/// Answers the question which servers the bot is in; never with the status 0.
struct Answer {
    mock: Arc<dyn Transport>,
    status: u16,
    servers: String,
}

type Sent = Pin<Box<dyn Future<Output = Result<http::Response<Bytes>, TransportError>> + Send>>;

impl Transport for Answer {
    fn send(&self, request: http::Request<Bytes>) -> Sent {
        if !request.uri().path().ends_with("/users/@me/guilds") {
            return self.mock.send(request);
        }
        if self.status == 0 {
            return Box::pin(std::future::pending());
        }
        let answer = http::Response::builder()
            .status(self.status)
            .header("content-type", "application/json")
            .body(Bytes::from(self.servers.clone()))
            .unwrap();
        Box::pin(std::future::ready(Ok(answer)))
    }
}

#[rda::test]
async fn servers_left_while_offline_are_found_at_the_next_start() {
    let (store, seen) = (Store::in_memory(), Seen::default());
    let bot = run(&store, &seen, &[100, 101, 102]).await;
    // An outage is no goodbye.
    bot.dispatch("GUILD_DELETE", &json!({"id": "100", "unavailable": true}))
        .await;
    assert_eq!(
        seen.take(),
        [] as [u64; 0],
        "the first run has nothing to compare"
    );
    bot.dispatch("GUILD_DELETE", &json!({"id": "101"})).await;
    assert_eq!(seen.take(), [101]);
    bot.join(TestGuild::new(103)).await;
    bot.stop().await;

    let bot = run(&store, &seen, &[100]).await;
    let mut found = seen.take();
    found.sort_unstable();
    assert_eq!(found, [102, 103]);
    bot.stop().await;

    let bot = run(&store, &seen, &[100]).await;
    assert!(seen.take().is_empty(), "reported once");
    bot.stop().await;
}

#[rda::test]
async fn a_server_is_reported_again_until_every_handler_succeeded() {
    /// Whether the second handler works.
    #[derive(Clone, Default)]
    struct Works(Arc<Mutex<bool>>);

    async fn delete(left: GuildLeft, works: State<Works>) -> Result {
        if left.guild_id.get() == 100 && !*works.0.0.lock().unwrap() {
            return Err(Error::internal("the database is away"));
        }
        Ok(())
    }

    let (store, seen, works) = (Store::in_memory(), Seen::default(), Works::default());
    let start = async |guilds: &[u64]| {
        let build = |client: ClientBuilder| {
            let client = client.store(store.clone()).state(seen.clone());
            client.state(works.clone()).on(left).on(delete)
        };
        let bot = TestClient::start_in(guilds.iter().map(|id| TestGuild::new(*id)), build).await;
        RealClock::new().sleep(secs(1)).await;
        bot
    };
    let bot = start(&[100, 101]).await;
    for guild in ["100", "101"] {
        bot.dispatch("GUILD_DELETE", &json!({"id": guild})).await;
    }
    assert_eq!(seen.take(), [100, 101]);
    bot.stop().await;

    for (now_works, reported) in [(false, vec![100]), (true, vec![100]), (true, vec![])] {
        *works.0.lock().unwrap() = now_works;
        let bot = start(&[]).await;
        assert_eq!(seen.take(), reported, "{now_works}");
        bot.stop().await;
    }

    // Back in the server before its data could be deleted: it stays known.
    *works.0.lock().unwrap() = false;
    let bot = start(&[100]).await;
    bot.dispatch("GUILD_DELETE", &json!({"id": "100"})).await;
    bot.join(TestGuild::new(100)).await;
    bot.stop().await;
    *works.0.lock().unwrap() = true;
    seen.take();
    let bot = start(&[100]).await;
    assert!(seen.take().is_empty());
    bot.stop().await;
}

#[rda::test]
async fn the_client_always_has_the_settings_types() {
    async fn forget(left: GuildLeft, all: State<GuildConfigs>, seen: State<Seen>) -> Result {
        assert_eq!(all.names().count(), 0);
        seen.0.0.lock().unwrap().push(left.guild_id.get());
        Ok(())
    }
    let seen = Seen::default();
    let build = |client: ClientBuilder| client.state(seen.clone()).on(forget);
    let bot = TestClient::start_in([TestGuild::new(100)], build).await;
    bot.dispatch("GUILD_DELETE", &json!({"id": "100"})).await;
    assert_eq!(seen.take(), [100]);
    bot.stop().await;
}

#[rda::test]
async fn a_server_is_only_left_when_discord_confirms_it() {
    let (store, seen) = (Store::in_memory(), Seen::default());
    run(&store, &seen, &[100, 101]).await.stop().await;
    let still_in = json!([{"id": "101", "name": "Still here", "icon": null, "banner": null,
        "owner": false, "permissions": "0", "features": []}]);
    for (status, servers) in [(200, still_in.to_string()), (403, "{}".to_owned())] {
        let through = |mock| {
            Arc::new(Answer {
                mock,
                status,
                servers,
            }) as Arc<dyn Transport>
        };
        let bot = over(through, &store, &seen, &[100]).await;
        assert!(seen.take().is_empty(), "{status}");
        bot.stop().await;
    }
    let bot = run(&store, &seen, &[100]).await;
    assert_eq!(seen.take(), [101]);
    bot.stop().await;
}

#[rda::test]
async fn a_shutdown_does_not_wait_for_the_question() {
    let (store, seen) = (Store::in_memory(), Seen::default());
    run(&store, &seen, &[101]).await.stop().await;
    let through = |mock| {
        Arc::new(Answer {
            mock,
            status: 0,
            servers: String::new(),
        }) as Arc<dyn Transport>
    };
    // 102 is new, and stored although the check for 101 is not over.
    let bot = over(through, &store, &seen, &[102]).await;
    let clock = RealClock::new();
    let start = clock.mono();
    bot.stop().await;
    assert!(clock.mono().saturating_duration_since(start) < secs(1));
    assert!(seen.take().is_empty());

    let bot = run(&store, &seen, &[]).await;
    let mut found = seen.take();
    found.sort_unstable();
    assert_eq!(found, [101, 102]);
    bot.stop().await;
}

#[rda::test]
async fn it_works_without_a_store_while_the_bot_runs() {
    let seen = Seen::default();
    let build = |client: ClientBuilder| client.state(seen.clone()).on(left);
    let bot = TestClient::start_in([TestGuild::new(100)], build).await;
    bot.dispatch("GUILD_DELETE", &json!({"id": "100"})).await;
    assert_eq!(seen.take(), [100]);
    bot.stop().await;
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Welcome {
    on: bool,
}

impl ConfigSection for Welcome {
    const NAME: &'static str = "welcome";
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct Logging {
    on: bool,
}

impl ConfigSection for Logging {
    const NAME: &'static str = "logging";
}

struct Logs;

impl Plugin for Logs {
    fn name(&self) -> &'static str {
        "logs"
    }

    fn build(self, app: &mut App) -> Result {
        app.guild_config::<Logging>();
        Ok(())
    }
}

#[rda::test]
async fn the_settings_of_the_bot_and_its_plugins_are_deleted_together() {
    async fn forget(left: GuildLeft, all: State<GuildConfigs>, store: State<Store>) -> Result {
        assert_eq!(all.names().collect::<Vec<_>>(), ["welcome", "logging"]);
        all.delete(&store, left.guild_id).await?;
        Ok(())
    }
    let store = Store::in_memory();
    let guild = GuildId::new(100).unwrap();
    let mut welcome = GuildConfig::<Welcome>::load(&store, guild).await.unwrap();
    welcome.update(|welcome| welcome.on = true).await.unwrap();
    let mut logging = GuildConfig::<Logging>::load(&store, guild).await.unwrap();
    logging.update(|logging| logging.on = true).await.unwrap();

    let build = |client: ClientBuilder| {
        let client = client.store(store.clone()).guild_config::<Welcome>();
        client.plugin(Logs).on(forget)
    };
    let bot = TestClient::start_in([TestGuild::new(100)], build).await;
    bot.dispatch("GUILD_DELETE", &json!({"id": "100"})).await;
    assert!(
        !GuildConfig::<Welcome>::load(&store, guild)
            .await
            .unwrap()
            .on
    );
    assert!(
        !GuildConfig::<Logging>::load(&store, guild)
            .await
            .unwrap()
            .on
    );
    bot.stop().await;
}

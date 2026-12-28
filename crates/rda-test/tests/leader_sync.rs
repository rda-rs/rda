//! Leader-only command sync: of several clients sharing a store, only the
//! one holding the lease syncs; the others take the IDs it recorded.

#![cfg(feature = "gateway")]

use std::sync::Arc;
use std::time::Duration;

use rda::client::{Client, ClientBuilder, CommandSyncPolicy};
use rda::prelude::*;
use rda::store::Store;
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::command::CommandKind;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::{Connection, FakeGateway};
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(30);
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;
const COMMANDS: &str = "/applications/{application_id}/commands";
/// What Discord answers to the bulk overwrite: `ping` with ID 77.
// discord: interactions/application-commands.mdx, "Application Command
// Object".
const REGISTERED: &str = r#"[{"id": "77", "application_id": "3", "version": "1", "type": 1,
    "name": "ping", "description": "Checks the latency", "default_member_permissions": null,
    "nsfw": false}]"#;

/// Checks the latency
#[command]
async fn ping(ctx: Ctx) -> Result {
    ctx.reply("pong").await?;
    Ok(())
}

/// Shows the bot's details
#[command]
async fn info(ctx: Ctx) -> Result {
    ctx.reply("a bot").await?;
    Ok(())
}

/// One process of the bot.
struct Process {
    client: Client,
    task: JoinHandle<rda::Result>,
    stop: oneshot::Sender<()>,
    discord: MockDiscord,
    _gateway: FakeGateway,
    _connection: Connection,
}

impl Process {
    async fn stop(self) {
        let _ = self.stop.send(());
        let result = timeout(LIMIT, self.task).await.unwrap().unwrap();
        assert!(result.is_ok(), "{:?}", result.err().map(|e| e.to_string()));
    }

    /// The command requests this process sent.
    fn command_calls(&self) -> (usize, usize) {
        (
            self.discord.calls_to(Method::Get, COMMANDS).len(),
            self.discord.calls_to(Method::Put, COMMANDS).len(),
        )
    }
}

fn builder(store: &Store) -> ClientBuilder {
    let builder = Client::builder(Token::new("test.token").unwrap())
        .store(store.clone())
        .command_sync(CommandSyncPolicy::leader(store.lease("command-sync")));
    #[cfg(feature = "cache")]
    let builder = builder.without_cache();
    builder
}

/// Starts `client` against its own mock Discord and waits until it has
/// done its command sync (it connects to the gateway after it).
async fn start(client: Client) -> Process {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond_always(Method::Get, COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(Method::Put, COMMANDS, MockResponse::json(200, REGISTERED));
    // discord: developers/events/gateway.mdx, "Get Gateway Bot" response shape.
    let bot_gateway = format!(
        r#"{{"url": "{}", "shards": 1, "session_start_limit":
            {{"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 1}}}}"#,
        gateway.url()
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, bot_gateway),
    );
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("test.token").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn({
        let client = client.clone();
        async move {
            rda::__private::serve_client(&client, http, tracker, async {
                let _ = stopped.await;
            })
            .await
        }
    });
    let connection = timeout(LIMIT, gateway.accept())
        .await
        .expect("the client connects after its command sync")
        .unwrap();
    Process {
        client,
        task,
        stop,
        discord,
        _gateway: gateway,
        _connection: connection,
    }
}

fn store() -> Store {
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    Store::in_memory_with_clock(clock)
}

#[tokio::test]
async fn only_the_lease_holder_syncs() {
    let store = store();
    let leader = start(builder(&store).commands(ping).build().unwrap()).await;
    assert_eq!(
        leader.command_calls(),
        (1, 1),
        "the leader fetches and overwrites"
    );
    let follower = start(builder(&store).commands(ping).build().unwrap()).await;
    assert_eq!(
        follower.command_calls(),
        (0, 0),
        "the follower neither fetches nor overwrites"
    );
    let id = follower
        .client
        .command_ids()
        .get(CommandKind::Slash, "ping")
        .expect("the follower took the IDs the leader recorded");
    assert_eq!(id.get(), 77);
    leader.stop().await;
    follower.stop().await;
}

#[tokio::test]
async fn changed_commands_are_synced_despite_an_old_lease() {
    let store = store();
    let old = start(builder(&store).commands(ping).build().unwrap()).await;
    // A new version with another command set takes its own lease.
    let new = start(builder(&store).commands((ping, info)).build().unwrap()).await;
    assert_eq!(new.command_calls(), (1, 1), "the new version syncs");
    old.stop().await;
    new.stop().await;
}

#[tokio::test]
async fn every_process_syncs_by_default() {
    let store = store();
    let every = |store: &Store| {
        builder(store)
            .command_sync(CommandSyncPolicy::every_start())
            .commands(ping)
            .build()
            .unwrap()
    };
    let one = start(every(&store)).await;
    let two = start(every(&store)).await;
    assert_eq!(one.command_calls(), (1, 1));
    assert_eq!(two.command_calls(), (1, 1));
    one.stop().await;
    two.stop().await;
}

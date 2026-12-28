//! What happens between the start of a client and its first shard: a stop
//! that comes then ends the run at once, whatever way a run ends its tasks
//! end with it, and processes that share a command sync lease leave the
//! commands of the version that started last.
#![cfg(all(
    feature = "gateway",
    feature = "framework",
    not(target_arch = "wasm32")
))]
// The tests wait in real time for the client they run.
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::time::Duration;

use rda::client::{Client, ClientBuilder, CommandSyncPolicy};
use rda::prelude::*;
use rda::store::Store;
use rda_base::time::Clock;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(20);

/// Much longer than a test waits: a request that never ends in time.
const NEVER: Duration = Duration::from_secs(600);

const ME: &str = "/applications/@me";
const GLOBAL: &str = "/applications/{application_id}/commands";

const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 0, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": []}"#;

/// Checks that the bot is alive
#[command]
async fn ping(ctx: Ctx) -> Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

/// Shows details about the bot
#[command]
async fn info(ctx: Ctx) -> Result {
    ctx.reply("A bot").await?;
    Ok(())
}

fn builder() -> ClientBuilder {
    Client::builder(Token::new("abc.def").unwrap())
}

/// A client that syncs its commands under the lease of a deployment.
fn leading(store: &Store) -> ClientBuilder {
    builder()
        .store(store.clone())
        .command_sync(CommandSyncPolicy::leader(store.lease("command-sync")))
}

fn memory() -> Store {
    Store::in_memory_with_clock(Arc::new(RealClock::new()))
}

/// A REST client whose tasks belong to `tracker`.
fn http(discord: &MockDiscord, tracker: &TaskTracker) -> Http {
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let (http, _limiter) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&TokioRuntime::new(tracker.clone()), clock)
        .unwrap();
    http
}

/// Runs `client` until it stops by itself, which it does at the gateway's
/// address: no test answers that request.
async fn run(discord: &MockDiscord, client: &Client) {
    let http = http(discord, &TaskTracker::new());
    let run = client.run_with_http(http, std::future::pending());
    timeout(LIMIT, run).await.unwrap().unwrap_err();
}

/// Runs `client` and stops it once Discord got `calls` requests; it must
/// end soon, without an error.
async fn stop_after(discord: &MockDiscord, client: &Client, calls: usize) {
    let http = http(discord, &TaskTracker::new());
    let run = client.run_with_http(http, discord.wait_for_calls(calls));
    timeout(LIMIT, run)
        .await
        .expect("the stop signal ends the run")
        .expect("a clean stop");
}

fn discord() -> MockDiscord {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, ME, MockResponse::json(200, APPLICATION));
    discord
}

fn synced(discord: &MockDiscord) -> Vec<String> {
    discord
        .calls_to(Method::Put, GLOBAL)
        .iter()
        .map(|call| call.json()[0]["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_stop_while_the_application_is_read_ends_the_run() {
    let discord = MockDiscord::new();
    let slow = MockResponse::json(200, APPLICATION).delay(NEVER);
    discord.respond_always(Method::Get, ME, slow);
    stop_after(&discord, &builder().build().unwrap(), 1).await;

    // So does a shutdown from the program.
    let client = builder().build().unwrap();
    let http = http(&discord, &TaskTracker::new());
    let stopping = async {
        discord.wait_for_calls(2).await;
        client.shutdown();
    };
    let run = client.run_with_http(http, std::future::pending());
    let (result, ()) = timeout(LIMIT, async { tokio::join!(run, stopping) })
        .await
        .expect("the shutdown ends the run");
    result.expect("a clean stop");
}

#[tokio::test]
async fn a_stop_during_the_command_sync_leaves_the_sync_to_the_next_start() {
    let discord = discord();
    let slow = MockResponse::json(200, "[]").delay(NEVER);
    discord.respond(Method::Get, GLOBAL, slow);
    discord.respond_always(Method::Get, GLOBAL, MockResponse::json(200, "[]"));
    discord.respond_always(Method::Put, GLOBAL, MockResponse::json(200, "[]"));
    let store = memory();
    let client = || leading(&store).commands(ping).build().unwrap();
    stop_after(&discord, &client(), 2).await;
    assert!(synced(&discord).is_empty());
    run(&discord, &client()).await;
    assert_eq!(synced(&discord), ["ping"]);
}

#[tokio::test]
async fn a_failed_start_ends_the_tasks_of_the_run() {
    let discord = MockDiscord::new();
    // The application cannot be read.
    let client = builder().build().unwrap();
    let tracker = TaskTracker::new();
    let run = rda::__private::serve_client(
        &client,
        http(&discord, &tracker),
        tracker.clone(),
        std::future::pending(),
    );
    timeout(LIMIT, run).await.unwrap().unwrap_err();
    assert!(tracker.cancellation().is_cancelled());
    assert!(tracker.is_empty(), "{tracker:?}");
}

#[tokio::test]
async fn going_back_to_the_last_version_brings_its_commands_back() {
    let discord = discord();
    discord.respond_always(Method::Get, GLOBAL, MockResponse::json(200, "[]"));
    discord.respond_always(Method::Put, GLOBAL, MockResponse::json(200, "[]"));
    let store = memory();
    let old = || leading(&store).commands(ping).build().unwrap();
    let new = || leading(&store).commands(info).build().unwrap();
    run(&discord, &old()).await;
    run(&discord, &old()).await;
    assert_eq!(synced(&discord), ["ping"], "one sync per version");
    run(&discord, &new()).await;
    run(&discord, &new()).await;
    run(&discord, &old()).await;
    run(&discord, &old()).await;
    assert_eq!(synced(&discord), ["ping", "info", "ping"]);
}

#[tokio::test]
async fn two_versions_that_start_together_sync_one_after_the_other() {
    let discord = discord();
    discord.respond_always(Method::Get, GLOBAL, MockResponse::json(200, "[]"));
    let slow = MockResponse::json(200, "[]").delay(Duration::from_millis(300));
    discord.respond_always(Method::Put, GLOBAL, slow);
    let store = memory();
    let (old, new) = (
        leading(&store).commands(ping).build().unwrap(),
        leading(&store).commands(info).build().unwrap(),
    );
    tokio::join!(run(&discord, &old), run(&discord, &new));
    let order: Vec<_> = discord
        .routes()
        .into_iter()
        .filter(|route| route.ends_with("/commands"))
        .collect();
    assert_eq!(order.len(), 4, "{order:?}");
    assert!(
        order[0].starts_with("GET") && order[1].starts_with("PUT"),
        "{order:?}"
    );
    assert!(
        order[2].starts_with("GET") && order[3].starts_with("PUT"),
        "{order:?}"
    );
}

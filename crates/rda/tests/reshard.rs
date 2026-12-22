//! Live resharding against a fake gateway: close code 4011 starts a new
//! generation of shards, and across the cut-over every event reaches the
//! handlers exactly once.
#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
// The test waits in real time for the client it runs.
#![allow(clippy::disallowed_methods)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda::client::Client;
use rda::event::MessageDelete;
use rda_base::time::Clock;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::{Connection, FakeGateway};
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(20);

const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 0, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": []}"#;

fn gateway_bot(url: &str, shards: u32) -> String {
    format!(
        r#"{{"url": "{url}", "shards": {shards}, "session_start_limit": {{"total": 1000,
        "remaining": 1000, "reset_after": 0, "max_concurrency": 16}}}}"#
    )
}

fn deleted(id: u64) -> String {
    format!(r#"{{"id": "{id}", "channel_id": "20", "guild_id": "5"}}"#)
}

/// Accepts `count` shard connections, says HELLO and reads each IDENTIFY;
/// returns them by shard number.
async fn connect(gateway: &FakeGateway, count: u32, total: u32) -> Vec<Connection> {
    let mut connections: Vec<Option<Connection>> = (0..count).map(|_| None).collect();
    for _ in 0..count {
        let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
        connection.hello(45_000).await.unwrap();
        let identify = timeout(LIMIT, connection.expect_op(2))
            .await
            .unwrap()
            .unwrap();
        let identify: serde_json::Value = serde_json::from_str(&identify).unwrap();
        let shard = &identify["d"]["shard"];
        assert_eq!(shard[1], total, "{identify}");
        let number = usize::try_from(shard[0].as_u64().unwrap()).unwrap();
        connections[number] = Some(connection);
    }
    connections.into_iter().map(Option::unwrap).collect()
}

/// Waits until `seen` holds `count` events.
async fn wait_for(seen: &Mutex<Vec<u64>>, count: usize) {
    timeout(LIMIT, async {
        while seen.lock().unwrap().len() < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("expected {count} events, got {:?}", seen.lock().unwrap()));
}

#[tokio::test]
async fn sharding_required_starts_a_new_generation_without_losing_or_repeating_events() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, gateway_bot(gateway.url(), 2)),
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, gateway_bot(gateway.url(), 3)),
    );
    let seen: Arc<Mutex<Vec<u64>>> = Arc::default();
    let handled = Arc::clone(&seen);
    let token = Token::new("abc.def").unwrap();
    let client = Client::builder(token.clone())
        .on(move |event: MessageDelete| {
            let handled = Arc::clone(&handled);
            async move {
                handled.lock().unwrap().push(event.id.get());
                Ok(())
            }
        })
        .build()
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _limiter): (Http, _) = Http::builder(token)
        .transport(discord.transport())
        .build(&runtime, clock)
        .unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let running = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .run_with_http(http, async {
                    let _ = stopped.await;
                })
                .await
        }
    });

    // Generation 0: two shards.
    let mut old = connect(&gateway, 2, 2).await;
    for (number, connection) in old.iter_mut().enumerate() {
        connection
            .ready(&format!("old-{number}"), "")
            .await
            .unwrap();
    }
    old[0]
        .dispatch("MESSAGE_DELETE", &deleted(1))
        .await
        .unwrap();
    old[1]
        .dispatch("MESSAGE_DELETE", &deleted(2))
        .await
        .unwrap();
    wait_for(&seen, 2).await;

    // Shard 1 needs more shards; shard 0 keeps running.
    old[1].close(4011, "Sharding required").await.unwrap();
    let mut new = connect(&gateway, 3, 3).await;
    new[0].ready("new-0", "").await.unwrap();
    new[1].ready("new-1", "").await.unwrap();
    // Both generations deliver event 3; the old shard first.
    old[0]
        .dispatch("MESSAGE_DELETE", &deleted(3))
        .await
        .unwrap();
    wait_for(&seen, 3).await;
    new[1]
        .dispatch("MESSAGE_DELETE", &deleted(3))
        .await
        .unwrap();
    // The new generation's copy of event 7 comes late, after the cut-over.
    old[0]
        .dispatch("MESSAGE_DELETE", &deleted(7))
        .await
        .unwrap();
    wait_for(&seen, 4).await;
    // Event 5 reaches both generations around the cut-over.
    old[0]
        .dispatch("MESSAGE_DELETE", &deleted(5))
        .await
        .unwrap();
    new[2].ready("new-2", "").await.unwrap();
    new[2]
        .dispatch("MESSAGE_DELETE", &deleted(5))
        .await
        .unwrap();

    // Every new shard is connected: the old generation closes.
    let code = timeout(LIMIT, old[0].expect_close())
        .await
        .unwrap()
        .unwrap();
    assert!(code.is_some(), "the old shard closed its connection");
    new[0]
        .dispatch("MESSAGE_DELETE", &deleted(4))
        .await
        .unwrap();
    // A late copy from the new generation of what the old one delivered.
    // Each generation delivers an event once; a second copy from the same
    // one would be another event.
    new[0]
        .dispatch("MESSAGE_DELETE", &deleted(7))
        .await
        .unwrap();
    new[2]
        .dispatch("MESSAGE_DELETE", &deleted(6))
        .await
        .unwrap();
    wait_for(&seen, 7).await;
    // Room for any repeat to show up.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut ids = seen.lock().unwrap().clone();
    ids.sort_unstable();
    assert_eq!(ids, [1, 2, 3, 4, 5, 6, 7], "each event exactly once");
    assert_eq!(
        discord.calls_to(Method::Get, "/gateway/bot").len(),
        2,
        "the shard count was read again"
    );

    let _ = stop.send(());
    timeout(LIMIT, running)
        .await
        .unwrap()
        .unwrap()
        .expect("a clean shutdown");
}

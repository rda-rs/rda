//! A connected `Client` against a mock Discord and a fake gateway, shared
//! by the end-to-end tests of waits and Views.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::{Connection, FakeGateway};
use rda_test::mock::{MockCall, MockDiscord, MockResponse};
use tokio::sync::oneshot;
use tokio::time::timeout;

/// How long a test waits for anything before failing. It only guards
/// against a hang and never measures speed, so it is generous: these tests
/// run on real time and real sockets, and a machine busy with many test
/// binaries can stall a process for seconds. It must outlast a shard's
/// first connection attempt timing out (10 s) plus its reconnect backoff.
pub(crate) const LIMIT: Duration = Duration::from_secs(60);
pub(crate) const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
pub(crate) const GUILD_COMMANDS: &str = "/applications/{application_id}/guilds/{guild_id}/commands";
/// The application, with `{flags}` in place of its flags.
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": {flags},
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;
/// The message the bot's first reply creates (ID 900).
const MESSAGE: &str = r#"{"id": "900", "channel_id": "20", "author": {"id": "3",
    "username": "bot", "discriminator": "0"}, "content": "", "timestamp": "2026-01-01T00:00:00Z",
    "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
    "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0}"#;

/// A running client with its gateway connection and mock Discord.
pub(crate) struct Running {
    pub(crate) connection: Connection,
    pub(crate) running: tokio::task::JoinHandle<rda::Result>,
    pub(crate) stop: oneshot::Sender<()>,
    pub(crate) gateway: FakeGateway,
    pub(crate) discord: MockDiscord,
}

impl Running {
    /// Stops the client and checks that it shut down cleanly within
    /// `within`.
    pub(crate) async fn stop_within(self, within: Duration) {
        self.stop.send(()).unwrap();
        let result = timeout(within, self.running)
            .await
            .expect("the client stops in time")
            .unwrap();
        assert!(
            result.is_ok(),
            "{:?}",
            result.err().map(|error| error.to_string())
        );
    }

    /// Sends an interaction over the gateway.
    pub(crate) async fn interaction(&mut self, payload: &str) {
        self.connection
            .dispatch("INTERACTION_CREATE", payload)
            .await
            .unwrap();
    }

    /// The bodies of the interaction callbacks so far, waiting until there
    /// are at least `count`.
    pub(crate) async fn callbacks(&self, count: usize) -> Vec<String> {
        let clock = RealClock::new();
        timeout(LIMIT, async {
            loop {
                let calls: Vec<MockCall> = self.discord.calls_to(Method::Post, CALLBACK);
                if calls.len() >= count {
                    return calls
                        .iter()
                        .map(|call| String::from_utf8_lossy(&call.body).into_owned())
                        .collect();
                }
                clock.sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the callbacks arrive")
    }
}

/// A mock Discord and fake gateway with `client` connected and ready. The
/// first interaction callback returns message 900 (as Discord does for
/// `with_response`); later ones return nothing.
pub(crate) async fn connected(client: &Client) -> Running {
    connected_with_flags(client, 0).await
}

/// Like [`connected`], for an application with `flags` (such as the
/// approval of a privileged intent).
pub(crate) async fn connected_with_flags(client: &Client, flags: u64) -> Running {
    let gateway = FakeGateway::start().await.unwrap();
    let mut running = start_with_flags(client, gateway, flags).await;
    running.connection.hello(45_000).await.unwrap();
    timeout(LIMIT, running.connection.expect_op(2))
        .await
        .expect("the client identifies")
        .unwrap();
    running
        .connection
        .ready("session-1", running.gateway.url())
        .await
        .unwrap();
    running
}

/// Starts `client` against a new mock Discord and `gateway`, and accepts
/// its first connection without any handshake.
pub(crate) async fn start(client: &Client, gateway: FakeGateway) -> Running {
    start_with_flags(client, gateway, 0).await
}

/// Like [`start`], for an application with `flags`.
pub(crate) async fn start_with_flags(client: &Client, gateway: FakeGateway, flags: u64) -> Running {
    start_with(client, gateway, flags, 1).await
}

/// Like [`start`], with `GET /gateway/bot` recommending `shards` shards,
/// which may identify at once; the connection is the first to arrive.
pub(crate) async fn start_sharded(client: &Client, gateway: FakeGateway, shards: u32) -> Running {
    start_with(client, gateway, 0, shards).await
}

async fn start_with(client: &Client, gateway: FakeGateway, flags: u64, shards: u32) -> Running {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION.replace("{flags}", &flags.to_string())),
    );
    discord.respond_always(Method::Get, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(Method::Put, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    let bot_gateway = format!(
        r#"{{"url": "{}", "shards": {shards}, "session_start_limit":
            {{"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": {shards}}}}}"#,
        gateway.url()
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, bot_gateway),
    );
    discord.respond(
        Method::Post,
        CALLBACK,
        MockResponse::json(
            200,
            format!(
                r#"{{"interaction": {{"id": "50", "type": 2, "activity_instance_id": null,
                "response_message_id": "900", "response_message_loading": false,
                "response_message_ephemeral": false}},
                "resource": {{"type": 4, "message": {MESSAGE}}}}}"#
            ),
        ),
    );
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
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
    let running = tokio::spawn({
        let client = client.clone();
        async move {
            rda::__private::serve_client(&client, http, tracker, async {
                let _ = stopped.await;
            })
            .await
        }
    });
    let connection = timeout(LIMIT, accept(&gateway))
        .await
        .expect("the client connects to the fake gateway");
    Running {
        connection,
        running,
        stop,
        gateway,
        discord,
    }
}

/// The next shard connection whose WebSocket handshake completes
/// ([`FakeGateway::accept`] skips attempts the shard gave up on).
pub(crate) async fn accept(gateway: &FakeGateway) -> Connection {
    gateway.accept().await.expect("the fake gateway accepts")
}

/// A slash command `name` used by `user` (interaction `id`).
pub(crate) fn slash(id: u64, user: u64, name: &str) -> String {
    format!(
        r#"{{"id": "{id}", "application_id": "3", "type": 2, "token": "tok-{id}", "version": 1,
        "channel_id": "20", "user": {{"id": "{user}", "username": "tester", "discriminator": "0"}},
        "data": {{"id": "11", "name": "{name}", "type": 1}}}}"#
    )
}

/// A click by `user` on the button `custom_id` of message `message`
/// (interaction `id`).
pub(crate) fn click(id: u64, user: u64, message: u64, custom_id: &str) -> String {
    format!(
        r#"{{"id": "{id}", "application_id": "3", "type": 3, "token": "tok-{id}", "version": 1,
        "channel_id": "20", "user": {{"id": "{user}", "username": "tester", "discriminator": "0"}},
        "message": {{"id": "{message}"}},
        "data": {{"custom_id": "{custom_id}", "component_type": 2}}}}"#
    )
}

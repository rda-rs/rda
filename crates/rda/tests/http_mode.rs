//! `http_mode::HttpBot` over a real loopback connection, with requests
//! signed as Discord signs them, routing commands through the same router
//! as a gateway client.
#![cfg(all(feature = "http-mode", not(target_arch = "wasm32")))]

mod signed_http;

use std::sync::Arc;
use std::time::Duration;

use rda::http_mode::{HttpBot, InteractionRequest};
use rda::interaction::ctx::Ctx;
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};
use signed_http::{Signer, listener, post_request, send};
use tokio::sync::oneshot;

const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";
const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";

/// Checks that the bot is alive
#[rda::command]
async fn ping(ctx: Ctx) -> rda::Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

/// Takes its time
#[rda::command]
async fn slow(ctx: Ctx) -> rda::Result {
    RealClock::new().sleep(Duration::from_millis(3200)).await;
    ctx.reply("Done").await?;
    Ok(())
}

fn command(id: u64, name: &str) -> String {
    format!(
        r#"{{"id":"{id}","application_id":"3","type":2,"token":"tok{id}","guild_id":"5",
        "channel_id":"6","member":{{"user":{{"id":"9","username":"Nelly","discriminator":"0"}},
        "roles":[],"joined_at":"2024-01-01T00:00:00+00:00","deaf":false,"mute":false,
        "permissions":"0"}},"data":{{"id":"1","name":"{name}","type":1}},"version":1,
        "locale":"en-US","app_permissions":"0","authorizing_integration_owners":{{}},
        "entitlements":[],"attachment_size_limit":8388608}}"#
    )
}

fn http(discord: &MockDiscord) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _limiter) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    http
}

/// Starts a bot with `ping` and `slow` on a free port; the sender stops it.
fn start(
    signer: &Signer,
    discord: &MockDiscord,
) -> (
    std::net::SocketAddr,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<rda::Result>,
) {
    let bot = HttpBot::builder(signer.public_key())
        .commands((ping, slow))
        .build()
        .unwrap();
    assert_eq!(bot.commands().len(), 2);
    let (listener, address) = listener();
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(bot.serve_listener(http(discord), listener, async {
        let _ = stopped.await;
    }));
    (address, stop, server)
}

#[tokio::test]
async fn pings_get_a_pong_and_commands_answer_in_the_http_body() {
    let signer = Signer::new();
    let discord = MockDiscord::new();
    let (address, stop, server) = start(&signer, &discord);

    let ping_body = r#"{"id":"1","application_id":"3","type":1,"token":"t","version":1}"#;
    let pong = send(
        address,
        post_request("/interactions", &signer.headers(ping_body), ping_body),
    )
    .await;
    assert_eq!(pong.status, 200, "{pong:?}");
    assert!(pong.head.contains("Content-Type: application/json"));
    assert_eq!(pong.body, r#"{"type":1}"#);

    let body = command(7, "ping");
    let reply = send(
        address,
        post_request("/interactions", &signer.headers(&body), &body),
    )
    .await;
    assert_eq!(reply.status, 200, "{reply:?}");
    assert!(reply.body.contains(r#""type":4"#), "{reply:?}");
    assert!(reply.body.contains(r#""content":"Pong!""#), "{reply:?}");
    // The answer went in the HTTP body, not as a REST callback.
    assert!(discord.calls_to(Method::Post, CALLBACK).is_empty());

    // A replay of the same request runs nothing.
    let replay = send(
        address,
        post_request("/interactions", &signer.headers(&body), &body),
    )
    .await;
    assert_eq!(replay.status, 200);
    assert!(replay.body.is_empty());

    // A forged request is refused before parsing.
    let forged = send(
        address,
        post_request("/interactions", &signer.headers(ping_body), &body),
    )
    .await;
    assert_eq!(forged.status, 401, "{forged:?}");
    let unsigned = send(address, post_request("/interactions", "", ping_body)).await;
    assert_eq!(unsigned.status, 401);

    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_slow_command_is_deferred_in_the_body_and_answers_over_rest() {
    let signer = Signer::new();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Patch,
        ORIGINAL,
        MockResponse::json(
            200,
            r#"{"id":"20","channel_id":"6","type":0,"content":"Done","author":{"id":"3",
            "username":"bot","discriminator":"0"},"timestamp":"2024-01-01T00:00:00+00:00",
            "edited_timestamp":null,"tts":false,"mention_everyone":false,"mentions":[],
            "mention_roles":[],"attachments":[],"embeds":[],"pinned":false,"flags":0,
            "components":[]}"#,
        ),
    );
    let (address, stop, server) = start(&signer, &discord);

    let clock = RealClock::new();
    let started = clock.mono();
    let body = command(8, "slow");
    let reply = send(
        address,
        post_request("/interactions", &signer.headers(&body), &body),
    )
    .await;
    let waited = clock.mono().saturating_duration_since(started);
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.body, r#"{"type":5}"#);
    assert!(
        waited >= Duration::from_millis(2400) && waited < Duration::from_millis(3000),
        "answered after {waited:?}"
    );

    // The handler carries on and fills the placeholder over REST.
    let mut edits = Vec::new();
    for _ in 0..50 {
        edits = discord.calls_to(Method::Patch, ORIGINAL);
        if !edits.is_empty() {
            break;
        }
        clock.sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(edits.len(), 1, "the reply did not fill the placeholder");
    assert!(String::from_utf8_lossy(&edits[0].body).contains("Done"));
    assert!(discord.calls_to(Method::Post, CALLBACK).is_empty());

    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn shutdown_answers_the_requests_in_flight_and_closes_idle_connections() {
    use std::io::Read;

    let signer = Signer::new();
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, ORIGINAL, MockResponse::json(500, "{}"));
    let (address, stop, server) = start(&signer, &discord);
    let clock = RealClock::new();

    let idle = std::net::TcpStream::connect(address).unwrap();
    let body = command(31, "slow");
    let request = tokio::spawn(send(
        address,
        post_request("/interactions", &signer.headers(&body), &body),
    ));
    // Shut down while the request waits for its answer.
    clock.sleep(Duration::from_millis(300)).await;
    let stopped_at = clock.mono();
    stop.send(()).unwrap();

    // The connection without a request closes at once.
    let closed = tokio::task::spawn_blocking(move || {
        let mut idle = idle;
        idle.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut rest = Vec::new();
        idle.read_to_end(&mut rest).map(|_| rest)
    })
    .await
    .unwrap();
    assert_eq!(closed.unwrap(), b"", "the idle connection was not closed");
    assert!(
        clock.mono().saturating_duration_since(stopped_at) < Duration::from_secs(1),
        "the idle connection stayed open"
    );

    // The request in flight still gets its answer: the automatic defer.
    let reply = request.await.unwrap();
    assert_eq!(reply.status, 200, "{reply:?}");
    assert_eq!(reply.body, r#"{"type":5}"#);
    assert!(reply.head.contains("Connection: close"), "{reply:?}");
    server.await.unwrap().unwrap();
}

#[tokio::test]
async fn without_the_automatic_defer_the_server_defers_at_the_budget() {
    let signer = Signer::new();
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, ORIGINAL, MockResponse::json(500, "{}"));
    let bot = HttpBot::builder(signer.public_key())
        .commands(slow)
        .without_auto_defer()
        .build()
        .unwrap();
    let (listener, address) = listener();
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(bot.serve_listener(http(&discord), listener, async {
        let _ = stopped.await;
    }));
    let clock = RealClock::new();
    let started = clock.mono();
    let body = command(9, "slow");
    let reply = send(
        address,
        post_request("/interactions", &signer.headers(&body), &body),
    )
    .await;
    let waited = clock.mono().saturating_duration_since(started);
    assert_eq!(reply.body, r#"{"type":5}"#, "{reply:?}");
    assert!(
        waited >= Duration::from_millis(2700) && waited < Duration::from_millis(3000),
        "answered after {waited:?}"
    );
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[cfg(feature = "webhook-events")]
#[tokio::test]
async fn webhook_events_share_the_port() {
    use rda::webhook_events::{ApplicationDeauthorized, WebhookEvents};

    let signer = Signer::new();
    let (deauthorized, mut users) = tokio::sync::mpsc::unbounded_channel();
    let events = WebhookEvents::new(signer.public_key()).path("/events").on(
        move |event: ApplicationDeauthorized| {
            let deauthorized = deauthorized.clone();
            async move {
                deauthorized.send(event.user.id.get()).unwrap();
                Ok(())
            }
        },
    );
    let bot = HttpBot::builder(signer.public_key())
        .commands(ping)
        .webhook_events(events)
        .build()
        .unwrap();
    let discord = MockDiscord::new();
    let (listener, address) = listener();
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(bot.serve_listener(http(&discord), listener, async {
        let _ = stopped.await;
    }));

    let body = r#"{"version":1,"application_id":"3","type":1,"event":{
        "type":"APPLICATION_DEAUTHORIZED","timestamp":"2024-10-18T14:42:53.064834",
        "data":{"user":{"id":"9","username":"Nelly","discriminator":"0"}}}}"#;
    let reply = send(
        address,
        post_request("/events", &signer.headers(body), body),
    )
    .await;
    assert_eq!(reply.status, 204, "{reply:?}");
    let user = tokio::time::timeout(Duration::from_secs(5), users.recv()).await;
    assert_eq!(user.unwrap(), Some(9));

    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

/// An entitlement stream fed by the bot's webhook events gets the bot's
/// REST client without `EntitlementEvents::http`.
#[cfg(feature = "webhook-events")]
#[tokio::test]
async fn webhook_entitlement_streams_get_the_bot_rest_client() {
    use rda::monetization::{EntitlementChange, EntitlementEvents, EntitlementSource};
    use rda::store::Store;
    use rda::webhook_events::WebhookEvents;

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel();
    let stream = EntitlementEvents::new(Store::in_memory_with_clock(Arc::new(RealClock::new())))
        .no_reconciliation()
        .on(move |event| {
            let seen = seen.clone();
            async move {
                seen.send((event.change, event.source, event.entitlement.id.get()))
                    .unwrap();
                Ok(())
            }
        });
    let signer = Signer::new();
    let events = WebhookEvents::new(signer.public_key())
        .path("/events")
        .entitlement_events(stream);
    let bot = HttpBot::builder(signer.public_key())
        .commands(ping)
        .webhook_events(events)
        .build()
        .unwrap();
    let discord = MockDiscord::new();
    let (listener, address) = listener();
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(bot.serve_listener(http(&discord), listener, async {
        let _ = stopped.await;
    }));

    // discord: developers/events/webhook-events.mdx, "Entitlement Create
    // Example".
    let body = r#"{"version":1,"application_id":"3","type":1,"event":{
        "type":"ENTITLEMENT_CREATE","timestamp":"2024-10-18T18:41:21.109604",
        "data":{"application_id":"3","consumed":false,"deleted":false,"gift_code_flags":0,
        "id":"1234505980407808808","promotion_id":null,"sku_id":"123489045643835123",
        "type":4,"user_id":"9"}}}"#;
    let reply = send(
        address,
        post_request("/events", &signer.headers(body), body),
    )
    .await;
    assert_eq!(reply.status, 204, "{reply:?}");
    // Without a REST client the stream would wait minutes for one.
    let delivered = tokio::time::timeout(Duration::from_secs(5), received.recv()).await;
    assert_eq!(
        delivered.expect("the change is delivered at once"),
        Some((
            EntitlementChange::Created,
            EntitlementSource::Webhook,
            1_234_505_980_407_808_808
        ))
    );

    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

/// A request for the handler, signed `age` seconds before now.
fn handler_request(signer: &Signer, body: &str, age: i64) -> InteractionRequest {
    let clock = RealClock::new();
    let timestamp = (clock.wall().as_unix_millis() / 1000 - age).to_string();
    InteractionRequest::new("POST", body, clock.mono())
        .header("X-Signature-Ed25519", signer.sign(&timestamp, body))
        .header("X-Signature-Timestamp", timestamp)
}

#[tokio::test]
async fn the_handler_answers_requests_from_any_server() {
    let signer = Signer::new();
    let discord = MockDiscord::new();
    let handler = HttpBot::builder(signer.public_key())
        .commands((ping, slow))
        .build()
        .unwrap()
        .into_handler(http(&discord));

    let ping_body = r#"{"id":"1","application_id":"3","type":1,"token":"t","version":1}"#;
    let pong = handler.handle(handler_request(&signer, ping_body, 0)).await;
    assert_eq!(pong.status(), 200);
    assert_eq!(pong.content_type(), Some("application/json"));
    assert_eq!(pong.body(), br#"{"type":1}"#);

    let body = command(11, "ping");
    let reply = handler.handle(handler_request(&signer, &body, 0)).await;
    assert_eq!(reply.status(), 200, "{reply:?}");
    let text = String::from_utf8(reply.into_body()).unwrap();
    assert!(text.contains(r#""content":"Pong!""#), "{text}");
    assert!(discord.calls_to(Method::Post, CALLBACK).is_empty());

    // A replay runs nothing; a stale, a forged or an unsigned request is
    // refused before parsing.
    let replay = handler.handle(handler_request(&signer, &body, 0)).await;
    assert_eq!((replay.status(), replay.body().len()), (200, 0));
    let stale = handler
        .handle(handler_request(&signer, ping_body, 60))
        .await;
    assert_eq!(stale.status(), 401);
    let clock = RealClock::new();
    let timestamp = (clock.wall().as_unix_millis() / 1000).to_string();
    let forged = InteractionRequest::new("POST", command(12, "ping"), clock.mono())
        .header("X-Signature-Ed25519", signer.sign(&timestamp, ping_body))
        .header("X-Signature-Timestamp", timestamp);
    assert_eq!(handler.handle(forged).await.status(), 401);
    let unsigned = InteractionRequest::new("POST", ping_body, RealClock::new().mono());
    assert_eq!(handler.handle(unsigned).await.status(), 401);

    // Only POST, and no oversized bodies.
    let get = InteractionRequest::new("GET", "", RealClock::new().mono());
    assert_eq!(handler.handle(get).await.status(), 405);
    let huge = handler_request(&signer, &"x".repeat(1024 * 1024 + 1), 0);
    assert_eq!(handler.handle(huge).await.status(), 413);

    handler.shutdown().await;
    assert_eq!(handler.running(), 0);
}

/// Reloads the settings
#[rda::command(owners_only)]
async fn reload(ctx: Ctx) -> rda::Result {
    ctx.reply("Reloaded.").await?;
    Ok(())
}

#[tokio::test]
async fn owner_commands_run_for_the_owners_named() {
    let signer = Signer::new();
    let answer = async |owner: u64, id: u64| {
        let discord = MockDiscord::new();
        let handler = HttpBot::builder(signer.public_key())
            .commands(reload)
            .owners([rda_model::id::UserId::new(owner).unwrap()])
            .build()
            .unwrap()
            .into_handler(http(&discord));
        // Sent by user 9.
        let body = command(id, "reload");
        let reply = handler.handle(handler_request(&signer, &body, 0)).await;
        String::from_utf8(reply.into_body()).unwrap()
    };
    let owner = answer(9, 21).await;
    assert!(owner.contains(r#""content":"Reloaded.""#), "{owner}");
    let other = answer(10, 22).await;
    assert!(other.contains("Only the bot's owners"), "{other}");
}

#[cfg(feature = "i18n")]
#[test]
fn the_locales_translate_the_commands_to_register() {
    let locales = || {
        rda::i18n::Locales::new("en-US")
            .and_then(|locales| locales.add("de", "cmd-ping-name = rufen"))
            .unwrap()
    };
    let german = |bot: HttpBot| {
        let spec = bot.commands()[0].normalized();
        spec.as_value()["name_localizations"]["de"]
            .as_str()
            .map(str::to_owned)
    };
    let key = Signer::new().public_key();
    let set = HttpBot::builder(key).commands(ping).locales(locales());
    assert_eq!(german(set.build().unwrap()).as_deref(), Some("rufen"));
    // The same value given as shared state counts too.
    let state = HttpBot::builder(key).commands(ping).state(locales());
    assert_eq!(german(state.build().unwrap()).as_deref(), Some("rufen"));
}

#[test]
fn a_bad_setup_is_refused_at_build() {
    let signer = Signer::new();
    let error = HttpBot::builder(signer.public_key())
        .commands((ping, ping))
        .path("interactions")
        .build()
        .unwrap_err();
    assert_eq!(error.problems().len(), 2, "{error}");

    let error = HttpBot::builder(signer.public_key())
        .health_path("healthz")
        .build()
        .unwrap_err();
    assert!(error.to_string().contains("`healthz`"), "{error}");

    // The path of webhook events is checked like the bot's own.
    #[cfg(feature = "webhook-events")]
    {
        let events = rda::webhook_events::WebhookEvents::new(signer.public_key()).path("events");
        let error = HttpBot::builder(signer.public_key())
            .webhook_events(events)
            .build()
            .unwrap_err();
        assert!(error.to_string().contains("`events`"), "{error}");
    }

    // The in-memory Views take every custom ID starting with `v:`.
    let error = HttpBot::builder(signer.public_key())
        .router(|router| {
            router.component(
                "v:vote:",
                |_: rda::interaction::IncomingInteraction| async { Ok(()) },
            )
        })
        .build()
        .unwrap_err();
    assert_eq!(error.problems().len(), 1, "{error}");
    assert!(error.to_string().contains("`v:vote:`"), "{error}");
}

#[cfg(feature = "gateway")]
mod tally {
    use rda::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize)]
    pub(super) struct Tally {
        pub(super) count: u8,
    }

    #[view(persistent, name = "http-tally")]
    impl Tally {
        fn render(&self, ui: &mut Ui<Self>) {
            ui.content(self.count.to_string())
                .button("+1", TallyAction::Add);
        }

        #[action]
        async fn add(&mut self, _ctx: ComponentCtx) -> Result {
            self.count += 1;
            Ok(())
        }
    }
}

#[cfg(feature = "gateway")]
#[test]
fn persistent_views_need_a_signer_at_build() {
    use rda_rt::crypto::{CustomIdSigner, SigningKey};

    let bot = || {
        let signer = Signer::new();
        HttpBot::builder(signer.public_key()).router(|router| router.view::<tally::Tally>())
    };
    let error = bot().build().unwrap_err();
    assert_eq!(error.problems().len(), 1, "{error}");
    assert!(error.to_string().contains("`custom_id_signer`"), "{error}");

    let key = SigningKey::new('A', &[7; 32]).unwrap();
    let signer = CustomIdSigner::new(key, Arc::new(RealClock::new()));
    bot().custom_id_signer(signer).build().unwrap();

    let error = bot()
        .views_secret_from_env("RDA_TEST_VIEW_SECRET_NOT_SET")
        .build()
        .unwrap_err();
    assert!(
        error.to_string().contains("RDA_TEST_VIEW_SECRET_NOT_SET"),
        "{error}"
    );
}

#[tokio::test]
async fn the_metrics_of_an_http_bot_go_to_its_sink() {
    let registry = Arc::new(rda::metrics::Registry::new());
    let signer = Signer::new();
    let bot = HttpBot::builder(signer.public_key())
        .commands(ping)
        .metrics_sink(Arc::clone(&registry))
        .build()
        .unwrap();
    let handler = bot.into_handler(http(&MockDiscord::new()));
    let body = command(1, "ping");
    let response = handler.handle(handler_request(&signer, &body, 0)).await;
    assert_eq!(response.status(), 200);
    handler.shutdown().await;
    let text = registry.render();
    assert!(
        text.contains(r#"rda_handler_duration_seconds_count{handler="ping"} 1"#),
        "{text}"
    );
}

#[cfg(feature = "i18n")]
#[test]
fn commands_are_exported_with_their_translations() {
    let name = format!("rda-exported-commands-{}.json", std::process::id());
    let file = std::env::temp_dir().join(name);
    in_child(
        "export_child",
        ("RDA_EXPORT_COMMANDS", file.to_str().unwrap()),
    );
    let written = std::fs::read_to_string(&file).unwrap();
    std::fs::remove_file(file).unwrap();
    assert!(written.contains("rufen"), "{written}");
}

#[cfg(feature = "i18n")]
#[test]
#[ignore = "run by `commands_are_exported_with_their_translations` with RDA_EXPORT_COMMANDS"]
fn export_child() {
    let locales = rda::i18n::Locales::new("en-US")
        .and_then(|locales| locales.add("de", "cmd-ping-name = rufen"))
        .unwrap();
    rda::http_mode::export_commands_with(ping, &locales).unwrap();
}

/// A replay store that fails, as one whose server is down.
struct Broken;

impl rda::http_mode::ReplayStore for Broken {
    fn first_time(
        &self,
        _: rda_model::id::InteractionId,
        _: Duration,
    ) -> rda_base::rt::BoxFuture<'_, Result<bool, rda_store::StoreError>> {
        Box::pin(async { Err(rda_store::StoreError::unavailable("the server is down")) })
    }
}

#[tokio::test]
async fn replicas_sharing_a_replay_store_refuse_each_others_replays() {
    let signer = Signer::new();
    let discord = MockDiscord::new();
    let store = rda::store::Store::in_memory_with_clock(Arc::new(RealClock::new()));
    let replica = || {
        HttpBot::builder(signer.public_key())
            .commands(ping)
            .replay_store(store.clone())
            .build()
            .unwrap()
            .into_handler(http(&discord))
    };
    let (first, second) = (replica(), replica());
    let body = command(21, "ping");
    let reply = first.handle(handler_request(&signer, &body, 0)).await;
    assert_eq!(reply.status(), 200);
    assert!(!reply.body().is_empty());
    // The same request at another replica: refused there too.
    let replay = second.handle(handler_request(&signer, &body, 0)).await;
    assert_eq!((replay.status(), replay.body().len()), (200, 0));
    // A new interaction still runs on either.
    let other = second
        .handle(handler_request(&signer, &command(22, "ping"), 0))
        .await;
    assert!(
        String::from_utf8(other.into_body())
            .unwrap()
            .contains("Pong!")
    );

    // A failing store does not take the bot down: the local check still
    // refuses its own replays.
    let degraded = HttpBot::builder(signer.public_key())
        .commands(ping)
        .replay_store(Broken)
        .build()
        .unwrap()
        .into_handler(http(&discord));
    let body = command(23, "ping");
    let reply = degraded.handle(handler_request(&signer, &body, 0)).await;
    assert!(
        String::from_utf8(reply.into_body())
            .unwrap()
            .contains("Pong!")
    );
    let replay = degraded.handle(handler_request(&signer, &body, 0)).await;
    assert_eq!((replay.status(), replay.body().len()), (200, 0));
    for handler in [first, second, degraded] {
        handler.shutdown().await;
    }
}

/// A replay store that never answers, as one whose server hangs.
struct Stalled;

impl rda::http_mode::ReplayStore for Stalled {
    fn first_time(
        &self,
        _: rda_model::id::InteractionId,
        _: Duration,
    ) -> rda_base::rt::BoxFuture<'_, Result<bool, rda_store::StoreError>> {
        Box::pin(std::future::pending())
    }
}

#[tokio::test(start_paused = true)]
async fn a_stalled_replay_store_does_not_hold_up_the_answer() {
    let signer = Signer::new();
    let discord = MockDiscord::new();
    let handler = HttpBot::builder(signer.public_key())
        .commands(ping)
        .replay_store(Stalled)
        .build()
        .unwrap()
        .into_handler(http(&discord));
    let signed = |body: &str| {
        let timestamp = (RealClock::new().wall().as_unix_millis() / 1000).to_string();
        InteractionRequest::new("POST", body, handler.now())
            .header("X-Signature-Ed25519", signer.sign(&timestamp, body))
            .header("X-Signature-Timestamp", timestamp)
    };
    let body = command(24, "ping");
    let started = handler.now();
    let reply = tokio::time::timeout(Duration::from_secs(60), handler.handle(signed(&body)))
        .await
        .expect("the answer waited for the replay store");
    let waited = handler.now().saturating_duration_since(started);
    assert!(
        String::from_utf8(reply.into_body())
            .unwrap()
            .contains("Pong!")
    );
    assert!(waited < Duration::from_secs(1), "answered after {waited:?}");
    // The local check still refuses a replay.
    let replay = tokio::time::timeout(Duration::from_secs(60), handler.handle(signed(&body)))
        .await
        .unwrap();
    assert_eq!((replay.status(), replay.body().len()), (200, 0));
    handler.shutdown().await;
}

/// Has every role, named "projected".
#[cfg(feature = "cache")]
struct Projection;

#[cfg(feature = "cache")]
impl rda_cache::ExternalStore for Projection {
    fn guild(
        &self,
        _: rda_model::id::GuildId,
    ) -> rda_base::rt::BoxFuture<
        '_,
        Result<Option<rda_model::guild::Guild>, rda_cache::ExternalStoreError>,
    > {
        Box::pin(async { Ok(None) })
    }

    fn channel(
        &self,
        _: rda_model::id::ChannelId,
    ) -> rda_base::rt::BoxFuture<
        '_,
        Result<Option<rda_model::guild::GuildChannel>, rda_cache::ExternalStoreError>,
    > {
        Box::pin(async { Ok(None) })
    }

    fn role(
        &self,
        _: rda_model::id::GuildId,
        role: rda_model::id::RoleId,
    ) -> rda_base::rt::BoxFuture<
        '_,
        Result<Option<rda_model::guild::GuildRole>, rda_cache::ExternalStoreError>,
    > {
        let json = format!(
            r#"{{"id":"{role}","name":"projected","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":1,"permissions":"0","managed":false,"mentionable":false,"flags":0}}"#
        );
        Box::pin(async move {
            Ok(Some(
                rda_model::json::from_slice(&mut json.into_bytes()).unwrap(),
            ))
        })
    }

    fn member(
        &self,
        _: rda_model::id::GuildId,
        _: rda_model::id::UserId,
    ) -> rda_base::rt::BoxFuture<
        '_,
        Result<Option<rda_model::guild::GuildMember>, rda_cache::ExternalStoreError>,
    > {
        Box::pin(async { Ok(None) })
    }

    fn emoji(
        &self,
        _: rda_model::id::GuildId,
        emoji: rda_model::id::EmojiId,
    ) -> rda_base::rt::BoxFuture<
        '_,
        Result<Option<rda_model::guild::Emoji>, rda_cache::ExternalStoreError>,
    > {
        let json = format!(
            r#"{{"id":"{emoji}","name":"wave","roles":[],"require_colons":true,"managed":false,"animated":false,"available":true}}"#
        );
        Box::pin(async move {
            Ok(Some(
                rda_model::json::from_slice(&mut json.into_bytes()).unwrap(),
            ))
        })
    }
}

/// Names a role and an emoji of this server
#[cfg(feature = "cache")]
#[rda::command]
async fn rolename(ctx: Ctx) -> rda::Result {
    let role = rda_model::id::RoleId::new(77).unwrap();
    let found = ctx.resolve().role(ctx.guild_id()?, role).await?;
    let emoji = rda_model::id::EmojiId::new(78).unwrap();
    let wave = ctx.resolve().emoji(ctx.guild_id()?, emoji).await?;
    ctx.reply(format!("role {} emoji {}", found.name, wave.name))
        .await?;
    Ok(())
}

#[cfg(feature = "cache")]
#[tokio::test]
async fn http_mode_resolves_through_the_external_store() {
    let signer = Signer::new();
    let discord = MockDiscord::new();
    let handler = HttpBot::builder(signer.public_key())
        .commands(rolename)
        .external_store(Projection)
        .build()
        .unwrap()
        .into_handler(http(&discord));

    let body = command(21, "rolename");
    let reply = handler.handle(handler_request(&signer, &body, 0)).await;
    assert_eq!(reply.status(), 200, "{reply:?}");
    let text = String::from_utf8(reply.into_body()).unwrap();
    assert!(
        text.contains(r#""content":"role projected emoji wave""#),
        "{text}"
    );
    // No gateway cache, so the store answered and Discord was not asked.
    assert!(discord.calls().is_empty(), "{:?}", discord.calls());
    handler.shutdown().await;
}

#[tokio::test]
async fn a_plugin_serves_an_http_bot_too() {
    use rda::plugin::{App, Plugin};

    struct Basics;

    impl Plugin for Basics {
        fn build(self, app: &mut App) -> rda::Result {
            app.commands(ping);
            Ok(())
        }
    }

    struct Needy;

    impl Plugin for Needy {
        fn build(self, app: &mut App) -> rda::Result {
            app.depends_on::<Basics>().requires_store();
            Ok(())
        }
    }

    let signer = Signer::new();
    let bot = HttpBot::builder(signer.public_key())
        .plugin(Basics)
        .unknown_command(async |ctx: Ctx| {
            ctx.reply("Made by the server").await?;
            Ok(())
        })
        .build()
        .unwrap();
    assert_eq!(bot.commands().len(), 1);
    let discord = MockDiscord::new();
    let handler = bot.into_handler(http(&discord));
    for (id, name, answer) in [(1, "ping", "Pong!"), (2, "rules", "Made by the server")] {
        let body = command(id, name);
        let request = handler_request(&signer, &body, 0);
        let response = handler.handle(request).await;
        let text = String::from_utf8_lossy(response.body()).into_owned();
        assert!(text.contains(answer), "{text}");
    }
    handler.shutdown().await;

    let error = HttpBot::builder(signer.public_key())
        .plugin(Needy)
        .build()
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("needs a store") && error.contains("depends on"),
        "{error}"
    );
}

#[tokio::test]
async fn a_server_switches_a_plugin_of_an_http_bot_off() {
    use rda::plugin::{App, Plugin, PluginToggles, Toggle};
    use rda::store::Store;

    struct Music;

    impl Plugin for Music {
        fn name(&self) -> &'static str {
            "music"
        }

        fn build(self, app: &mut App) -> rda::Result {
            app.toggleable(Toggle::On).commands(ping);
            Ok(())
        }
    }

    let store = Store::in_memory_with_clock(Arc::new(RealClock::new()));
    let signer = Signer::new();
    let bot = HttpBot::builder(signer.public_key())
        .plugin(Music)
        .state(store.clone())
        .build()
        .unwrap();
    let discord = MockDiscord::new();
    let handler = bot.into_handler(http(&discord));
    let guild = rda_model::id::GuildId::new(5).unwrap();
    let toggles = PluginToggles::new(&store);
    for (id, on, answer) in [
        (1, true, "Pong!"),
        (2, false, "This feature is turned off in this server."),
        (3, true, "Pong!"),
    ] {
        toggles.set("music", guild, on).await.unwrap();
        let body = command(id, "ping");
        let response = handler.handle(handler_request(&signer, &body, 0)).await;
        let text = String::from_utf8_lossy(response.body()).into_owned();
        assert!(text.contains(answer), "{text}");
    }
    handler.shutdown().await;
}

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
#[tokio::test]
async fn jobs_of_a_plugin_are_saved_in_the_store_of_the_bot() {
    use rda::jobs::{JobCtx, JobFilter, JobHandler, Jobs};
    use rda::plugin::{App, Plugin};
    use rda::store::Store;

    struct Remind;

    impl JobHandler for Remind {
        type Payload = String;
        const NAME: &'static str = "remind";

        fn run(&self, _: JobCtx, _: String) -> rda_base::rt::BoxFuture<'static, rda::Result> {
            Box::pin(async { Ok(()) })
        }
    }

    /// Reminds of something later
    #[rda::command]
    async fn remind(ctx: Ctx) -> rda::Result {
        let jobs = ctx.state::<Jobs>()?;
        jobs.enqueue_as::<Remind>("tea".to_owned()).await?;
        ctx.reply("Saved").await?;
        Ok(())
    }

    struct Reminders;

    impl Plugin for Reminders {
        fn build(self, app: &mut App) -> rda::Result {
            app.jobs(Remind).commands(remind);
            Ok(())
        }
    }

    let store = Store::in_memory_with_clock(Arc::new(RealClock::new()));
    let signer = Signer::new();
    let bot = HttpBot::builder(signer.public_key())
        .plugin(Reminders)
        .state(store.clone())
        .build()
        .unwrap();
    let discord = MockDiscord::new();
    let handler = bot.into_handler(http(&discord));
    let body = command(1, "remind");
    let response = handler.handle(handler_request(&signer, &body, 0)).await;
    let text = String::from_utf8_lossy(response.body()).into_owned();
    assert!(text.contains("Saved"), "{text}");
    handler.shutdown().await;
    // A process with a gateway finds the job there.
    let saved = Jobs::new(store).register(Remind);
    let waiting = saved.list(&JobFilter::new()).await.unwrap().items;
    assert_eq!(waiting.len(), 1, "{waiting:?}");
}

/// Runs the ignored test `name` alone in a child process of this test
/// binary with the environment variable `variable` set, which this
/// process cannot change for one test, and standard input at its end.
fn in_child(name: &str, variable: (&str, &str)) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", name, "--ignored", "--nocapture"])
        .env(variable.0, variable.1)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "{stdout}\n{stderr}"
    );
}

/// Whether the bot's REST client is a dry run
#[rda::command]
async fn dry(ctx: Ctx) -> rda::Result {
    ctx.reply(format!("dry: {}", ctx.http().dry_run().is_some()))
        .await?;
    Ok(())
}

#[test]
fn rda_mode_makes_an_http_bot_a_dry_run() {
    in_child("dry_run_child", ("RDA_MODE", "dry-run"));
    in_child("invalid_mode_child", ("RDA_MODE", "dryrun"));
}

#[tokio::test]
#[ignore = "run by `rda_mode_makes_an_http_bot_a_dry_run` with RDA_MODE=dry-run"]
async fn dry_run_child() {
    let signer = Signer::new();
    let bot = |signer: &Signer| {
        HttpBot::builder(signer.public_key())
            .commands(dry)
            .build()
            .unwrap()
    };
    // The port is free again once the listener is dropped.
    let (reserved, address) = listener();
    drop(reserved);
    let (stop, stopped) = oneshot::channel::<()>();
    let token = Token::new("abc.def").unwrap();
    let server = tokio::spawn(bot(&signer).serve(token, address, async {
        let _ = stopped.await;
    }));
    while std::net::TcpStream::connect(address).is_err() {
        RealClock::new().sleep(Duration::from_millis(20)).await;
    }
    let body = command(71, "dry");
    let reply = send(
        address,
        post_request("/interactions", &signer.headers(&body), &body),
    )
    .await;
    assert!(reply.body.contains("dry: true"), "{reply:?}");
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();

    // A live client of one's own would send what the mode says is not
    // sent.
    let (listener, _) = listener();
    let live = http(&MockDiscord::new());
    let error = bot(&signer)
        .serve_listener(live, listener, async {})
        .await
        .unwrap_err();
    assert!(error.to_string().contains("RDA_MODE"), "{error}");
}

#[tokio::test]
#[ignore = "run by `rda_mode_makes_an_http_bot_a_dry_run` with an invalid RDA_MODE"]
async fn invalid_mode_child() {
    let token = Token::new("abc.def").unwrap();
    let error = HttpBot::builder(Signer::new().public_key())
        .commands(ping)
        .build()
        .unwrap()
        .serve(token, ([127, 0, 0, 1], 0), async {})
        .await
        .unwrap_err();
    assert!(error.to_string().contains("`dry-run`"), "{error}");
}

#[test]
fn the_servers_stop_when_rda_dev_closes_their_input() {
    in_child("closed_input_child", ("RDA_STOP_ON_STDIN_EOF", "1"));
}

#[tokio::test]
#[ignore = "run by `the_servers_stop_when_rda_dev_closes_their_input`"]
async fn closed_input_child() {
    let signer = Signer::new();
    let bot = HttpBot::builder(signer.public_key())
        .commands(ping)
        .build()
        .unwrap();
    let http = http(&MockDiscord::new());
    let serving = bot.serve_listener(http, listener().0, std::future::pending());
    let stopped = tokio::time::timeout(Duration::from_secs(20), serving).await;
    stopped.expect("the bot went on without its input").unwrap();
    #[cfg(feature = "webhook-events")]
    {
        let events = rda::webhook_events::WebhookEvents::new(signer.public_key());
        let serving = events.serve_listener(listener().0, std::future::pending());
        let stopped = tokio::time::timeout(Duration::from_secs(20), serving).await;
        stopped.expect("the events went on").unwrap();
    }
}

//! `http_mode::HttpBot` over a real loopback connection, with requests
//! signed as Discord signs them, routing commands through the same router
//! as a gateway client.
#![cfg(all(feature = "http-mode", not(target_arch = "wasm32")))]

mod signed_http;

use std::sync::Arc;
use std::time::Duration;

use rda::http_mode::HttpBot;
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
async fn without_the_automatic_defer_the_server_defers_at_the_budget() {
    let signer = Signer::new();
    let discord = MockDiscord::new();
    discord.respond_always(Method::Patch, ORIGINAL, MockResponse::json(500, "{}"));
    let bot = HttpBot::builder(signer.public_key())
        .commands(slow)
        .auto_defer(false)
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

#[test]
fn a_bad_setup_is_refused_at_build() {
    let signer = Signer::new();
    let error = HttpBot::builder(signer.public_key())
        .commands((ping, ping))
        .path("interactions")
        .build()
        .unwrap_err();
    assert_eq!(error.problems().len(), 2, "{error}");
}

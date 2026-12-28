//! `webhook_events::WebhookEvents` over a real loopback connection, with
//! requests signed as Discord signs them.
#![cfg(all(feature = "webhook-events", not(target_arch = "wasm32")))]

mod signed_http;

use std::time::Duration;

use rda::webhook_events::{EntitlementCreate, WebhookEvent, WebhookEvents};
use rda_base::time::Clock as _;
use rda_rt::tokio::RealClock;
use signed_http::{Signer, listener, post_request, send};
use tokio::sync::{mpsc, oneshot};

const PING: &str = r#"{"version":1,"application_id":"1234560123453231555","type":0}"#;

// discord: developers/events/webhook-events.mdx, "Entitlement Create
// Example".
const ENTITLEMENT: &str = r#"{"version":1,"application_id":"1234560123453231555","type":1,
"event":{"type":"ENTITLEMENT_CREATE","timestamp":"2024-10-18T18:41:21.109604",
"data":{"application_id":"1234560123453231555","consumed":false,"deleted":false,
"gift_code_flags":0,"id":"1234505980407808808","promotion_id":null,
"sku_id":"123489045643835123","type":4,"user_id":"111178765189277770"}}}"#;

#[tokio::test]
async fn signed_events_reach_their_handlers_once_and_forged_ones_get_401() {
    let signer = Signer::new();
    let (entitlements, mut granted) = mpsc::unbounded_channel();
    let (all, mut every) = mpsc::unbounded_channel();
    let events = WebhookEvents::new(signer.public_key())
        .path("/events")
        .on(move |event: EntitlementCreate| {
            let entitlements = entitlements.clone();
            async move {
                entitlements.send(event.entitlement.sku_id.get()).unwrap();
                Ok(())
            }
        })
        .on(move |event: WebhookEvent| {
            let all = all.clone();
            async move {
                all.send(event.kind.value().to_owned()).unwrap();
                Ok(())
            }
        });
    let (listener, address) = listener();
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(events.serve_listener(listener, async {
        let _ = stopped.await;
    }));

    let ping = send(
        address,
        post_request("/events", &signer.headers(PING), PING),
    )
    .await;
    assert_eq!(ping.status, 204, "{ping:?}");
    assert!(ping.body.is_empty());

    let reply = send(
        address,
        post_request("/events", &signer.headers(ENTITLEMENT), ENTITLEMENT),
    )
    .await;
    assert_eq!(reply.status, 204, "{reply:?}");
    let sku = tokio::time::timeout(Duration::from_secs(5), granted.recv()).await;
    assert_eq!(sku.unwrap(), Some(123_489_045_643_835_123));
    let kind = tokio::time::timeout(Duration::from_secs(5), every.recv()).await;
    assert_eq!(kind.unwrap().as_deref(), Some("ENTITLEMENT_CREATE"));

    // Discord's retry of the same event is acknowledged but not handled
    // again.
    let retry = send(
        address,
        post_request("/events", &signer.headers(ENTITLEMENT), ENTITLEMENT),
    )
    .await;
    assert_eq!(retry.status, 204);

    // A signature over another body, as in Discord's routine checks.
    let forged = send(
        address,
        post_request("/events", &signer.headers(PING), ENTITLEMENT),
    )
    .await;
    assert_eq!(forged.status, 401, "{forged:?}");
    let unsigned = send(address, post_request("/events", "", PING)).await;
    assert_eq!(unsigned.status, 401);

    let elsewhere = send(address, post_request("/", &signer.headers(PING), PING)).await;
    assert_eq!(elsewhere.status, 404);
    let get = send(
        address,
        "GET /events HTTP/1.1\r\nHost: test\r\n\r\n".to_owned(),
    )
    .await;
    assert_eq!(get.status, 405);
    assert!(get.head.contains("Allow: POST"), "{get:?}");
    let not_json = send(address, post_request("/events", &signer.headers("{"), "{")).await;
    assert_eq!(not_json.status, 400);

    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    assert!(granted.try_recv().is_err(), "the retry reached a handler");
}

#[tokio::test]
async fn oversized_and_unframed_bodies_are_refused_before_reading() {
    let signer = Signer::new();
    let (listener, address) = listener();
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(WebhookEvents::new(signer.public_key()).serve_listener(
        listener,
        async {
            let _ = stopped.await;
        },
    ));
    let too_large = send(
        address,
        "POST / HTTP/1.1\r\nHost: test\r\nContent-Length: 2000000\r\n\r\n".to_owned(),
    )
    .await;
    assert_eq!(too_large.status, 413, "{too_large:?}");
    let chunked = send(
        address,
        "POST / HTTP/1.1\r\nHost: test\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n".to_owned(),
    )
    .await;
    assert_eq!(chunked.status, 411, "{chunked:?}");
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

#[cfg(feature = "gateway")]
#[tokio::test]
async fn entitlement_webhook_events_join_the_entitlement_stream() {
    use std::sync::Arc;

    use rda::monetization::{EntitlementChange, EntitlementEvents, EntitlementSource};
    use rda::store::Store;
    use rda_base::time::Clock;
    use rda_model::json::FromJson as _;
    use rda_model::monetization::Entitlement;
    use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};

    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) =
        rda_http::client::Http::builder(rda_model::secret::Token::new("abc.def").unwrap())
            .transport(rda_test::mock::MockDiscord::new().transport())
            .build(&runtime, Arc::clone(&clock))
            .unwrap();
    let (seen, mut received) = mpsc::unbounded_channel();
    let stream = EntitlementEvents::new(Store::in_memory_with_clock(clock))
        .http(http)
        .on(move |event| {
            let seen = seen.clone();
            async move {
                seen.send((event.change, event.source)).unwrap();
                Ok(())
            }
        });
    let signer = Signer::new();
    let events = WebhookEvents::new(signer.public_key()).entitlement_events(stream.clone());
    let (listener, address) = listener();
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn(events.serve_listener(listener, async {
        let _ = stopped.await;
    }));

    let reply = send(
        address,
        post_request("/", &signer.headers(ENTITLEMENT), ENTITLEMENT),
    )
    .await;
    assert_eq!(reply.status, 204, "{reply:?}");
    let first = tokio::time::timeout(Duration::from_secs(5), received.recv()).await;
    assert_eq!(
        first.unwrap(),
        Some((EntitlementChange::Created, EntitlementSource::Webhook))
    );
    // The gateway's copy of the same change is a duplicate.
    let mut data = br#"{"application_id":"1234560123453231555","consumed":false,
        "deleted":false,"id":"1234505980407808808","sku_id":"123489045643835123",
        "type":4,"user_id":"111178765189277770"}"#
        .to_vec();
    let entitlement = Entitlement::from_json(&mut data).unwrap();
    let delivered = stream
        .deliver(
            EntitlementChange::Created,
            entitlement,
            EntitlementSource::Gateway,
        )
        .await
        .unwrap();
    assert!(!delivered);
    assert_eq!(stream.duplicates(), 1);

    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
    assert!(received.try_recv().is_err());
}

#[tokio::test]
async fn a_path_without_a_slash_is_refused_before_serving() {
    let (listener, _) = listener();
    let error = WebhookEvents::new(Signer::new().public_key())
        .path("events")
        .health_path("healthz")
        .serve_listener(listener, async {})
        .await
        .unwrap_err();
    assert!(error.to_string().contains("`events`"), "{error}");
    assert!(error.to_string().contains("`healthz`"), "{error}");
}

#[tokio::test]
async fn a_server_of_ones_own_answers_events_with_the_handler() {
    let signer = Signer::new();
    let (all, mut every) = mpsc::unbounded_channel();
    let handler = WebhookEvents::new(signer.public_key())
        .on(move |event: WebhookEvent| {
            let all = all.clone();
            async move {
                all.send(event.kind.value().to_owned()).unwrap();
                Ok(())
            }
        })
        .into_handler();
    let clock = RealClock::new();
    let timestamp = (clock.wall().as_unix_millis() / 1000).to_string();
    let handle = |body: &str| {
        let signature = signer.sign(&timestamp, body);
        handler.handle(&signature, &timestamp, body.as_bytes())
    };
    assert_eq!(handle(PING), 204);
    assert_eq!(handle(ENTITLEMENT), 204);
    assert_eq!(handle(ENTITLEMENT), 204, "a repeat is acknowledged");
    assert_eq!(handle("{"), 400);
    assert_eq!(handle(&"x".repeat(1024 * 1024 + 1)), 413);
    let wrong = signer.sign(&timestamp, PING);
    let forged = handler.handle(&wrong, &timestamp, ENTITLEMENT.as_bytes());
    assert_eq!(forged, 401);
    assert_eq!(handler.handle("", "", PING.as_bytes()), 401);

    let kind = tokio::time::timeout(Duration::from_secs(5), every.recv()).await;
    assert_eq!(kind.unwrap().as_deref(), Some("ENTITLEMENT_CREATE"));
    handler.shutdown().await;
    assert_eq!(handler.running(), 0);
    assert!(every.try_recv().is_err(), "the repeat reached a handler");
}

#[tokio::test]
async fn a_health_path_answers_without_a_signature() {
    let signer = Signer::new();
    let (listener, address) = listener();
    let (stop, stopped) = oneshot::channel::<()>();
    let events = WebhookEvents::new(signer.public_key())
        .path("/events")
        .health_path("/healthz");
    let server = tokio::spawn(events.serve_listener(listener, async {
        let _ = stopped.await;
    }));
    let get = |path: &str| format!("GET {path} HTTP/1.1\r\nHost: test\r\n\r\n");
    assert_eq!(send(address, get("/healthz")).await.status, 200);
    assert_eq!(send(address, get("/events")).await.status, 405);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

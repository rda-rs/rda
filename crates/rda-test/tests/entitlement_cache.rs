//! The client's cache repaired by an entitlement stream end to end:
//! entitlements the gateway never reported reach the cache through
//! reconciliation and webhook events, and the client still shuts down
//! promptly with the stream attached.

#![cfg(feature = "gateway")]
#![cfg(all(feature = "gateway", feature = "cache"))]

mod support;

use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda::monetization::{EntitlementChange, EntitlementEvents, EntitlementSource};
use rda::store::Store;
use rda_base::time::Clock;
use rda_cache::Cache;
use rda_http::route::Method;
use rda_model::id::{ApplicationId, EntitlementId};
use rda_model::json::FromJson as _;
use rda_model::monetization::Entitlement;
use rda_model::secret::Token;
use rda_rt::tokio::RealClock;
use rda_test::mock::MockResponse;
use support::{LIMIT, connected};
use tokio::time::timeout;

const ENTITLEMENTS: &str = "/applications/{application_id}/entitlements";
/// Bought before the bot connected; no event about it ever arrives.
const EARLIER: u64 = 1_300_000_000_000_000_001;
/// Bought while the bot runs; reported on the gateway.
const LATER: u64 = 1_300_000_000_000_000_002;
/// Bought while the bot runs; reported only as a webhook event.
const WEBHOOK_ONLY: u64 = 1_300_000_000_000_000_003;

// discord: developers/resources/entitlement.mdx, "Entitlement Object";
// type 8 is APPLICATION_SUBSCRIPTION.
fn entitlement(id: u64, fields: &str) -> String {
    format!(
        r#"{{"id": "{id}", "sku_id": "9", "application_id": "3", "user_id": "42", "type": 8,
        "deleted": false, "consumed": false{fields}}}"#
    )
}

fn parse(json: &str) -> Entitlement {
    Entitlement::from_json(&mut json.as_bytes().to_vec()).unwrap()
}

/// Waits until `check` holds for the cache.
async fn eventually(cache: &Cache, check: impl Fn(&Cache) -> bool) {
    let clock = RealClock::new();
    timeout(LIMIT, async {
        while !check(cache) {
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the cache catches up");
}

#[tokio::test]
async fn entitlements_the_gateway_missed_reach_the_cache() {
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let stream = EntitlementEvents::new(Store::in_memory_with_clock(clock)).no_reconciliation();
    let client = Client::builder(Token::new("test.token").unwrap())
        .entitlement_events(stream.clone())
        .build()
        .unwrap();
    let mut bot = connected(&client).await;
    let cache = Arc::clone(client.cache().expect("the client caches"));
    let (earlier, later) = (
        EntitlementId::new(EARLIER).unwrap(),
        EntitlementId::new(LATER).unwrap(),
    );
    assert!(cache.entitlement(earlier).is_none());

    // Reconciliation lists the one bought before the bot connected.
    let dates = r#", "starts_at": "2026-01-01T00:00:00+00:00", "ends_at": null"#;
    let listed = format!("[{}]", entitlement(EARLIER, dates));
    bot.discord
        .respond(Method::Get, ENTITLEMENTS, MockResponse::json(200, listed));
    bot.discord
        .respond(Method::Get, ENTITLEMENTS, MockResponse::json(200, "[]"));
    let report = stream
        .reconcile(ApplicationId::new(3).unwrap())
        .await
        .unwrap();
    assert_eq!(report.listed, 1);
    let cached = cache
        .entitlement(earlier)
        .expect("reconciliation cached it");
    assert!(cached.starts_at.is_some());

    // A gateway event reaches the cache by itself.
    let ends = r#", "starts_at": "2026-02-01T00:00:00+00:00",
        "ends_at": "2026-03-01T00:00:00+00:00""#;
    bot.connection
        .dispatch("ENTITLEMENT_CREATE", &entitlement(LATER, ends))
        .await
        .unwrap();
    eventually(&cache, |cache| cache.entitlement(later).is_some()).await;

    // A purchase reported only as a webhook event reaches the cache too.
    let webhook_only = parse(&entitlement(WEBHOOK_ONLY, ""));
    stream
        .deliver(
            EntitlementChange::Created,
            webhook_only,
            EntitlementSource::Webhook,
        )
        .await
        .unwrap();
    let webhook_only = EntitlementId::new(WEBHOOK_ONLY).unwrap();
    assert!(cache.entitlement(webhook_only).is_some());

    // A refund seen only as a webhook event leaves the cache.
    let refunded =
        parse(&entitlement(EARLIER, "").replace(r#""deleted": false"#, r#""deleted": true"#));
    stream
        .deliver(
            EntitlementChange::Deleted,
            refunded,
            EntitlementSource::Webhook,
        )
        .await
        .unwrap();
    assert!(cache.entitlement(earlier).is_none());
    assert!(cache.entitlement(later).is_some());

    // The stream keeps the client's REST client; shutdown still ends
    // without waiting for it.
    bot.stop_within(Duration::from_secs(5)).await;
}

//! `include_skus!` and the start-up check of the lock file.
#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]

use std::sync::Arc;

use rda::monetization::verify_skus;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::ApplicationId;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

rda::include_skus!("tests/skus.lock");

const LIST: &str = "/applications/{application_id}/skus";

// discord: developers/resources/sku.mdx, "List SKUs" example, with a
// consumable added.
const SKUS: &str = r#"[
    {"id": "1088510058284990888", "type": 5, "application_id": "788708323867885999",
     "name": "Test Premium", "slug": "test-premium", "flags": 128},
    {"id": "1088510053054906777", "type": 6, "application_id": "788708323867885999",
     "name": "Test Premium", "slug": "test-premium", "flags": 128},
    {"id": "1088510058284990889", "type": 3, "application_id": "788708323867885999",
     "name": "100 Coins", "slug": "100-coins", "flags": 4}
]"#;

fn http(discord: &MockDiscord) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&runtime, Arc::new(clock))
        .unwrap();
    http
}

#[test]
fn the_macro_reads_the_lock_like_the_model_does() {
    assert_eq!(skus::TEST_PREMIUM.get(), 1_088_510_058_284_990_888);
    assert_eq!(skus::COINS_100.get(), 1_088_510_058_284_990_889);
    let lock = rda_model::sku_lock::parse(skus::LOCK).unwrap();
    let ids: Vec<u64> = lock.iter().map(|sku| sku.id.get()).collect();
    assert_eq!(ids, [skus::TEST_PREMIUM.get(), skus::COINS_100.get()]);
}

#[tokio::test(start_paused = true)]
async fn the_lock_is_checked_against_discord_at_start_up() {
    let discord = MockDiscord::new();
    let http = http(&discord);
    let app = ApplicationId::new(788_708_323_867_885_999).unwrap();
    discord.respond(Method::Get, LIST, MockResponse::json(200, SKUS));
    verify_skus(&http, app, skus::LOCK).await.unwrap();

    // The consumable was deleted in the Developer Portal.
    let without_coins = SKUS.replace("1088510058284990889", "1088510058284990999");
    discord.respond(Method::Get, LIST, MockResponse::json(200, without_coins));
    let error = verify_skus(&http, app, skus::LOCK).await.unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("`COINS_100` (SKU 1088510058284990889) no longer exists"),
        "{message}"
    );
    assert!(verify_skus(&http, app, "pro = 1 durable").await.is_err());
}

//! SKUs, the entitlement pager and test entitlements against a mock
//! Discord.

use std::sync::Arc;

use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::monetization::EntitlementOwner;
use rda_http::route::Method;
use rda_model::id::{ApplicationId, EntitlementId, GuildId, SkuId, UserId};
use rda_model::monetization::SkuKind;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const ENTITLEMENTS: &str = "/applications/{application_id}/entitlements";
const ENTITLEMENT: &str = "/applications/{application_id}/entitlements/{entitlement_id}";
const SKUS: &str = "/applications/{application_id}/skus";

fn client(discord: &MockDiscord) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    http
}

fn app() -> ApplicationId {
    ApplicationId::new(7).unwrap()
}

fn entitlement(id: u64) -> String {
    format!(
        r#"{{"id": "{id}", "sku_id": "50", "application_id": "7", "user_id": "2", "type": 8,
        "deleted": false, "consumed": false, "starts_at": "2026-01-01T00:00:00+00:00",
        "ends_at": null}}"#
    )
}

fn entitlements(ids: impl IntoIterator<Item = u64>) -> MockResponse {
    let items: Vec<String> = ids.into_iter().map(entitlement).collect();
    MockResponse::json(200, format!("[{}]", items.join(",")))
}

#[tokio::test(start_paused = true)]
async fn entitlements_are_walked_oldest_first_with_filters() {
    let discord = MockDiscord::new();
    // Discord does not promise an order within a page; the pager sorts.
    discord.respond(Method::Get, ENTITLEMENTS, entitlements([12, 11]));
    discord.respond(Method::Get, ENTITLEMENTS, entitlements([12, 13]));
    discord.respond(Method::Get, ENTITLEMENTS, entitlements([]));
    let http = client(&discord);

    let all = http
        .entitlements(app())
        .user(UserId::new(2).unwrap())
        .skus([SkuId::new(50).unwrap(), SkuId::new(51).unwrap()])
        .exclude_ended(true)
        .page_size(2)
        .collect()
        .await
        .unwrap();
    let ids: Vec<u64> = all.iter().map(|entitlement| entitlement.id.get()).collect();
    assert_eq!(ids, [11, 12, 13], "the repeated entitlement is given once");

    let calls = discord.calls_to(Method::Get, ENTITLEMENTS);
    assert_eq!(calls.len(), 3, "the empty page ends the walk");
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/applications/7/entitlements?after=1&limit=2&user_id=2&sku_ids=50%2C51\
         &exclude_ended=true"
    );
    assert!(
        calls[1].path_and_query.contains("after=12&"),
        "{}",
        calls[1].path_and_query
    );
}

#[tokio::test(start_paused = true)]
async fn a_short_filtered_page_does_not_end_the_walk() {
    let discord = MockDiscord::new();
    // Filtered after the page was cut: fewer than asked for, but more
    // follow.
    discord.respond(Method::Get, ENTITLEMENTS, entitlements([11]));
    discord.respond(Method::Get, ENTITLEMENTS, entitlements([15]));
    discord.respond(Method::Get, ENTITLEMENTS, entitlements([]));
    let http = client(&discord);

    let all = http
        .entitlements(app())
        .exclude_ended(true)
        .page_size(3)
        .collect()
        .await
        .unwrap();
    let ids: Vec<u64> = all.iter().map(|entitlement| entitlement.id.get()).collect();
    assert_eq!(ids, [11, 15]);
    assert_eq!(discord.calls_to(Method::Get, ENTITLEMENTS).len(), 3);
}

#[tokio::test(start_paused = true)]
async fn guild_entitlements_without_a_user_parse() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        ENTITLEMENTS,
        MockResponse::json(
            200,
            r#"[{"id": "20", "sku_id": "50", "application_id": "7", "guild_id": "3",
            "type": 4, "deleted": false, "starts_at": null, "ends_at": null}]"#,
        ),
    );
    let http = client(&discord);

    let found = http
        .entitlements(app())
        .guild(GuildId::new(3).unwrap())
        .exclude_deleted(false)
        .collect()
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].user_id, None);
    let calls = discord.calls_to(Method::Get, ENTITLEMENTS);
    assert!(
        calls[0]
            .path_and_query
            .ends_with("guild_id=3&exclude_deleted=false")
    );
}

#[tokio::test(start_paused = true)]
async fn skus_are_listed() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        SKUS,
        MockResponse::json(
            200,
            r#"[{"id": "50", "type": 5, "application_id": "7", "name": "Pro",
            "slug": "pro", "flags": 260}, {"id": "51", "type": 6, "application_id": "7",
            "name": "Pro", "slug": "pro", "flags": 256}]"#,
        ),
    );
    let http = client(&discord);

    let skus = http.api().list_skus(app()).await.unwrap();
    let kinds: Vec<SkuKind> = skus.iter().map(|sku| sku.kind).collect();
    assert_eq!(kinds, [SkuKind::Subscription, SkuKind::SubscriptionGroup]);
    assert!(skus[0].is_available());
    assert_eq!(
        discord.calls_to(Method::Get, SKUS)[0].path_and_query,
        "/api/v10/applications/7/skus"
    );
}

#[tokio::test(start_paused = true)]
async fn test_entitlements_are_created_for_typed_owners_and_deleted() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        ENTITLEMENTS,
        MockResponse::json(
            200,
            r#"{"id": "30", "sku_id": "50", "application_id": "7", "guild_id": "3",
            "type": 4, "deleted": false}"#,
        ),
    );
    discord.respond(Method::Delete, ENTITLEMENT, MockResponse::no_content());
    let http = client(&discord);
    let sku = SkuId::new(50).unwrap();

    let created = http
        .create_test_entitlement(app(), sku, GuildId::new(3).unwrap())
        .await
        .unwrap();
    assert_eq!(created.guild_id, GuildId::new(3));
    let body: serde_json::Value =
        serde_json::from_slice(&discord.calls_to(Method::Post, ENTITLEMENTS)[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"owner_id": "3", "owner_type": 1, "sku_id": "50"})
    );

    assert_eq!(
        EntitlementOwner::from(UserId::new(2).unwrap()),
        EntitlementOwner::User(UserId::new(2).unwrap())
    );
    http.delete_test_entitlement(app(), EntitlementId::new(30).unwrap())
        .await
        .unwrap();
    assert_eq!(
        discord.calls_to(Method::Delete, ENTITLEMENT)[0].path_and_query,
        "/api/v10/applications/7/entitlements/30"
    );
}

const CONSUME: &str = "/applications/{application_id}/entitlements/{entitlement_id}/consume";
const COINS: u64 = 1_200_000_000_000_000_000;

/// Gives the coins the user bought
#[rda::command]
async fn claim(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    use rda::prelude::*;

    let now = ctx.http().clock().wall();
    let mut claimed = 0;
    for entitlement in ctx.entitlements() {
        if entitlement.sku_id.get() == COINS && entitlement.is_active(now) {
            entitlement.consume(&ctx).await?;
            claimed += 1;
        }
    }
    ctx.reply(format!("Claimed {claimed}")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn handlers_read_and_consume_the_payload_entitlements() {
    let bot = rda_test::bot::TestBot::new(|router| router.register(claim));
    bot.discord()
        .respond(Method::Post, CONSUME, MockResponse::no_content());

    let out = bot
        .slash("claim")
        .entitlement(COINS)
        .entitlement(5)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Claimed 1"));
    let calls = bot.discord().calls_to(Method::Post, CONSUME);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/applications/1000000000000000000/entitlements/1100000000000000000/consume"
    );

    let none = bot.slash("claim").send().await;
    assert_eq!(none.reply().unwrap().content(), Some("Claimed 0"));
}

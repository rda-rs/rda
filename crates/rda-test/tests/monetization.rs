//! SKUs, the entitlement pager and test entitlements against a mock
//! Discord.

#![cfg(feature = "gateway")]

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
        "/api/v10/applications/3/entitlements/1100000000000000000/consume"
    );

    // Each has its own ID.
    bot.discord()
        .respond_always(Method::Post, CONSUME, MockResponse::no_content());
    let invocation = bot.slash("claim").entitlement(COINS).entitlement(COINS);
    let out = invocation.user(7).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Claimed 2"));
    let calls = bot.discord().calls_to(Method::Post, CONSUME);
    assert_ne!(calls[1].path_and_query, calls[2].path_and_query);

    let none = bot.slash("claim").send().await;
    assert_eq!(none.reply().unwrap().content(), Some("Claimed 0"));
}

/// Counts the coin packs bought and not used yet
#[rda::command]
async fn packs(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    let unused = ctx
        .entitlements()
        .iter()
        .filter(|entitlement| {
            entitlement.sku_id.get() == COINS && entitlement.consumed != Some(true)
        })
        .count();
    ctx.reply(format!("Packs {unused}")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn granted_entitlements_appear_in_interactions_listings_and_the_ledger() {
    use rda::monetization::{ConsumableLedger, Redemption};
    use rda::store::Store;
    use rda_test::bot::{APPLICATION_ID, DEFAULT_USER_ID, TestBot};

    let bot = TestBot::new(|router| router.register(packs));
    let reply = |out: rda_test::bot::TestOutcome| out.reply().unwrap().content().map(str::to_owned);
    assert_eq!(
        reply(bot.slash("packs").send().await).as_deref(),
        Some("Packs 0")
    );

    let bought = bot.grant_entitlement(COINS, DEFAULT_USER_ID);
    let other = bot.grant_entitlement(COINS, 7);
    assert!(other.id > bought.id);
    assert_eq!(bought.user_id.map(UserId::get), Some(DEFAULT_USER_ID));
    assert_eq!(bought.application_id.get(), APPLICATION_ID);
    assert_eq!(
        reply(bot.slash("packs").send().await).as_deref(),
        Some("Packs 1")
    );
    assert_eq!(
        reply(bot.slash("packs").user(7).send().await).as_deref(),
        Some("Packs 1")
    );

    // A ledger credits it once and consumes it on the mock.
    let clock = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    let ledger = ConsumableLedger::new(Store::in_memory_with_clock(clock));
    let outcome = ledger
        .redeem(bot.http(), &bought, async |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(outcome, Redemption::Credited);
    assert_eq!(bot.discord().calls_to(Method::Post, CONSUME).len(), 1);
    assert_eq!(
        reply(bot.slash("packs").send().await).as_deref(),
        Some("Packs 0")
    );

    // The listing filters by user and says consumed.
    let application = ApplicationId::new(APPLICATION_ID).unwrap();
    let mine = bot
        .http()
        .entitlements(application)
        .user(UserId::new(DEFAULT_USER_ID).unwrap())
        .collect()
        .await
        .unwrap();
    assert_eq!(mine.len(), 1);
    assert_eq!((mine[0].id, mine[0].consumed), (bought.id, Some(true)));
    let all = bot
        .http()
        .entitlements(application)
        .page_size(1)
        .collect()
        .await
        .unwrap();
    let ids: Vec<_> = all.iter().map(|entitlement| entitlement.id).collect();
    assert_eq!(ids, [bought.id, other.id]);
    let fetched = bot
        .http()
        .api()
        .get_entitlement(application, other.id.cast())
        .await
        .unwrap();
    assert_eq!(fetched.consumed, Some(false));

    // An entitlement it never granted is unknown.
    let unknown = bot
        .http()
        .api()
        .consume_entitlement(application, EntitlementId::new(5).unwrap().cast())
        .await
        .unwrap_err();
    assert_eq!(unknown.code(), Some(10029));
}

/// Says who has paid
#[rda::command]
async fn paid(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    let owned = ctx.has_sku(rda_model::id::SkuId::new(COINS).unwrap());
    ctx.reply(format!("{owned}")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_command_asks_whether_a_sku_was_bought() {
    let bot = rda_test::bot::TestBot::new(|router| router.register(paid));
    let out = bot.slash("paid").entitlement(COINS).send().await;
    out.assert_replied_with("true");
    let out = bot.slash("paid").entitlement(5).send().await;
    out.assert_replied_with("false");
    // It has ended: the clock of a test starts in 1970.
    let out = bot.slash("paid").entitlement(COINS).edit(|payload| {
        payload["entitlements"][0]["ends_at"] = "1969-12-31T00:00:00Z".into();
    });
    out.send().await.assert_replied_with("false");
}

# Premium apps

Discord lets apps sell **SKUs**: subscriptions, durable items (bought
once, kept for good) and [consumable items](consumables.md) (coins, a potion). When a user
or a server buys one, Discord creates an **entitlement**. This page
shows how a bot gates features behind a SKU, offers it with a button,
checks entitlements and tests all of it without paying.

Selling SKUs needs a monetization-enabled app; set the SKUs up in the
Developer Portal first. All examples below assume `use rda::prelude::*;`.

## Gating a command

The simplest gate is one attribute:

```rust
use rda::model::id::SkuId;

const PRO: SkuId = SkuId::new(1_200_000_000_000_000_000).unwrap();

/// Exports the server's stats
#[command(requires_sku = PRO)]
async fn export(ctx: Ctx) -> Result {
    ctx.reply("Exported").await?;
    Ok(())
}
```

Users without an active entitlement to `PRO` do not reach the handler.
They get an ephemeral message with a premium button for the SKU instead.
The check reads the entitlements Discord sends with every interaction,
so it costs no request. Change the text with the `rda-premium-required`
translation key (see [Translations](translations.md)). The builder API
has the same gate: `CommandBuilder::requires_sku(sku)`.

### Naming SKUs with a lock file

Bare IDs are easy to mix up. Pin the app's SKUs by name in a
`skus.lock` file next to `Cargo.toml`, one per line:

```text
PRO = 1200000000000000000 subscription
COINS_100 = 1200000000000000001 consumable
```

Write it from Discord's list with `rda skus pull` (again after adding
SKUs; the names in the file are kept, so they can be edited), or in code
with `rda::model::sku_lock::render(&app.fetch_skus(&http).await?)`, and
keep it in the repository. `rda skus pull --check` fails while the file
is stale, for CI. `include_skus!` turns it into constants at compile
time; a missing or malformed file is a compile error:

```rust
rda::include_skus!("skus.lock");

/// Exports the server's stats
#[command(requires_sku = skus::PRO)]
async fn export(ctx: Ctx) -> Result { /* .. */ Ok(()) }
```

Whether the SKUs still exist cannot be known while compiling. Check it
at start-up, so a SKU deleted or changed in the Developer Portal stops
the bot with a clear message instead of failing for customers:

```rust
# rda::include_skus!("skus.lock");
# let (http, application_id): (Http, rda::model::id::ApplicationId) = any();
rda::monetization::verify_skus(&http, application_id, skus::LOCK).await?;
```

## The premium button

To offer a SKU anywhere else, add a premium button to a reply:

```rust
# let (ctx, PRO): (Ctx, rda::model::id::SkuId) = any();
ctx.reply("Unlock exports with Pro.")
    .component(Component::row([Button::premium(PRO)]))
    .await?;
```

Discord draws the button's label and price itself, so `Button::premium`
takes no label, emoji or custom ID, and clicking it sends the bot no
interaction. The purchase arrives as an entitlement.

## Checking entitlements in a handler

`ctx.has_sku(PRO)` tells a handler whether the user or the server has a
product now, for example to allow more in one command. For anything finer,
read the interaction's entitlements with `ctx.entitlements()`. It returns the invoking user's
and, in a server, the server's entitlements, ended and consumed ones
included. Check each with `is_active`:

```rust
# let (ctx, PRO): (Ctx, rda::model::id::SkuId) = any();
let now = ctx.http().clock().wall();
let pro = ctx
    .entitlements()
    .iter()
    .any(|entitlement| entitlement.sku_id == PRO && entitlement.is_active(now));
```

An entitlement is active when it is not deleted, not consumed, has
started and has not ended. This is the same rule `requires_sku` uses.
Take `now` from the client's clock, so tests with a test clock give the
same answer. `is_guild_subscription()` tells whether the entitlement
belongs to the server rather than to the user, and `is_test()` whether
it is a test entitlement.

Outside an interaction, list entitlements from Discord. The pager walks
them oldest first and fetches pages as you read:

```rust
# let (ctx, user): (Ctx, UserId) = any();
let app = ctx.application_id().await?;
let mut owned = app.entitlements(&ctx).user(user).exclude_ended(true);
while let Some(entitlement) = owned.next().await {
    let entitlement = entitlement?;
    println!("{user} owns {}", entitlement.sku_id);
}
```

Filter by `.guild(..)`, `.skus([..])`, `.exclude_ended(true)` and
`.exclude_deleted(false)`; `.limit(n)`, `.page_size(..)` (up to 100)
and `checkpoint()`/`resume(..)` work like on the other pagers. Outside a
handler the application ID comes from `client.capabilities()`.

To show when a subscription renews or ends, read the user's subscriptions
to the SKU:

```rust
# let (ctx, user, PRO): (Ctx, UserId, rda::model::id::SkuId) = any();
use rda::model::monetization::SubscriptionStatus as Status;

for subscription in ctx.http().subscriptions(PRO, user).collect().await? {
    let end = subscription.current_period_end;
    match subscription.status {
        Status::Active => println!("renews on {end}"),
        Status::Ending => println!("canceled, ends on {end}"),
        _ => {}
    }
}
```

Never use that status to give access: only entitlements say who has it.

`app.fetch_skus(&ctx)` lists the app's SKUs with their kind
(`SkuKind::Durable`, `Consumable`, `Subscription`, `SubscriptionGroup`).
Every subscription shows up twice: use the `Subscription` SKU, not the
`SubscriptionGroup` Discord creates next to it (lock files leave the
group out).

## Test entitlements

Monetization can be tried without paying. Create a test entitlement for
a user or a server; Discord then treats the SKU as bought until you
delete it. The user's Discord client must be reloaded to show it.

```rust
# let (ctx, app, PRO): (Ctx, rda::model::id::ApplicationId, rda::model::id::SkuId) = any();
let test = app.create_test_entitlement(&ctx, PRO, ctx.user_id()).await?;
// ... try the premium paths ...
app.delete_test_entitlement(&ctx, test.id).await?;
```

Pass a `GuildId` instead of a `UserId` for a guild subscription. Team
members can also buy SKUs in the app's test mode without being charged;
those entitlements count as tests too (`is_test()`).

In automated tests, `TestBot` from `rda-test` adds an entitlement to a
simulated interaction:

```rust
# let (bot, PRO): (rda_test::bot::TestBot, rda::model::id::SkuId) = any();
let out = bot.slash("export").entitlement(PRO).send().await;
assert_eq!(out.reply().unwrap().content(), Some("Exported"));
```

To test a purchase from end to end, grant it with
`bot.grant_entitlement(sku, user)`. From then on that user's
interactions carry the entitlement, and the test bot's mock Discord
lists it (`GET /applications/{id}/entitlements`), returns it by ID and
marks it consumed when your code consumes it. The returned entitlement
is what an `ENTITLEMENT_CREATE` event would carry; the test bot runs no
gateway, so pass it to the code under test yourself:

```rust
# let (bot, store, COINS): (rda_test::bot::TestBot, Store, rda::model::id::SkuId) = any();
use rda::monetization::{ConsumableLedger, Redemption};

let bought = bot.grant_entitlement(COINS, rda_test::bot::DEFAULT_USER_ID);
let ledger = ConsumableLedger::new(store);
let outcome = ledger.redeem(bot.http(), &bought, async |_| Ok(())).await?;
assert_eq!(outcome, Redemption::Credited);
// Consumed: a second redeem does not credit again.
assert_eq!(
    ledger.redeem(bot.http(), &bought, async |_| Ok(())).await?,
    Redemption::AlreadyCredited
);
```

An `EntitlementEvents` stream given `bot.http().clone()` takes it with
`stream.deliver(EntitlementChange::Created, bought, EntitlementSource::Gateway)`,
and its reconciliation finds the granted entitlements in the listing.
Responses you set for these routes with `respond` or `respond_always`
take precedence, to simulate Discord's errors.

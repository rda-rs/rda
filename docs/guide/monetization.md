# Premium apps

Discord lets apps sell **SKUs**: subscriptions, durable items (bought
once, kept for good) and consumable items (coins, a potion). When a user
or a server buys one, Discord creates an **entitlement**. This chapter
shows how a bot gates features behind a SKU, offers it with a button,
checks and consumes entitlements and tests all of it without paying.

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
translation key (see translating framework texts in the commands
chapter). The builder API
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
with `rda_model::sku_lock::render(&app.fetch_skus(&http).await?)`, and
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

For finer checks than a whole-command gate, read the interaction's
entitlements with `ctx.entitlements()`. It returns the invoking user's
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
let app = ctx
    .interaction()
    .ok_or_else(Error::needs_interaction)?
    .core
    .application_id;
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

`app.fetch_skus(&ctx)` lists the app's SKUs with their kind
(`SkuKind::Durable`, `Consumable`, `Subscription`, `SubscriptionGroup`).
Every subscription shows up twice: use the `Subscription` SKU, not the
`SubscriptionGroup` Discord creates next to it (lock files leave the
group out).

## Consumable items

A consumable can be bought again only after the app has **consumed**
the entitlement. Grant the item first, then consume. Consuming twice is
harmless (Discord ignores the second call), granting twice is not, and
the same purchase can reach the bot more than once: as an
`EntitlementCreate` event and in an interaction, from the gateway and
from a webhook event, in a REST listing, or in a handler retried after
a crash between granting and consuming.

A `ConsumableLedger` takes care of this. It keeps a record per
entitlement ID in the bot's store and runs your credit for the first
sighting only, then consumes the entitlement:

```rust
# async fn grant_coins(user: UserId, entitlement: rda::model::id::EntitlementId) -> Result { Ok(()) }
# let (ctx, store, COINS): (Ctx, Store, rda::model::id::SkuId) = any();
use rda::monetization::{ConsumableLedger, Redemption};

let ledger = ConsumableLedger::new(store.clone());
for entitlement in ctx.entitlements() {
    if entitlement.sku_id != COINS {
        continue;
    }
    let user = ctx.user_id();
    let outcome = ledger
        .redeem(&ctx, &entitlement, async |entitlement| {
            grant_coins(user, entitlement.id).await // your code
        })
        .await?;
    if outcome == Redemption::Credited {
        ctx.reply("100 coins added!").await?;
    }
}
```

Call `redeem` for every sighting: in the command, in the
`EntitlementCreate` handler, when listing. It returns `Credited` the
first time, `AlreadyCredited` afterwards, `InProgress` while another
delivery is crediting the same purchase, and `Deleted` or
`ConsumedElsewhere` for purchases that must not be credited. A failed
credit is not recorded, so the next sighting tries again; a failed
consume keeps the credit, and the next sighting only consumes. A
purchase refunded after its credit is not consumed (Discord would
refuse it); the ledger records it as finished.

`InProgress` is the one outcome that is not final: the other delivery's
credit may still fail, and then the purchase is still uncredited. In a
command, tell the user the purchase is being processed. In an
`EntitlementEvents` handler use `ledger.redeem_event(&event, ..)`, which
returns an error instead, so the change is not marked delivered and
reconciliation delivers it again (see below).

What survives a crash:

- **Claimed, credit not given:** the claim lapses after
  `claim_ttl` (10 minutes by default), and the next sighting credits.
- **Credit given, store down:** the ledger retries recording the credit
  for half of `claim_ttl`. If the store stays down, `redeem` returns the
  error and the claim lapses: the next sighting credits **again**.
- **Credited, not consumed:** the next sighting consumes only.
- **Consumed, not recorded:** the next sighting consumes again (Discord
  ignores it) or records the consume from the payload.

On these stores, the windows the ledger cannot close alone are a crash
after your credit committed and before the ledger recorded it (a few
milliseconds) and a store that fails for that long: the next sighting
credits again. Close it by making the
credit idempotent per entitlement ID (a unique key on the ID in your
database), which is why the entitlement is passed to the credit, or
use Postgres (below). A
consumed entitlement the ledger never credited is never credited, so a
ledger that lost its records does not hand out every past purchase
again. Use a durable store: `Store::memory` forgets everything on
restart. The records (`rda:ledger:{id}`) never expire: a ledger that
forgot a purchase could credit it again from an old payload.

### On Postgres: credit and record in one transaction

On a store made with `Store::postgres` (or `Store::from_postgres`),
`ConsumableLedger::new` uses a transactional ledger by itself. Its
records live in the table `consumable_ledger`, keyed by the entitlement
ID, and `redeem_transactional` gives your credit the open transaction
that holds the entitlement and has written its record:

```rust
# let (ctx, ledger, entitlement): (Ctx, rda::monetization::ConsumableLedger, rda::monetization::Entitlement) = any();
let outcome = ledger
    .redeem_transactional(&ctx, &entitlement, async |entitlement, credit| {
        if let Some(buyer) = entitlement.user_id {
            credit.add_balance(buyer.get(), "coins", 100).await?;
        }
        Ok(())
    })
    .await?;

// Later, in the shop command:
let wallet = ledger.postgres().unwrap();
let coins = wallet.balance(ctx.user_id().get(), "coins").await?;
match wallet.spend(ctx.user_id().get(), "coins", 30).await? {
    Some(left) => { /* hand out the item */ }
    None => { /* not enough coins */ }
}
```

The balance and the record commit together, so there is no
double-credit window: a crash before the commit rolls both back (the
next sighting credits), a crash after it leaves both (the next sighting
only consumes), and a second process that sees the purchase at the same
time gets `InProgress` while the first holds it and `AlreadyCredited`
after. A failed commit is safe either way; the next sighting finds out
whether it went through. Balances live in the `balances` table and
never go below zero (`spend` returns `None` instead). To credit in
tables of your own, enable the `tokio-postgres-07` feature and run your
statements on `credit.connection()`: they commit with the record. The
plain `redeem` also works on Postgres, but your credit then runs outside
the transaction and keeps the small window described above.

There is no claim to lapse on Postgres: a process that stops releases
the purchase at once. `claim_ttl` bounds how long a credit transaction
may sit idle before the server ends it (nothing is credited then).
A purchase credited but never consumed (the process stopped in
between, in a command with no later sighting) keeps the user from
buying the item again. `ledger.finish_pending(&http)` consumes such
purchases (it never credits), and
`EntitlementEvents::finish_ledger(ledger)` runs it with every
reconciliation pass.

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
let out = bot.slash("export").entitlement(PRO.get()).send().await;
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

let bought = bot.grant_entitlement(COINS.get(), rda_test::bot::DEFAULT_USER_ID);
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

## Entitlement events

Discord reports entitlement changes as events:

- `EntitlementCreate`: a user or server bought something, or a test
  entitlement was created.
- `EntitlementUpdate`: an entitlement changed. For a subscription,
  Discord sends it when the subscription ends, with `ends_at` saying
  when; renewals do not change the entitlement.
- `EntitlementDelete`: Discord removed an entitlement (a refund, or a
  deleted test entitlement). Entitlements are not deleted when they
  expire; check `ends_at`.

```rust
# Client::from_env()?
.on(async |event: EntitlementCreate| {
    println!("SKU {} bought (entitlement {})", event.sku_id, event.id);
    Ok(())
})
```

They need no intent. They have no server the bot must be in, so they
arrive on shard 0. Bots that receive interactions over HTTP get the same
events as webhook events (feature `webhook-events`, see the HTTP
interactions chapter).

### One stream for the gateway and webhook events

A bot that receives entitlement events both on the gateway and as
webhook events sees each change twice, and Discord retries webhook
events it thinks were lost. `EntitlementEvents` merges the sources and
runs its handlers once per change:

```rust
# use rda::webhook_events::WebhookEvents;
# let (store, public_key): (Store, rda_rt::crypto::PublicKey) = any();
use rda::monetization::{EntitlementChange, EntitlementEvents};

let entitlements = EntitlementEvents::new(store.clone()).on(async |event| {
    if event.change == EntitlementChange::Created {
        println!("{:?} bought SKU {}", event.entitlement.user_id, event.entitlement.sku_id);
    }
    Ok(())
});

let webhooks = WebhookEvents::new(public_key).entitlement_events(entitlements.clone());
Client::from_env()?
    .store(store)
    .entitlement_events(entitlements)
    .run()
    .await?;
```

A change is recognized by the entitlement's ID and its state: start,
end, deleted and consumed. Events carry no ID of their own. The states
seen are kept in the store (`rda:entitlement:{id}`, never expiring), so
several processes sharing it, and a restarted process, recognize them
too. A repeat does not reach the handlers, and neither does a change
that arrives after a later one (a webhook's create after the gateway's
update, anything after a delete). `event.source` says where the change
was seen first.

Webhook events carry no start or end date. Such a copy counts as the
same state as a known one with the same deleted and consumed flags,
whichever source came first, so it is not delivered twice. The end of
a subscription reported only by a webhook event therefore looks like
its creation; it reaches the handlers through reconciliation.

A change counts as delivered once every handler returned `Ok`. While
its handlers run, copies from other sources are dropped (a claim older
than 10 minutes counts as left by a stopped process). After a failure,
or if the process stopped, the change stays undelivered, and only a
later copy delivers it. The gateway never sends an event twice, and the
webhook receiver answers Discord before the handlers run, so Discord
does not retry it either: the copy that comes for sure is the next
reconciliation pass, which runs hourly by default (see below). With it,
handlers run at least once per change still visible in Discord's
listing and, barring failures, exactly once. A webhook event that
arrives while the client is still starting waits up to two minutes for
its REST client. An `HttpBot` serving the webhook events gives the
stream its REST client by itself; a stream behind a standalone
`WebhookEvents` server needs one from `EntitlementEvents::http`. An event passes as `via` to REST helpers, so a consumable
can be redeemed right in the handler with
`ledger.redeem_event(&event, ..)`.

The plain `EntitlementCreate`, `EntitlementUpdate` and
`EntitlementDelete` handlers still see every gateway event.

### Reconciliation

Events can be missed: the bot was offline, the gateway connection
dropped, Discord disabled the webhook endpoint, or a handler failed.
Reconciliation lists the app's entitlements from Discord and delivers
every change the stream has not seen, with
`EntitlementSource::Reconciliation`. A stream attached to a client runs
it hourly by default; change the interval or turn it off:

```rust
# use rda::monetization::{EntitlementEvent, EntitlementEvents};
# let store: Store = any();
# let handler = async |event: EntitlementEvent| -> Result { Ok(()) };
use std::time::Duration;

let entitlements = EntitlementEvents::new(store.clone())
    .reconcile_every(Duration::from_secs(15 * 60)) // or .no_reconciliation()
    .on(handler);
```

An entitlement the stream never saw arrives as `Created`, one with a
new state as `Updated`, a deleted one as `Deleted`. Entitlements first
seen already consumed or deleted are recorded without running the
handlers. Unconsumed purchases whose credit failed are delivered again,
so a handler that redeems them with a `ConsumableLedger` finishes the
job. Several processes sharing a store take turns: only one runs each
pass.

Ended entitlements are not listed, so the end of a subscription is
noticed by its absence: an entitlement the previous pass listed and
this one does not is fetched and delivered as `Updated` with its end
date. A subscription that started and ended between two passes, with
all its events missed, is not recovered. The listed entitlements also go into the client's cache, which
then knows purchases made before the bot connected.

On a store that knows nothing yet (the first deployment, or
`Store::memory` after a restart) the first pass delivers every active
entitlement once as `Created`. Without a client, run a pass with
`entitlements.reconcile(application_id)`, or the loop with
`run_reconciliation(application_id, interval, stop)`.

The cache keeps the entitlements it has seen in these events (and,
with an `EntitlementEvents` stream, in webhook events and
reconciliation):
`cache.entitlement(id)`, `cache.user_entitlements(user)` and
`cache.guild_entitlements(guild)`. It starts empty. Without a stream it
only learns from gateway events, so it does not know about purchases
made before the bot connected; a stream's reconciliation fills it in,
and otherwise list them from Discord when you need a complete answer. A
default sweeper removes ended entitlements; turn the resource off with
`CachePolicy::default().entitlements(false)`.

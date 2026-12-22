# Consumable items

Items a user buys and uses up, such as coins.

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
again. Use a durable store: `Store::in_memory()` forgets everything on
restart. The records (`rda:ledger:{id}`) never expire: a ledger that
forgot a purchase could credit it again from an old payload.

## On Postgres: credit and record in one transaction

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

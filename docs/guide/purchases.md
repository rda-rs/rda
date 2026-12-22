# Follow purchases

Tell when a user buys, renews or cancels, and miss none of it.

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
events as webhook events (feature `webhook-events`, see
[HTTP interactions and webhook events](http-interactions.md)).

## One stream for the gateway and webhook events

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

## Reconciliation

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
`Store::in_memory()` after a restart) the first pass delivers every active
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

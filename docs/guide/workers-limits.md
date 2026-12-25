# Rate limits and replays on Workers

A Worker (feature `worker-09`, see [Cloudflare Workers](workers.md)) forgets
everything between two requests. This is how it shares
rate limits and notices a repeated request.

## Shared rate limits

Every request builds its own REST client, and a client limits only its
own requests. A bot that sends many requests from many isolates at once
can then exceed Discord's per-route buckets or its global limit (50
requests per second) together, and collect 429s. A Durable Object can
keep the limits for every isolate instead:

```toml
[durable_objects]
bindings = [
  { name = "JOBS", class_name = "BotJobs" },
  { name = "RDA_RATE_LIMITS", class_name = "BotRateLimits" },
]

[[migrations]]
tag = "v1"
new_sqlite_classes = ["BotJobs", "BotRateLimits"]
```

(Add a new migration with a new tag instead when `v1` is already
deployed.) Declare the class in your crate:

```rust,ignore
use worker::wasm_bindgen;
use worker::{DurableObject, Env, Request, Response, durable_object};

#[durable_object]
pub struct BotRateLimits(rda::workers::SharedRateLimits);

impl DurableObject for BotRateLimits {
    fn new(state: worker::State, env: Env) -> Self {
        rda::workers::init_logs(&env);
        Self(rda::workers::SharedRateLimits::new(state, env))
    }

    async fn fetch(&self, request: Request) -> worker::Result<Response> {
        self.0.fetch(request).await
    }
}
```

That is all: when the Worker has a binding named `RDA_RATE_LIMITS`
(`rda::workers::RATE_LIMITS_BINDING`), every REST client the adapter
builds (in `handle`, `scheduled` and the job queue) asks the object
before it sends an ordinary bot request and tells it what Discord
answered. The object follows the same rules as a single RDA client: it
learns each route's bucket from Discord's headers, lets one request at a
time through on a route whose bucket it does not know yet, keeps the
remaining requests of every bucket, closes a bucket or the global limit
on a 429 until its `Retry-After`, and counts the global limit in
one-second windows. A bot with a higher global limit uses
`SharedRateLimits::new(state, env).global_limit(n)`.

Interaction responses and follow-ups never wait for the object: they are
exempt from the global limit, and the three-second deadline matters more.
Webhook-token and OAuth2 requests also go directly.

Each limited request costs two small requests to the object (before and
after), and one object serves the whole bot, so it adds a little latency
to every limited request. If the object cannot be reached, a
request is sent without it and a warning logged; a request that would
wait more than 15 seconds is sent anyway, and Discord's 429 handling of
the client takes over. The object keeps the limits in memory: after the
runtime evicts it, it learns the buckets again from the next responses.
For a REST client you build yourself, pass
`rda::workers::shared_rate_limits(&env, "RDA_RATE_LIMITS")?` to
`HttpBuilder::transport`.

## Refusing replays across requests

Discord's signature covers the timestamp and the body, so a captured
request verifies again while its timestamp is within the signature
window (15 seconds either way). A Cloudflare D1 database lets every
isolate see the interaction IDs the others received:

```toml
# wrangler.toml
[[d1_databases]]
binding = "DB"
database_name = "my-bot"
database_id = "<the ID `wrangler d1 create my-bot` printed>"
```

```rust,ignore
use rda::workers::D1ReplayStore;

rda::workers::handle(request, env, context, |env| {
    let key: PublicKey = env.var("DISCORD_PUBLIC_KEY")?.to_string().parse()?;
    Ok(HttpBot::builder(key)
        .commands(ping)
        .replay_store(D1ReplayStore::from_env(env, "DB")?))
})
.await
```

The store creates its table (`rda_interactions`) on first use; to
create it in a migration instead, use `D1ReplayStore::SCHEMA`. Each
interaction costs one small write, and expired IDs are deleted as new
ones arrive. If D1 fails, the request is still handled (and a warning
logged), so an outage of the database does not take the bot down.

Workers KV is not offered for this: it is eventually consistent and has
no atomic insert, so two locations could both accept the same replay.
On a server, any `Store` works the same way
(`.replay_store(store.clone())`); see
[HTTP interactions](http-interactions.md#several-replicas).

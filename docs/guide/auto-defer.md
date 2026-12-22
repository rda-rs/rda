# Answer when workers are down

You need this when you run the [gateway proxy](gateway-proxy.md) with
Redis and deploy workers often.

This is off by default and works with the Redis broker only. A worker that is down, restarting or far behind reads an interaction
too late to answer it within Discord's 3 seconds, and the user sees
"The application did not respond". With `--auto-defer-after 2s` (or
`RDA_PROXY_AUTO_DEFER_AFTER`; 500ms to 2500ms, off by default) the
proxy defers an interaction that no worker has read that long after
it was published. It sends what the worker's own automatic defer
would: a "thinking..." placeholder (type 5, ephemeral for
`ephemeral` commands) for a command, a silent acknowledgement (type
6) for a component or a modal submitted from one, and the worker
fills it in once it gets there (its `reply` edits the placeholder,
its `update` edits the message). The callback carries the
interaction token only, never the bot token.
- *Who answers.* Before any initial response, the proxy and the
  worker take the interaction's claim in Redis (`SET NX`, kept 15
  minutes). Whoever is first answers; the other side knows from the
  claim what was sent, so the two never both answer. Workers on
  `Broker::redis` do this on their own. A worker that lost its claim
  counts it in `rda_interaction_claims_lost_total`.
- *When the defer fails.* The proxy's claim says "being sent" until
  its defer completes. Once Discord accepted the defer, the proxy
  confirms the claim; when Discord refused it (for example because
  the interaction expired) or the request did not get through, the
  proxy releases the claim again, deleting it only if it still holds
  the proxy's own value. A worker that gets there in time then sends
  the initial response itself, as if the proxy had never been
  involved. A worker that finds the claim still being sent waits for
  it to be confirmed or released (at most 3 seconds) and goes on
  accordingly.
- *What is never deferred.* The workers publish which commands,
  components and modals the proxy may defer, from their `defer` and
  `ephemeral` settings. Commands and components with `defer = off`
  (use it for handlers that open a modal), groups whose subcommands
  set their own settings, autocomplete (it cannot be deferred), in-memory
  Views, collectors' custom IDs and handlers that are not a router are
  never deferred by the proxy. Without a registry (no worker ran
  for five minutes) nothing is deferred.
- *Read means delivered.* An interaction counts as read once a
  worker's consumer took its stream entry, whether or not the handler
  has started; from then on the worker's own automatic defer applies.
  NATS and Kafka do not tell the proxy that cheaply, so the flag is
  refused with them.
- *Metrics.* `rda_proxy_gateway_auto_defer_total{outcome}` counts
  `sent`, `failed` (the claim was released for the workers), `read`
  (a worker read it in time), `answered` (a
  worker answered first), `late` (no decision in time, or Redis
  failed), `skipped` (not in the registry, or `defer = off`) and
  `dropped` (more than 4096 waiting).
- *Limits.* If Redis fails after the proxy claimed an interaction,
  so that the claim can be neither confirmed nor released, a worker
  that finds it waits 3 seconds and then takes the interaction as
  deferred; if the defer had in fact failed, the worker's first
  answer fails like any answer to an expired interaction. A defer
  whose request failed in transit may still have reached Discord; a
  worker that then answers is told the interaction was already
  acknowledged. If Redis does not answer a worker's claim within half
  a second, the worker answers without it.

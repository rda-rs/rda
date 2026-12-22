# When the bot does not start

What the bot does when Discord refuses it, when it crashes again and
again, and when Discord itself is down.

`run` returns an error, instead of retrying forever, when:

- the token is rejected (reset it in the Developer Portal),
- a privileged intent the bot asks for is not enabled in the Developer
  Portal (the message names it),
- command sync fails, for example because of the
  [removal guard](command-sync.md),
- a gateway connection stops for good, for example after the token was
  reset while the bot was running,
- starting the shards would use the reserve of the daily
  [session starts](session-starts.md) (the message says when they reset).

## Restart loops

An orchestrator restarts a bot that exits, and a bot with a revoked token
would then reconnect again and again. With a durable store
(`ClientBuilder::store`, for example on Redis), the client remembers
such errors: when a run stops with a configuration error (a rejected
token, privileged intents the application may not use (found before
connecting, or by a gateway close with 4014), a gateway connection closed
for good with code 4004 or 4010 to 4013 for a bad token or shard setting,
a refused proxy secret),
the next start with the same token, intents and
shard range waits before it contacts Discord. The wait is 1 minute,
doubles with each such error in a row up to 30 minutes, and counts from
the failure in the store's time, so a restart does not shorten it.
While it waits, the bot's `/healthz` passes (restarting would only start
the wait over) and `/readyz` fails with the state `fatal` and the last
reason. Changing the intents or the shard range, or using another token,
starts at once; the record is deleted once a run is fully ready and
expires after a day. Once you fixed the cause, `rda fatal clear` (see
[the CLI](cli.md#rda-fatal-the-crash-loop-marker)) deletes it by hand so
the next start connects at once; `rda fatal status` shows it. Exceeding
the session start reserve is not such an error: it exits with code 75
and is not delayed.

`rda-proxy gateway` keeps the same record in its Redis, under the same
key, so a proxy and the bot's workers or clients with the same token and
key prefix see each other's. A proxy that exits with code 78 (a rejected
token, including a 401 from `GET /gateway/bot`, a gateway close with
4004, 4010, 4012, 4013 or 4014, or 4011 when it cannot
[reshard](resharding.md#resharding-across-processes), for example with
`--gateway-url`) writes it; the next start with the same token,
`--intents` and `--shards` waits before it contacts Discord, logs what
went wrong and what to fix, and answers `/healthz` with
`fatal: <reason>` (status 200) while `/readyz` fails. In coordinated
mode a 4011 starts a reshard instead and writes nothing. The record is
deleted once every shard of a run has a session. After fixing the cause,
run `rda-proxy fatal clear` with the proxy's options or `RDA_PROXY_*`
variables (for example `kubectl exec` into the pod) to delete it so the
next start connects at once; `rda-proxy fatal status` shows it. Both
contact only Redis.

Temporary problems (network errors, Discord restarting a gateway
connection, rate limits) are handled inside the client: it reconnects and
resumes the session, and it waits out rate limits before sending.

A shard whose connection keeps failing the same way (five times in ten
minutes, or three times for a close code RDA does not know) does not
stop the bot either. It uses its *reconnect budget* up: it logs an error
naming the last failure, counts
`rda_gateway_reconnect_budget_exhausted_total{shard}`, reports the shard
as `backing_off` with the degraded mode `reconnect_budget_exhausted` in
the [health](metrics.md#the-bots-metrics-endpoint), stays offline for 30 minutes,
and then starts over with a new session. Every new session still waits
for the identify queue and the [session starts](session-starts.md), so
the loop never spends them quickly. Look at the network between the bot
and Discord (proxies, firewalls, DNS) and at Discord's status page.

## REST outages and circuit breakers

When part of Discord's API has an outage, requests fail slowly: each
waits for a timeout or a server error, and reads are tried up to three
times. Retries are capped for the whole client: within ten seconds at
most a tenth of the requests sent, and at least five per second, so
they never multiply the load on a struggling API. To keep a bot
responsive, the REST client has circuit breakers
for five groups of routes (`messages`, `members`, `guild-admin`,
`webhooks`, `other`) and for the host it sends to (`discord.com`, or
`proxy` with a [REST proxy](rest-proxy.md)):

- When at least 20 requests of a group were sent in the last 30 seconds
  and half of them failed on Discord's side (a `5xx` status, a timeout or
  a connection error), its breaker opens. Requests of the group then fail
  at once with `HttpError::CircuitOpen` (with a `retry_after`) instead of
  being sent, and failed requests are no longer retried.
- After 15 seconds, one request goes out as a probe. If Discord answers
  it, the breaker closes; if it fails, the breaker stays open twice as
  long, up to five minutes.
- Rate limits (`429`) and client errors (`4xx`) never open a breaker.
  Interaction responses never pass one: they are always attempted.
- When the host's breaker or all five groups' breakers are open, the
  bot's health reports the `gateway_only` degraded mode (also in
  `rda_degraded_mode{mode="gateway_only"}`): events still arrive, but
  REST calls fail. The bot stays ready, since restarting it would not
  help.
- While the bot is gateway-only, its replies are held back instead of
  failing at once: sending a message (`POST
  /channels/{channel_id}/messages`), editing one (`PATCH
  /channels/{channel_id}/messages/{message_id}`) and adding or removing
  its own reaction (`PUT`/`DELETE
  .../reactions/{emoji_name}/@me`) wait for the breakers to close. Each
  waits at most its `max_wait` (10 seconds for a handler's request by
  default) and never more than 30 seconds, and at most 1,000 requests
  wait at a time; past either limit the request fails with
  `HttpError::CircuitOpen`. As soon as a probe succeeds, the waiting
  requests go out. Webhook messages, every other route and requests
  whose own group alone is open still fail at once. The waiting requests
  are the `rda_rest_gateway_only_queued` gauge; those given up count in
  `rda_rest_gateway_only_dropped_total{reason}` (`expired`,
  `queue_full`). If drops keep rising during an outage, the bot is
  answering more than it can hold; the users see no reply.
- Downloads from Discord's CDN (`Http::download`, attachment helpers)
  have a breaker of their own, `cdn`, under the same rules. A CDN outage
  never stops API requests, and an API outage never stops downloads or
  counts toward `gateway_only`.
- The state of every breaker is the `rda_rest_circuit_state{class}`
  metric (0 closed, 1 half-open, 2 open) and `Http::circuit_state`.

A second breaker protects the invalid request limit (Discord bans the
IP address after 10,000 responses of 401, 403 or 429 in ten minutes): a
guild that answers `403 Forbidden` ten times within a minute, usually
because the bot lost a permission there, gets no requests but
interaction responses for five minutes. They fail with
`HttpError::GuildForbidden` instead.

Breakers are on by default; `HttpBuilder::circuit_breakers(false)` turns
both kinds off.

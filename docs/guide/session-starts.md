# Session starts

Discord limits how often a bot may start new sessions per day. You need
this when you run many shards or restart often.

Every IDENTIFY (a new session; resuming one is free) uses one of the
bot's daily session starts: 1,000 a day for most bots, more for large
bots. When they run out, Discord ends every session of the bot and
resets its token. The client therefore counts them:

- It reads `session_start_limit` from `GET /gateway/bot` at start-up,
  counts every IDENTIFY its shards send (at start-up, after Discord
  invalidated a session, and for a new generation of shards when it
  [reshards](resharding.md)), and reads the limit again when it resets,
  every ten minutes, and after a shard stopped for good. All shards of a
  process share one count and one read at a time.
- It keeps a reserve of `max(5, 2% of the shard count)` starts for
  single shards that must start a new session
  (`ClientBuilder::session_start_reserve(n)` sets another size).
  Several shards starting sessions at once (start-up, a new generation,
  or every shard after an outage) may not dig into it: the client checks
  start-up and a new generation before any shard connects, and a shard
  that would take a start below the reserve while others identify stops
  the client. `run` then returns an error that says when the limit
  resets, and `rda_fatal_state{reason="session_starts_exhausted"}` is
  set.
- A single shard with no start left at all waits, offline, until the
  limit resets, and then identifies.

`ClientBuilder::allow_mass_identify()` lets a deployment use the reserve
anyway, down to the last start; use it only when you know the limit
will last, for example right after it reset. `rda_gateway_session_starts_remaining`
shows the count; alert well before it reaches the reserve.

With a store that several processes share (Redis or PostgreSQL), the
processes of one bot share one count too. Each process writes every
answer of `GET /gateway/bot` it reads into the store, reads the shared
count before one of its shards takes a start and before it checks a
start-up or a new generation, and takes every start of its own from the
shared count as well. A process therefore sees the starts of the other
processes at once, not only when it next reads the limit. The shared
count is one entry (`rda:session-starts`) that expires a day after the
limit resets. When the store cannot be reached, each process goes on
with its own count and logs a warning; the store never keeps a shard
from identifying. Two processes may still read the same count a moment
before both take a start from it, which the reserve covers.

Without a shared store, raise the reserve with
`ClientBuilder::session_start_reserve(n)` when several processes run
shard ranges of one bot and may start at the same moment: each counts
only its own starts until it reads the limit again, so they can see the
full count at once. A reserve of 0 lets every start be used, like
`allow_mass_identify()`. The size stays when the client
[reshards](resharding.md).

A bot whose `#[rda::main]` returns this error exits with code 75
(`EX_TEMPFAIL`), not 78: the setup is fine and a start after the reset
works. An orchestrator that restarts at once only meets the same error
again; let it back off, or alert on the exit code.

`rda-proxy gateway` counts the starts of its shards the same way (from
its own `GET /gateway/bot`; not with `--gateway-url`, which skips that
request), shares the count with the bot's other processes through its
Redis store like a client with a shared store, refuses to start a shard
range whose identifies would use the reserve, and stops when a shard
does. It then exits with code 75. Its
`--allow-mass-identify on` (`RDA_PROXY_ALLOW_MASS_IDENTIFY`) and
`--session-start-reserve <N>` (`RDA_PROXY_SESSION_START_RESERVE`) do what
the two builder methods do, and its `/metrics` shows
`rda_gateway_session_starts_remaining`.

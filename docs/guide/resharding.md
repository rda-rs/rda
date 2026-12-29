# Resharding

You need this from about 2,500 servers. RDA picks the number of shards
itself; this page explains what happens when a running bot needs more.

When a bot grows into more guilds than its shard count allows, Discord
closes a shard with close code 4011 (sharding required). With automatic
sharding (no shard range), the client reshards on its own, without
downtime:

1. It reads the shard count Discord now recommends (`GET /gateway/bot`;
   at least one more than before, and a multiple of the number set with
   `Sharding::multiple_of`) and starts a new generation of shards with it, next to the
   running ones.
2. While both generations run, every event reaches the bot twice. Each
   dispatch is handled once, from whichever generation delivered it
   first (recognized by its event name and payload). The guilds of the
   closed shard receive nothing until the new generation is connected.
3. Once every new shard received `READY`, the client cuts over:
   commands, voice, health and shard-affine jobs move to the new shards,
   and the old shards close. What they had already received is still
   handled. Calls join their channel again through the new shards, which
   makes a short gap in the sound.
4. For 30 seconds after the cut-over, late copies from the new
   generation of events the old one delivered are dropped.

Around the cut-over, events of one guild may arrive from both
generations, so one can overtake an earlier one by the lag between the
connections. The new shards identify at the pace of the identify queue,
so a large bot takes a while to cut over; the log shows the start
(`Discord requires more shards`) and the cut-over. Every new shard uses a
daily session start (see [session starts](session-starts.md)): if the new
generation would leave less than the reserve, the client stops with an
error instead of starting it.

[Persisted sessions](updating.md#zero-downtime-deploys) go along: at
shutdown the sessions of the new shards are saved. If a session lease is
lost while the new shards connect, the client stops with `sharding-required`, and
a restart continues with the new count.

## Resharding across processes

When the shards are split across processes (each runs a shard range)
and the processes share a store (Redis or PostgreSQL), they reshard
together. They agree on a *shard generation* through one entry in the
store (`rda:shard-generation`): generation 0 is the configured shard
count, and every reshard adds one.

1. The process whose shard got 4011 reads the recommended count and
   asks for the next generation in the store. If several processes ask
   at once, one request wins and the others join it. The closed shard
   stays stopped: its guilds receive nothing until the cut-over.
2. Every process sees the request within a second and starts its part
   of the new generation: its shard range scaled to the new count (a
   process running `0..8/16` runs `0..16/32` after a reshard to 32), so
   the processes split the new shards between them without further
   setup. The new shards identify through the shared identify queue and
   fill the cache, but their events reach no handler yet, and their
   interactions are left to the old shards: the old generation keeps
   serving.
3. Once all of its new shards received `READY`, a process reports them
   ready in the store. The report that completes the new generation
   cuts over.
4. Every process sees the cut-over within a second, hands its events to
   the new shards, moves commands, health and jobs to them, and keeps
   its old shards running for 5 more seconds before closing them, so
   that no event falls between two processes switching at slightly
   different moments.

Within one process, an event both generations deliver is handled once,
as above. Across processes it may be handled twice during those
5 seconds: a guild's old shard can run in one process and its new shard
in another. Keep handlers idempotent where that matters (most Discord
actions are). A new generation that is not ready in time (twice what
the identify pacing needs, at least two minutes; for example because a
process crashed) is given up, and the process with the closed shard
asks again. If the new shards of this process would leave less than the
session start reserve, it stops with an error instead of asking.

A process that restarts later reads the current generation and scales
its configured range the same way, so the configuration does not change
after a reshard. All processes of a bot must run a version that knows
shard generations. `rda_gateway_shard_generation` shows the generation a
process serves, and `rda_gateway_reshards_total{outcome}` counts
`requested`, `cut_over` and `aborted`.

To grow ahead of Discord's 4011 (before a launch that will add many
guilds, say), ask for the next generation by hand with
[`rda reshard`](cli.md#rda-reshard-shard-generations):
`rda reshard request --shards 32` writes the request the processes then
follow as above, and `rda reshard status` shows the generation they run
and how far a prepared one is. The request by hand allows the longest
preparation (one identify at a time). It checks the bot's shared
session start count first and is refused when the remaining starts do
not cover the new shards plus the reserve, or when no running process
has recorded Discord's count since it reset; `--force` requests anyway.

With [persisted sessions](updating.md#zero-downtime-deploys), every generation
keeps its own session records and leases (shard 0 of the old and of the
new generation never share one). A process takes the leases of its new
shards before starting them; at shutdown it saves the sessions of both
its serving and its prepared shards, and a restart resumes the sessions
of the generation the bot runs. A deploy during a reshard therefore
resumes the serving shards (the prepared ones connect anew), and a
deploy after it resumes the new shards. After the cut-over the old
shards close with code 1000, which ends their sessions, and release
their leases.

With a shard range and no shared store, 4011 stays fatal: `run` returns
an error, and the processes must be restarted with the new shard count.
`.sharding(Sharding::new().without_resharding())` makes it fatal always;
without a shard range a plain restart is then enough, because the count is read
again at every start.

The [gateway proxy](gateway-proxy.md)
takes part in the same protocol through its Redis (it always has a
shared store): each `rda-proxy gateway` scales its `--shards` range,
takes the leases of its new shards in the new generation, connects them
with their events neither published nor applied to its cache, reports
them ready, and at the cut-over publishes from the new shards, announces
the new shard count to the workers (which route their commands by it)
and closes the old shards with code 1000 after 5 seconds. An event both
generations of one proxy deliver is published once; across proxies it
may be published twice in those 5 seconds. Each generation's shards
have their own session epochs, so the sequence positions workers see
never repeat across a reshard. Proxies and clients running shard ranges
on the same store reshard together. With `--gateway-url` (no
`GET /gateway/bot`) the proxy cannot read the new count, and 4011 stays
fatal there. The broker partitions do not depend on the shard count, so
workers keep their partitions through a reshard.

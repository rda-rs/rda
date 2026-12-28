# Choose a store

The store holds what must outlive a handler call: [jobs](jobs.md), task
leases, [per-guild settings](settings.md), persistent Views and Flows,
and the sessions of zero-downtime deploys. Pick it by how many processes
the bot runs and what you already operate:

| Store | Processes | Survives a restart | Use it when |
|---|---|---|---|
| `Store::in_memory` (`Store::in_memory_with_clock(clock)` in tests) | one | no | tests, and bots whose jobs and settings may be lost |
| `Store::local` (feature `local-store`) | one, on one machine | yes | a single process with a disk; no server to run |
| `Store::redis` (feature `redis`) | several | as durable as the Redis server | you run Redis already |
| `Store::postgres` (feature `postgres`) | several | yes | you run PostgreSQL already, or want jobs added in the same transaction as your own data |

All of them pass the same conformance tests, so a bot can move from one
to another without code changes beyond building the store.

One store can take a part from another one: with
`postgres.with_queues(redis.queues().clone())` the jobs are in Redis and
everything else in Postgres. A backend of your own works too: implement the
traits of `rda::store` for it, check it with `rda::store::conformance`, and
give it to `Store::new`. When several processes share it, add
`with_identify_queue`.

Transcripts, recordings and other files have a place of their own beside the
store: see [Keep transcripts and other files](blobs.md).

## Moving to another store

There is no tool that copies the data. With an empty store the bot starts,
but it has lost:

- the settings of every server, and which plugins are on there,
- waiting reminders and every other saved [job](jobs.md), also dead ones,
- open [flows](flows.md), and persistent Views whose state is in the store,
- when each [cluster task](cluster-tasks.md) last ran: it counts from now,
- saved sessions: the first start identifies again.

Data in your own database is not affected. So choose Redis or PostgreSQL
from the start if the bot may need a second process later. If you do move,
let the waiting jobs run out first (`rda jobs stats`).

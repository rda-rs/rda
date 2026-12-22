# Choose a store

The store holds what must outlive a handler call: [jobs](jobs.md), task
leases, [per-guild settings](settings.md), persistent Views and Flows,
and the sessions of zero-downtime deploys. Pick it by how many processes
the bot runs and what you already operate:

| Store | Processes | Survives a restart | Use it when |
|---|---|---|---|
| `Store::in_memory` (`Store::memory(clock)` in tests) | one | no | tests, and bots whose jobs and settings may be lost |
| `Store::local` (feature `local-store`) | one, on one machine | yes | a single process with a disk; no server to run |
| `Store::redis` (feature `redis`) | several | as durable as the Redis server | you run Redis already |
| `Store::postgres` (feature `postgres`) | several | yes | you run PostgreSQL already, or want jobs added in the same transaction as your own data |

All of them pass the same conformance tests, so a bot can move from one
to another without code changes beyond building the store; the data is
not migrated between them.

# rda-bench

RDA's large-scale simulation and benchmarks. Internal crate, never
published. The instruction-count and allocation benchmarks of the CI gate
are bench targets ([below](#instruction-counts-micro-gateway-micro-cache-micro-http-micro-pipeline-micro-store)); the
simulation and the other benchmarks run from one binary:

```sh
cargo run --release -p rda-bench -- help
cargo run --release -p rda-bench -- shards            # 512 shards
cargo run --release -p rda-bench -- shards --full     # 10,000 shards
cargo run --release -p rda-bench -- timers            # 1,000,000 timers
cargo run --release -p rda-bench -- jobs              # 1,000,000 jobs in memory
cargo run --release -p rda-bench -- jobs --full       # 10,000,000 jobs in memory
cargo run --release -p rda-bench -- jobs --backend local
RDA_BENCH_REDIS_URL=redis://127.0.0.1:6379/15 \
  cargo run --release -p rda-bench -- jobs --backend redis
RDA_BENCH_POSTGRES_URL=postgres://user:password@127.0.0.1:5432/db \
  cargo run --release -p rda-bench -- jobs --backend postgres
```

Every benchmark prints a summary, writes JSON with `--json <PATH>` and
exits with 1 when an invariant or a budget is broken. `--count`,
`--shards`, `--max-concurrency` and `--seed` change the size and the
seed. Build with `--release`: debug builds are 10-50 times slower.

`cargo test -p rda-bench` runs small versions of all three in a few
seconds (part of the "Examples and benchmarks" CI job). The full set runs
nightly and on demand in the **Benchmarks** workflow
(`.github/workflows/bench.yml`, with Redis and Postgres service
containers), which uploads the JSON files as an artifact. Choose `full`
when starting it by hand for the large sizes.

## Instruction counts (`micro-gateway`, `micro-cache`, `micro-http`, `micro-pipeline`, `micro-store`)

Five bench targets count the instructions of the hot paths under
Valgrind's Callgrind with [gungraun](https://crates.io/crates/gungraun)
(formerly iai-callgrind). Every benchmark runs once, in its own process;
setup (building payloads, filling the cache) is not counted. The counts
are exact and repeatable, unlike wall-clock times on shared CI machines,
so CI uses them as a regression gate.

- `micro-gateway` (`micro/gateway.rs`): the peek scanner's fast path
  (`t`, `s` and `op` before `d`) and slow path (`d` first, the payload is
  stepped over) for a 1 KB and a 3 KB `MESSAGE_CREATE` and a 5 MB
  `GUILD_CREATE`; zlib-stream and zstd-stream decompression of a 3 KB
  message and a 140 KB guild by a warm decompressor; parsing
  `MESSAGE_CREATE`, `GUILD_CREATE` (small, medium, large),
  `PRESENCE_UPDATE`, `INTERACTION_CREATE` and a components V2 message;
  the guild of an event that failed to parse (`DispatchParseError::guild_id`,
  which steps over the payload except for its top-level `id` and
  `guild_id`) for a 3 KB message and a 140 KB guild; and the second stage
  of an interaction as the interaction worker reads it (the typed `data`
  of a slash command with a subcommand, four options and a resolved user
  and member, and the other typed top-level fields), from the parsed
  `INTERACTION_CREATE` payload, which stays whole.
- `micro-cache` (`micro/cache.rs`): member insert, update and delete
  (the delete also drops the member's user), adding and removing a member
  whose user is shared with another guild (reference counting only), 100
  messages stored in a channel whose window is full, the copy-on-write
  rebuild of a guild's structure on a role update, the snapshot cut and
  its encoding, a member's permissions in a channel
  (50 roles, 10 of them the member's, 20 overwrites), and the lookups
  handlers make: a member and a channel by ID, a member by name (matched
  by display name, among 100 members), the role
  hierarchy check between two members, and a user's mutual guilds.
- `micro-http` (`micro/http.rs`): building a `create_message` request
  (route, bucket key, path and JSON body of a message with an embed and
  three buttons), parsing the 2.4 KB response to creating a message
  (attachment, embed, reaction, buttons) into a `Message` with
  `FromJson::from_json`, mapping a raw path to its route as the REST proxy
  does, reading the rate limit headers of a response and classifying a
  global 429; interaction responses encoded as the callback body (an ephemeral
  text reply, a reply with an embed and buttons, a deferred response,
  autocomplete with 25 choices); and command set comparison
  (`command_lock::compare`: both sides normalized, matched and every
  difference classified) for 100 and 1,000 commands, unchanged and with
  every tenth command changed. The client of the request benchmark runs
  on a tokio runtime that is never driven, so no request is sent and its
  rate limiter never runs. The rate limiter is measured on its own: one
  request's permit asked of the limiter task and granted over a oneshot
  channel, then the response's bucket headers reported back and applied,
  on a current-thread runtime that runs the task until it is idle; for
  the first request on a route (bucket unknown) and for a later one.
  Group `exchange` is a whole request without a body (the typing
  indicator) through a client that has sent one before: a transport
  answers it at once with the headers Discord sends, so the count is what
  the client and its limiter add to every request.
- `micro-pipeline` (`micro/pipeline.rs`), group `dispatch`: typical
  0.9 KB `MESSAGE_CREATE` frames, queued as the shard hands them on
  (charged to the byte budget, with a sequence token), through the
  processing task (`pipeline::process::run`) on a current-thread runtime:
  parsed, applied to a cache holding the medium guild, wrapped in an
  envelope and handed to a dispatcher whose handler looks at the message
  and drops the envelope. 0, 1 and 100 messages, and 100 without the
  cache stage; the difference between 100 messages and none, divided by
  100, is the cost of one event. The bot client's keyed executor (per-key
  lanes, async handlers, barriers) is in the `rda` crate, which this
  crate does not build; these counts are the layer it sits on.
- `micro-pipeline`, group `startup`: a mid-size bot of 10 guilds the size
  of the medium guild (100 members each, the same 100 users in every
  guild; 50 roles, 50 channels, 30 emojis) coming up. Without a snapshot:
  the `READY` and the 10 `GUILD_CREATE`s (140 KB each) through the
  processing task into an empty cache that keeps every member. With one:
  `Cache::restore` of the snapshot of that cache (LZ4 decompression,
  decoding and rebuilding the guilds, users shared).

- `micro-store` (`micro/store.rs`): the memory store with 1,000 entries
  of 1 KB and 1,000 jobs that run later: reading and writing one entry, a
  worker's look at a queue with nothing due, and 10 jobs enqueued,
  claimed together and completed. The key-value and queue engine behind
  it is shared with `LocalStore`.

## Allocation counts (`micro-alloc`)

`micro/alloc.rs` counts the heap allocations and allocated bytes of the
receive path with the counting global allocator of `rda_bench::measure`:
peek and parse of a typical `MESSAGE_CREATE` (short text, author and
member, nothing else), of a rich one (embed, attachment, reaction,
mention, a row of buttons) and of an `INTERACTION_CREATE` frame, the
second stage of that interaction read from its parsed payload, the REST
response to creating the rich message parsed into a `Message`, the rich
`MESSAGE_CREATE` frame parsed and applied to a cache with the default
policy, a parsed medium `GUILD_CREATE` applied to an empty cache, and a
member insert (new user, and a user already cached through another
guild). Each benchmark runs twice on fresh inputs and only the second run
counts, so lazily initialized statics do not show up. It needs no
Valgrind and builds on every platform (`cargo bench -p rda-bench --bench
micro-alloc` prints one JSON line per benchmark), but it is a separate
target on purpose: the counting allocator would distort the instruction
counts. The `MESSAGE_CREATE` path does not include handing the event to a
handler; the counts start at the frame the shard task hands on.

The allocation target for receiving a message, at most 8 allocations,
applies to the typical message; the rich message is tracked for the cost
of what it adds (each string longer than 24 bytes and each non-empty list
is one allocation).

## Steady-state memory (`micro-mem`)

`micro/mem.rs` measures what a filled cache keeps allocated, with the same
counting allocator: each benchmark builds a cache from gateway events
(parsed, applied and dropped one by one) and counts the allocations and
bytes still live once it is built. Like `micro-alloc` it runs twice and
counts the second run, builds on every platform (`cargo bench -p
rda-bench --bench micro-mem`) and is gated the same way: one more live
allocation fails, and so do more than 3% more live bytes.

- 100 community guilds (20 roles, 30 text channels with two overwrites,
  10 emojis) without members, and the same guilds with 1,000 members each
  from one `GUILD_MEMBERS_CHUNK` per guild (100,000 members of 100,000
  different users, every fifth with a nickname, up to 10 roles each). The
  difference divided by 100,000 is the cost of one member including its
  user.
- the medium guild with the message cache on (`MessagePolicy::lru(100)`)
  and no message yet, then with a full window of 100 typical messages in
  each of 50 channels (5,000 messages from the guild's members), and
  after three windows' worth were sent, so the oldest two thirds were
  evicted. The difference to the empty message cache divided by 5,000 is
  the cost of one cached message.

The JSON lines carry the derived `bytes_per_member` and
`bytes_per_message` next to the gated counts.
The live allocation counts are exact. The bytes after eviction vary by a
few KB between runs, because the message store's hashing is seeded
randomly; the 3% tolerance covers that.

The payloads (`micro/fixtures.rs`) are synthetic, made-up data in
Discord's shapes; `cargo test -p rda-bench` checks on every platform that
each one parses without a single tolerated degradation and applies to the
cache.

### The gate

```sh
# Linux only (WSL works): Valgrind and the runner matching the gungraun crate
sudo apt-get install valgrind
cargo install gungraun-runner --version 0.20.1 --locked

cargo xtask bench-gate            # measure and compare with the baseline
cargo xtask bench-gate --update   # measure and rewrite the baseline
```

The gate compares every count with `micro/baseline.json` and fails when a
benchmark needs more than 3% more instructions, and at least 100 more (the
cache benchmarks vary by up to about 80 instructions between runs because
hash maps are seeded randomly; the gateway and REST benchmarks are exact).
Allocation counts are exact, so a single additional allocation fails, and
so do more than 3% more allocated bytes. It also fails when a benchmark was
added or removed without updating the baseline. Improvements (beyond 3%,
or any allocation fewer) pass with a note: update the baseline then, so the
gate stays tight. Every run writes its counts to
`target/bench-gate/current.json` in the baseline's format. A run takes
about 40 seconds in WSL once the benchmarks are built (the 1,000-command
comparisons and the 5 MB peek take most of it).

Counts include the C library's allocator and depend on the compiler, so a
baseline only fits the environment it was measured in. The baseline
records it (Rust, Valgrind and glibc versions) and the gate warns when the
current one differs. The **Instruction-count benchmarks** CI job runs in an
`ubuntu:26.04` container with Rust 1.95.0, matching the committed baseline,
and uploads `current.json` as the `bench-gate` artifact. To update the
baseline, run `--update` in the same environment (WSL with Ubuntu 26.04
works), or copy the artifact of a CI run over `micro/baseline.json`.
Change the CI job, the Rust version and the baseline together.

Current counts (Ubuntu 26.04, glibc 2.43, Valgrind 3.26.0, Rust 1.95.0):

| Benchmark | Instructions |
|---|---:|
| peek fast path, 1 KB / 3 KB / 5 MB | 1,384 / 1,384 / 1,362 |
| peek slow path, 1 KB / 3 KB / 5 MB | 10,588 / 28,416 / 51,209,869 |
| zlib: 3 KB message / 140 KB guild | 93,324 / 1,148,713 |
| zstd: 3 KB message / 140 KB guild | 54,114 / 634,014 |
| parse `MESSAGE_CREATE` (2.8 KB) | 65,907 |
| parse `GUILD_CREATE` S (15 KB) / M (140 KB) / L (560 KB) | 503,784 / 4,441,977 / 18,539,777 |
| parse `PRESENCE_UPDATE` (0.6 KB) | 17,695 |
| parse `INTERACTION_CREATE` (2.5 KB) | 67,648 |
| read interaction data and details from the payload | 13,064 |
| parse components V2 message (3.6 KB) | 198,520 |
| member insert / update / delete | 3,007 / 1,700 / 14,883 |
| shared user: add / remove | 2,116 / 833 |
| structure rebuild (role update, 51 roles, 51 channels) | 4,914 |
| snapshot cut / encode (2 guilds, 110 members) | 6,743 / 3,202,994 |
| permissions (50 roles, 20 overwrites) | 2,529 |
| guild of an unparsed event, 3 KB message / 140 KB guild | 37,410 / 1,539,804 |
| member by ID / channel by ID | 318 / 2,311 |
| member by display name (100 members) | 15,234 |
| role hierarchy check (two members, 50 roles) | 2,157 |
| mutual guilds (2 guilds) | 873 |
| store 100 messages in a full window | 254,226 |
| `create_message` request (route, path, JSON body) | 16,227 |
| a whole request without a body, up to its answer | 25,084 |
| parse the `create_message` response into a `Message` (2.4 KB) | 52,795 |
| route from a raw path: channel message / interaction edit | 2,841 / 3,434 |
| rate limit headers / global 429 | 3,765 / 9,550 |
| rate limiter, one request: new route / known bucket | 8,834 / 9,960 |
| interaction response: text / embed and buttons | 3,575 / 25,234 |
| interaction response: deferred / autocomplete (25 choices) | 619 / 32,680 |
| command comparison, 100: unchanged / changed | 5,153,342 / 5,855,287 |
| command comparison, 1,000: unchanged / changed | 51,903,174 / 58,916,473 |
| processing task, typical messages: 0 / 1 / 100 | 4,563 / 31,330 / 2,541,471 |
| processing task, 100 typical messages without the cache | 2,477,873 |
| per typical message: with the cache / without | 25,369 / 24,733 |
| startup, 10 guilds: `READY` + `GUILD_CREATE`s / snapshot restore | 48,733,499 / 21,698,175 |
| in-process store, 1 KB entry: read / write | 2,198 / 5,124 |
| in-process queue: claim with nothing due / 10 jobs from enqueue to completion | 6,755 / 186,976 |

Current allocation counts (same environment):

| Benchmark | Allocations | Bytes |
|---|---:|---:|
| parse typical `MESSAGE_CREATE` frame (0.9 KB; target ≤ 8) | 2 | 1,344 |
| parse rich `MESSAGE_CREATE` frame (2.8 KB) | 20 | 5,337 |
| rich `MESSAGE_CREATE` parsed and applied (default policy) | 20 | 5,337 |
| parse `INTERACTION_CREATE` frame (2.5 KB) | 35 | 9,551 |
| read interaction data and details from the payload | 14 | 9,256 |
| parse the `create_message` response into a `Message` (2.4 KB) | 19 | 4,625 |
| apply `GUILD_CREATE` M (100 members, 50 roles, 50 channels) | 856 | 174,835 |
| member insert: new user / shared user | 6 / 2 | 728 / 216 |

Current live memory (same environment):

| Benchmark | Live allocations | Live bytes | Per entry |
|---|---:|---:|---:|
| 100 guilds, no members | 13,534 | 3,599,828 | |
| 100 guilds × 1,000 members | 613,646 | 81,064,020 | 775 B per member |
| message cache on, no messages (medium guild) | 884 | 307,891 | |
| 5,000 messages (50 channels × 100) | 16,068 | 1,649,723 | 268 B per message |
| the same after 15,000 sent (10,000 evicted) | 16,068 | 1,652,283 | 269 B per message |

## Shard simulation (`shards`)

Thousands of shards against a fake Discord on tokio's paused clock: a
simulated hour takes a few seconds and the same seed gives the same run
(up to tokio's millisecond timer granularity; repeated runs are
identical in practice).

**What is real.** Every shard runs RDA's gateway session state machine,
reconnect governor and session start accounting, and waits for one
shared in-memory identify queue with `max_concurrency` buckets, driven
the way the shard IO task drives them. Only the socket is replaced:
frames pass in memory with a 40 ms one-way latency. Discord's side of
each shard (its session, sequence numbers and the events it keeps for a
resume) lives in the shard's task. Events are generated every 20 s per
shard; heartbeats use Discord's usual 41.25 s interval.

**Scenarios**, played one after another once every shard is connected:

| Scenario | What happens |
|---|---|
| cold start | every shard identifies through the identify queue |
| reconnect storm | Discord sends RECONNECT (op 7) to every shard at once |
| zombie connections | 5% of the connections go silent (no frames, no heartbeat ACKs) |
| invalid sessions | 5% of the sessions are invalidated (op 9 `d=false`); 20% of those get their next IDENTIFY refused again |
| Discord outage | every connection drops and connecting fails for 3 minutes; afterwards 30% of the sessions are gone and their RESUME is refused |

**Invariants** checked after the run:

- no identify bucket identifies twice within 5 seconds;
- Discord never counts more session starts than its limit
  (`max(1000, 5 × shards)`), and a mass identify stops at the client's
  reserve (a unit test runs a tight limit);
- every event of a session is processed exactly once and in order,
  including two already delivered events Discord replays on every
  resume; events of a session Discord invalidated are counted as lost,
  never silently dropped;
- every scenario recovers within its bound: identify pacing of its
  busiest bucket plus 10 s; for zombies two heartbeat intervals; for the
  outage its length plus the one-minute backoff cap;
- the events Discord holds per shard and the heap per shard
  (16 KiB) stay bounded;
- no shard stops for good.

## Coarse timers (`timers`)

1,000,000 timers in one `TimerService` shard on a current-thread
runtime, so the numbers are per core:

- **heap per waiting timer**: the service's own share, without the
  caller's 16-byte handle and its callback; budget 100 B (above it, a
  timer structure of RDA's own would be worth writing);
- **insert, reset and cancel cost per timer**, end to end until a
  barrier timer queued behind them has fired; budget 1 µs;
- **lateness** of timers whose deadlines are spread over two seconds:
  the 250 ms resolution plus scheduling; budget p99 ≤ 350 ms, none early.

## Job soak (`jobs`)

Jobs flow through a queue store until every one completed: workers
enqueue while at most a backlog waits (a tenth of the jobs, at most
1,000,000), claim batches of 32 and complete them. Payloads are 64 bytes.
In-process stores run one worker, Redis and Postgres eight. Measured:
jobs per second, enqueue / claim (per batch) / complete latency
percentiles, heap per waiting job and the peak (in-process stores).
Checked: every job completes exactly once, on its first attempt, and a
waiting job costs the memory store at most 400 B.

## Current numbers

Machine: Intel Core i5-12400F (6 cores, 12 threads), 16 GB RAM,
Windows 11, Rust 1.95, release profile. Redis 8 and PostgreSQL 18 run
in WSL 2 on the same machine. Another build was running at the same time,
so timings are approximate; heap numbers are exact (counted by the
allocator).

### Shard simulation

| | 512 shards (default) | 10,000 shards (full) |
|---|---|---|
| real time | 0.1 s | 5 s |
| simulated time | 803 s | 4,933 s |
| heap per shard / peak | 2.9 KiB / 1.7 MiB | 3.0 KiB / 33 MiB |
| cold start (`max_concurrency` 16) | 155 s (bound 170 s) | 3,120 s (bound 3,135 s) |
| reconnect storm | 0.2 s, 0 identifies | 0.3 s, 0 identifies |
| zombie connections | 83 s (30 shards) | 83 s (524 shards) |
| invalid sessions | 23 s (23 shards) | 241 s (507 shards) |
| Discord outage (3 min) | 242 s (bound 315 s) | 1,187 s (bound 1,265 s) |
| session starts used / limit | 695 / 2,560 | 13,621 / 50,000 |
| events processed / lost with their session | 16,870 / 1,568 | 1,584,865 / 30,265 |
| duplicates, gaps, pacing violations | 0, 0, 0 | 0, 0, 0 |

The cold start of 10,000 shards takes 52 minutes of simulated time
because 16 buckets identify once every 5 seconds: it is bound by
Discord's identify pacing, not by RDA. After the outage, 3,000 lost
sessions have to identify again (about 16 minutes at the same pace);
the 7,000 others resume at once.

### Coarse timers

| | 1,000,000 timers | 10,000,000 timers (full) | budget |
|---|---|---|---|
| heap per timer (service) | 37 B | 60 B | ≤ 100 B: pass |
| insert / reset / cancel | 79 / 45 / 21 ns | 84 / 45 / 21 ns | ≤ 1 µs: pass |
| lateness p50 / p99 / max | 141 / 260 / 266 ms | 183 / 268 / 274 ms | p99 ≤ 350 ms: pass |
| heap peak | 65 MiB | 953 MiB | |

At 10,000,000 timers the slot array has grown to 16.7 million entries,
hence 60 B; between powers of two the cost per timer is lower.

### Job soak

| Backend | Jobs | Jobs/s | enqueue p50 / p99 | claim (32) p50 / p99 | complete p50 / p99 | heap per waiting job |
|---|---|---|---|---|---|---|
| memory | 1,000,000 | 228,000 | 1.3 / 1.6 µs | 60 / 79 µs | 1.0 / 1.4 µs | 370 B (budget 400 B: pass) |
| memory (full) | 10,000,000 | 190,000 | 1.4 / 2.7 µs | 70 / 137 µs | 1.2 / 2.4 µs | 370 B, peak 354 MiB |
| LocalStore | 20,000 | 286 | 1.0 / 17 ms | 1.3 / 17 ms | 1.0 / 17 ms | (redb cache) |
| Redis (8 workers) | 20,000 | 8,950 | 0.36 / 0.72 ms | 3.1 / 5.6 ms | 0.23 / 0.51 ms | |
| Postgres (8 workers) | 20,000 | 991 | 5.8 / 9.0 ms | 3.1 / 9.2 ms | 1.6 / 4.7 ms | |

Every job completed exactly once on its first attempt in every run.
`LocalStore` commits every operation durably (one disk sync each), which
bounds it to a few hundred jobs per second on this disk; Redis and
Postgres are bound by round trips into WSL.

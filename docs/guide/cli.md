# The `rda` command-line tool

The `rda-cli` crate builds a binary named `rda` with tools for working on
a bot: creating a project, a fast edit-and-restart loop, syncing and
checking commands, permission values and invite links, linked role
metadata, test entitlements, the SKU lock file, webhook events,
translation checks, managing the bot's background jobs, resharding a
bot that runs in several processes, clearing its crash-loop marker and
inspecting recordings of its traffic.

Install it from crates.io; the command it installs is `rda`:

```sh
cargo install rda-cli
```

That compiles it, which takes a few minutes. Releases after 0.1.1 also have it
ready-made for Linux, Windows and macOS: download the archive for your
system from the [releases page](https://github.com/rda-rs/rda/releases) and
put the program into a folder of your `PATH`. `cargo binstall rda-cli` does
the same.

Every command prints its options with `--help`. Exit codes are the same
everywhere:

| Code | Meaning |
|---|---|
| `0` | success |
| `1` | it failed: a missing setting, an unreadable file, a failed build or request, a refused change, or a check that found errors |
| `2` | the command line is wrong |
| `3` | a comparison ran and found a difference: `rda commands diff`, `rda commands check`, `rda skus pull --check`, and the dry runs of `rda commands sync` and `rda linked-roles sync` |

So a CI job can tell a stale lock file (`3`) from a check that did not run
(`1`).

## Settings

The tool reads the same variables as the bot, from the environment or a
`.env` file in the current folder (a variable set in the environment
wins):

| Variable | Used for |
|---|---|
| `RDA_TOKEN`, `RDA_TOKEN_FILE` or `DISCORD_TOKEN` | the bot token, first one set wins |
| `RDA_DEV_GUILD` | the test server: `rda dev` and `rda commands` target it |
| `RDA_APPLICATION_ID` | optional; otherwise it is asked from Discord with the token |

`.env` holds secrets. Keep it out of git; the projects `rda new` creates
list it in `.gitignore`. For a Cloudflare Worker the tool also reads
`.dev.vars`, the file `wrangler dev` uses.

`RDA_TOKEN` and `DISCORD_TOKEN` mean the same; use the one you like.

## `rda new`: create a project

```sh
rda new my-bot
cd my-bot
cp .env.example .env   # then fill in DISCORD_TOKEN and RDA_DEV_GUILD
rda dev
```

`rda new <NAME>` creates a folder with `Cargo.toml`, sample commands
(`/ping` unless the template says otherwise), `.env.example`, a
`.gitignore`, a GitHub Actions workflow (format, Clippy, tests) and a
README. It only writes into a new or empty folder
and never overwrites a file.

| Option | Meaning |
|---|---|
| `--template standard` | default: commands in their own module with a test, and a store on disk with session persistence, so restarts resume (see below) |
| `--template minimal` | one `main.rs` with one command |
| `--template moderation` | `/ban` (also for someone who has left), `/kick` and `/timeout` in their own module: each asks the moderator to confirm, is shown by default only to members with the matching permission, checks the moderator's and the bot's place in the role hierarchy, and writes the reason into the audit log; with tests |
| `--template community` | a server log, welcome messages with a role, a starboard, giveaways and tickets, one file each to keep, change or delete; servers set them up with commands (the server log: administrators only), and a store on disk keeps the settings |
| `--template music` | `/play` from a folder of files, `/upload` and `/radio` in voice channels, with a queue, crossfade, volume and bass; while somebody listens, only members in the same voice channel change what plays; uses [the voice client](voice.md), so building it takes CMake |
| `--template http-worker` | a Cloudflare Worker that receives interactions over HTTP (see [Serverless and Cloudflare Workers](workers.md)) |
| `--template production` | a bot ready to run sharded on Kubernetes: a Redis store, the pod's shard range from `BOT_POD_ORDINAL`, `BOT_SHARDS_PER_POD` and `BOT_SHARD_TOTAL`, saved sessions for rolling updates, leader-only command sync, logs from `rda::telemetry` (JSON with `RDA_LOG_FORMAT=json`), `/healthz`, `/readyz` and `/metrics`, plus a distroless `Dockerfile` and `k8s/statefulset.yaml` (see [Containers and Kubernetes](containers.md)) |
| `--template plugin` | a [plugin](plugins.md#plugins) as a library crate: `Greetings` registers a `/greet` command and its settings as state, with tests that set it up on a client and answer the command through `rda-test`'s `TestBot` |
| `--path <DIR>` | create the project in `DIR` instead of `./NAME` |
| `--rda-path <DIR>` | depend on a local RDA checkout instead of crates.io |

## `rda dev`: rebuild and restart on every change

Run `rda dev` in the bot's project folder. It builds the bot, starts it,
and whenever you save a Rust file, a manifest, `Cargo.lock`, a Fluent
file, `.env` or `rda.toml`, it builds again and restarts the bot:

- **A failed build keeps the bot running.** Cargo's errors are shown and
  the last good build stays online, so a typo does not take the test bot
  down.
- **Restarts are graceful.** The running bot is stopped as with Ctrl-C:
  it finishes its handlers and closes its gateway sessions in a way that
  keeps them valid. It has `--stop-timeout` seconds (30) before it is
  killed. The next build starts only after the old process has exited.
- **A crash is not restarted in a loop.** If the bot exits on its own,
  `rda dev` waits for the next change.
- The variables of `.env` are passed to the bot. Set `RDA_DEV_GUILD`, so
  the bot syncs its commands to your test server at start-up, where
  changes show at once.

To make restarts take about a second without starting new gateway
sessions, enable session persistence in the bot (features `persist` and
`local-store`). The `standard` template does this:

```rust
use rda::persist::Persistence;

Client::from_env()?
    .store(Store::local("data/bot.redb")?)
    .persist_sessions(Persistence::new())
    // ...
```

The stopped bot then saves its sessions, and the new build resumes them:
Discord replays the events that arrived in between, nothing is lost, and
none of the bot's daily session starts is used. Without persistence
every restart identifies again, which works but is slower and counts
against the daily limit. Details are in
[Zero-downtime deploys](updating.md#zero-downtime-deploys).

How the stop works: `rda dev` starts the bot with `RDA_STOP_ON_STDIN_EOF`
set and stops it by closing its standard input, which `Client::run`
treats like Ctrl-C, and so do `HttpBot::serve` and `WebhookEvents::serve`.
This works the same on Windows, where no `SIGTERM`
can be sent to another process. A bot that stops through its own signal
future (`run_until`) needs to wait for `rda::shutdown_signal()` in it, or
it is killed after the timeout and cannot resume. The bot runs from a copy
of the binary (in `target/debug/rda-dev/`), so the next build can replace
the original while the bot runs.

Options: `--bin` and `--package` pick the binary in a project with
several, `--release` builds with optimizations, `--dry-run` runs the bot
as a [dry run](debugging.md#dry-runs) (it sets `RDA_MODE=dry-run`, and
refuses to start if the environment or `.env` sets another mode), and
arguments after `--` go to the bot.

It watches Rust sources, TOML files, `Cargo.lock`, translations (`.ftl`),
SQL files, `.env` and `.dev.vars`. For other files the bot embeds, such as
one read with `include_str!`, add `--watch <PATH>`, a file or a folder,
as often as needed; a change there always restarts the bot. Do not add a
file the running bot writes: each write would restart it.

## `rda commands`: diff and sync

```sh
rda commands diff                    # compare with the dev guild
rda commands sync --apply            # apply the changes there
rda commands diff --global           # compare with the global commands
rda commands sync --global --apply   # sync globally (clean git tree only)
```

The bot syncs its commands when it starts, so you rarely need this while
developing. It is for previewing a global sync before a release, and for
bots that do not sync at start-up, such as HTTP-only bots.

The command definitions come from the bot itself: `rda commands` builds
the bot and runs it with `RDA_EXPORT_COMMANDS` set, which makes the
client write its commands to a file and exit without connecting (see
`Client::command_manifest`). The code before `run` still runs, so it
must succeed: a store file that a running `rda dev` holds open is a
common reason it does not. `--from <FILE>` reads a saved manifest or a
`commands.lock` file instead, which suits CI jobs.

A deploy that has built the bot already gives that binary with
`--exec <PATH>`: nothing is built, and the commands are those of the very
binary that is deployed. Without it, `--release` builds the bot in release
mode, which reuses a release build that is there. `rda commands check` and
`rda invite` take both options too.

```sh
cargo build --release
rda commands sync --global --apply --exec target/release/my-bot
```

The output lists each command that would change and which fields:

```text
Commands in guild 81384788765712384:
  - /old  (removed)
  ~ /ping  (description)
  + /roll  (new)
3 changes to sync.
Dry run: nothing was changed. Run the same command with `--apply` to apply.
```

- The target is `RDA_DEV_GUILD` unless `--guild <ID>` or `--global` is
  given. A global sync is never the default.
- A server that has [commands of its own](server-commands.md) is compared with
  these. `RDA_DEV_GUILD` gets all of them, as from a debug build.
- `sync` is a dry run unless `--apply` is given. Both run the same sync
  engine as the bot, so the preview and the real sync agree: one bulk
  overwrite, and only when something changed.
- Removing more than 20% of the registered commands (and more than
  three) is refused unless `--allow-delete` is given; an empty command
  list never removes the registered ones.
- A global `--apply` is refused while the git tree has uncommitted
  changes, so the commands users see always match a commit.
  `--allow-dirty` overrides this.
- An Activity's entry point command is kept: guilds cannot have one, and
  a global sync carries it over if the bot does not define it.

## `rda commands check`: the lock file in CI

```sh
rda commands check            # fails while commands.lock is out of date
rda commands check --update   # write the current commands to it
```

`commands.lock` holds the bot's normalized command definitions and is
committed with the code, so a change to the commands users see shows up
in review. `rda commands check` (or `rda lock check`) reads the bot's
commands like `rda commands diff` does (or from `--from <FILE>`),
compares them with the lock and exits with `3` while they differ,
listing the changes in four groups: breaking for users (a removed or
renamed command or option, a changed option type, a new required
option, ...), additions, settings and cosmetic. It needs no token and
sends nothing to Discord, so it suits a CI job: while the commands are
read, a bot without a token (or, for HTTP bots, without
`DISCORD_PUBLIC_KEY`) gets a placeholder. Everything else `main` needs
before `run`, such as a Redis server, must be there. `--lock <FILE>` checks
another file. The same comparison is available as a test with
`rda_test::commands::assert_commands_lock`.

## `rda linked-roles sync`: role connection metadata

```sh
rda linked-roles sync                 # dry run: show what would change
rda linked-roles sync --apply         # register the records
```

Registers the records a bot with [linked roles](linked-roles.md) provides,
from `linked-roles.json` (or `--file <FILE>`): a JSON array in the form
Discord takes, at most five records.

```json
[
  {"type": 7, "key": "verified", "name": "Verified",
   "description": "Has a verified account"},
  {"type": 2, "key": "level", "name": "Level",
   "description": "Reached at least this level",
   "name_localizations": {"de": "Stufe"}}
]
```

The records are checked against Discord's limits first. They replace the
registered ones, so a record missing from the file is removed; the dry
run lists records to add (`+`), change (`~`) and remove (`-`) and exits
with `3` when anything would change.

## `rda entitlements test`: test entitlements

```sh
rda entitlements test --sku 1088510058284990888 --user @me
rda entitlements test --sku 1088510058284990888 --guild 81384788765712384
rda entitlements test --delete 1019653849998299136
```

Creates a test entitlement, which makes Discord act as though the user
(`@me` is the application's owner, or the team's owner) or the server
owns the SKU, without an end date; reload the Discord client to see it.
It prints the entitlement's ID, which `--delete` takes to remove it
again. See [monetization](monetization.md) for how the bot sees
entitlements.

## `rda skus pull`: the SKU lock file

```sh
rda skus pull            # write skus.lock from Discord's SKU list
rda skus pull --check    # in CI: fail while skus.lock is stale
```

Writes the application's SKUs into `skus.lock` (or `--file <FILE>`), one
`NAME = ID KIND` line each, which `rda::include_skus!` turns into
constants such as `skus::PRO` (see [monetization](monetization.md)).
Subscription groups are left out; use the subscription SKU itself.

Pulling again keeps the names already in the file, so rename a SKU's
constant by editing its line. New SKUs get a name made from their
Discord name (`"100 Coins"` becomes `SKU_100_COINS`), SKUs Discord no
longer lists are removed, and the command prints what it added (`+`),
removed (`-`) and what changed its kind (`~`). A malformed file is never
overwritten: fix or delete it first.

`--check` writes nothing. It exits with `3` when the file names a SKU
that no longer exists or changed its kind, and with `1` when the file is
missing. It lists SKUs the file does not name as notes, which do not fail
the check.

## `rda webhooks`: webhook events

```sh
rda webhooks enable --url https://bot.example.com/events \
    --events ENTITLEMENT_CREATE,ENTITLEMENT_UPDATE,APPLICATION_DEAUTHORIZED
rda webhooks status
rda webhooks disable
```

Sets up the application's [webhook events](webhook-events.md),
which Discord otherwise configures on the app's **Webhooks** page.
`enable` saves the endpoint URL, the event types and turns the events on
in one request. The URL must be an `https://` URL with a host (no user
name, spaces or `#` fragment); `--events` is a comma-separated list of
Discord's webhook event types, in any case (`entitlement-create` works
too), and without it the types already subscribed are kept. Discord
checks the URL before saving it by sending a signed `PING`, so start the
endpoint first; when Discord refuses, the command exits with `1`.

`disable` turns the events off and keeps the URL and the types. `status`
prints the URL, the types and whether events are enabled, disabled, or
disabled by Discord (which happens when the endpoint keeps failing); in
the last case it exits with `1`, and `enable` turns them on again.

## `rda perms`: permission values

```sh
rda perms calc BAN_MEMBERS "Manage Roles" kick-members
rda perms explain 268435462
```

`calc` adds up permissions given by flag name, in any case with spaces
or dashes, or by the name Discord's client shows ("Timeout Members" is
`MODERATE_MEMBERS`). `explain` lists the permissions in a value (decimal
or `0x` hex), as found in invite links, roles and channel overwrites.

## `rda invite`: the invite link

```sh
rda invite --from-commands
rda invite --permissions "Send Messages, Embed Links" --guild 81384788765712384
```

Prints the link that adds the bot to a server. With `--from-commands`
it asks for exactly the permissions the bot's commands declare with
`bot_permissions` (the same as `Permissions::from_commands`), read from
the bot like `rda commands` does. A command's `default_permissions` is
not added: it says which members can see the command, not what the bot
needs. Work outside of commands declares nothing: add what your event
handlers, tasks and jobs need, such as Manage Roles for a role that new
members get, with `--permissions`. `--guild` preselects a server.

## `rda jobs`: background jobs

```sh
rda jobs stats
rda jobs ls --name remind --state due
rda jobs dead
rda jobs inspect 1042
rda jobs retry 1042
rda jobs retry --all --name remind --newer-than 2h
rda jobs cancel 1043
rda jobs delete 1044
rda jobs purge --older-than 7d
rda jobs progress
```

Manages the bot's [background jobs](jobs.md) in the store they live in:
`stats` counts the scheduled, due, running and dead jobs of each queue
and shows how long the oldest due job has waited; `ls` and `dead` list
jobs (filter with `--queue`, `--name` and, for `ls`, `--state`; page with
`--limit` and `--after`); `progress` shows how far bulk jobs have got;
`inspect` shows one job with its payload, checkpoint and errors. `retry`
puts a dead job back on its queue (`--all` every dead job, of `--name`
if given, and with `--newer-than` only those that died within that
age; `--from-start` drops the job's checkpoint first), `cancel` removes a
waiting job or stops a running one within seconds, `delete` removes a dead job
and `purge` deletes the dead jobs older than an age (`90s`, `30m`, `12h`,
`7d`). `--json` prints the answer as JSON for scripts.

The store's address, its key prefix or schema, the bot's queues and the
saved job format are all defined in the bot's code, so the tool does not
open the store itself. Like `rda commands`, it builds the bot and runs it
with `RDA_JOBS_REQUEST` set: the bot's client answers through its own
`Jobs` and exits without connecting to Discord. The bot's code before
`run` must therefore work from where you run the tool: the store must be
reachable, and a local store file must not be held by a running bot
(stop it first; Redis and Postgres stores can be managed while the bot
runs). `--exec <PATH>` runs an already built binary instead, for example
the deployed one on a machine that can reach the production store:

```sh
rda jobs dead --exec ./target/release/my-bot
```

When jobs are [shard-affine](bulk-jobs.md#running-a-job-where-its-shard-runs),
pass the bot's shard count with `--shards <N>` so the shard queues are
included; the tool cannot ask a bot that does not connect.

Exit codes: `0` on success, `1` when it failed, the job was not found (or
not changed) or the bot reported an error, `2` for a wrong command line.

## `rda reshard`: shard generations

```sh
rda reshard status
rda reshard request --shards 32
rda reshard request --shards 32 --force
```

For a bot whose shard ranges run in several processes on a shared store
(Redis or Postgres), processes that
[reshard together](resharding.md#resharding-across-processes) (gateway
proxies included). `status` shows the shard generation they run and the
one being prepared, with how many of its shards are ready; `request`
asks them to move to a new shard count. They also ask by themselves when
Discord closes a shard with 4011; a request by hand is for growing ahead
of that. A request is refused while another generation is being
prepared. Every shard of the new generation identifies, so a request is
also refused when the bot's shared session start count (which the
running processes keep in its store from `GET /gateway/bot`) does not
leave the new shard count plus the reserve for single shards (the
client's `session_start_reserve`, else `max(5, 2% of the new count)`),
or when no count is known because no process has read Discord's limit
since it reset; the error says how many are left and when they reset.
`--force` (or a client with `allow_mass_identify`) requests anyway.
`--json` prints the answer as JSON.

Like `rda jobs`, the tool builds the bot and runs it, here with
`RDA_RESHARD_REQUEST` set: the client answers through its own store and
exits without connecting. The bot must run a shard range (`shards(..)`
on its client builder) on a shared store; `--exec <PATH>` runs an
already built binary, such as the deployed one.

Exit codes: `0` on success, `1` when it failed, the bot reported an error
or the request was not written (the record changed meanwhile), `2` for a
wrong command line.

## `rda fatal`: the crash-loop marker

```sh
rda fatal status
rda fatal clear
```

When a run stops with an error only its owner can fix (a rejected token,
privileged intents that are not enabled, a wrong shard setting), a bot
with a store records it, and the next start with the same token, intents
and shards waits before it connects to Discord: 1 minute, doubling up to
30 minutes (see [Restart loops](startup-problems.md#restart-loops)). `status`
shows the record: what went wrong, how many times in a row, and how long
a start with the bot's current settings still waits. Once the cause is
fixed, `clear` deletes it so the next start connects at once. `--json`
prints the answer as JSON.

Like `rda jobs`, the tool builds the bot and runs it, here with
`RDA_FATAL_REQUEST` set: the client answers through its own store and
exits without connecting. The store must be reachable from here;
`--exec <PATH>` runs an already built binary, such as the deployed one.
A gateway proxy keeps the same record in its Redis: clients with the
same token and key prefix see it, and `rda-proxy fatal clear` (with the
proxy's options or `RDA_PROXY_*` variables) deletes it from the proxy's
side.

Exit codes: `0` on success, `1` when it failed or the bot reported an error
(for example it has no store), `2` for a wrong command line.

## `rda replay`: inspect a recording

Reads a recording written by `rda::record::Recorder` (see
[Recording, replay and dry runs](debugging.md)) without the bot:

```sh
rda replay summary rda-recording-1767225600000-4242.jsonl
rda replay dump rda-recording-1767225600000-4242.jsonl --kind signal
rda replay dump rda-recording-1767225600000-4242.jsonl --event MESSAGE_CREATE --from 90s --to 2m
```

`summary` prints the format version, the start time, the duration, the
shards, how the file was redacted (whether message content was kept),
the dispatches by event name, the reconnects and invalid sessions
(telling how many sessions could not be resumed, so events were lost in
between), and the REST calls by route with their outcomes (statuses and
transport failures such as `timeout`).

`dump` prints one line per entry, in order, with its time since the
start:

```text
      1.500s  shard 1  MESSAGE_CREATE s=2
      1.600s  REST  POST /channels/{channel_id}/messages -> 200
      2.100s  shard 0  INVALID SESSION (op 9) resumable=false
```

| Option | Meaning |
|---|---|
| `--kind gateway\|signal\|rest` | only dispatches, only reconnects and invalid sessions, or only REST calls |
| `--event <NAME>` | only dispatches named `NAME`, such as `MESSAGE_CREATE` |
| `--route <TEXT>` | only REST calls whose `METHOD /route` contains `TEXT` |
| `--shard <N>` | only gateway entries of shard `N` |
| `--from <TIME>`, `--to <TIME>` | only entries in that window since the start (`1500`, `1500ms`, `90s`, `2m`, `1h`; `--to` is exclusive) |
| `--json` | print the matching lines exactly as in the file, for `jq` |

To run a recording against the bot's code, write a test with
`rda_test::replay::Replay`; the command line only inspects files.

Exit codes: `0` on success, `1` for a file that cannot be read (not a
recording, or a newer format version than the tool knows), `2` for a wrong
command line.

## `rda i18n check`: translation files

Checks the Fluent files of a bot that uses `i18n`; see
[Translations](translations.md#checking-translations-in-ci).

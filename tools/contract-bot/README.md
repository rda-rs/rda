# contract-bot

An internal tool (never published) that checks RDA against the live Discord
API from a test guild. It uses RDA's public API the way a bot does and
reports what fails, how long each call took, and **drift**: anything Discord
sent that this version of RDA does not know. Run as a **canary** it stays
connected and repeats the checks, which is what gates a release ("the canary
ran for at least 24 hours without issues").

## What it checks

Each walk runs these checks in order; a check that needs an earlier one's
result is skipped when that one failed.

| Check | What it does |
|---|---|
| `gateway.ready` | the client connects and receives `READY` |
| `gateway.guild_create` | `GUILD_CREATE` arrives for the test guild |
| `rest.user.get`, `rest.application.get` | current user and application |
| `rest.guild.get`, `rest.guild.channels` | the test guild (with counts) and its channels; the test channel must be listed |
| `rest.message.create` | a message with content and an embed |
| `gateway.message_create` | the `MESSAGE_CREATE` of that message arrives |
| `rest.message.edit` | edits it; the content and `edited_timestamp` must change |
| `rest.reaction.add`, `rest.reaction.remove` | adds and removes a reaction |
| `rest.pin.add`, `rest.pin.list`, `rest.pin.remove` | pins it, finds it in the pin list, unpins it |
| `rest.thread.create`, `rest.thread.delete` | starts a thread from it and deletes the thread |
| `rest.message.delete` | deletes the message |
| `rest.message.file` | a message with a file; one attachment must come back; then deletes it |
| `rest.message.components_v2` | a Components V2 message; the flag and the component must come back; then deletes it |
| `rest.message.menus` | a message with a collapsible and an overflow menu; both must come back with their contents; then deletes it |
| `rest.message.search` | searches the test channel, waiting for the index if Discord has to build it |
| `rest.sticker` | uploads a guild sticker, edits it, finds it in the guild's list and deletes it (needs Create Expressions and a free place) |
| `rest.commands.list`, `rest.commands.overwrite`, `rest.commands.read_back` | bulk overwrite of the guild command `/contract-check` (its description alternates, so every walk sends the overwrite) and reading it back |
| `gateway.events` | whatever else arrived, such as dispatches RDA does not know |
| `gateway.resume` | once per run (the first walk): a client with session persistence and a store file handles a message and stops gracefully; while it is down another message is sent; a second client with the same store file must resume (`RESUMED`, no `READY`), get the missed message exactly once and not the one handled before the restart. Both messages and the store file are removed afterwards |

A check that fails deletes the message, thread or sticker it had created, and
the report keeps the drift it had found.

Every value Discord returns is scanned for drift:

- **unknown values**: enum values RDA keeps as `Unknown(..)`;
- **unknown variants**: union shapes RDA keeps as `Unknown { .. }`;
- **unknown events**: gateway dispatches RDA does not know;
- **parse failures**: gateway dispatches RDA knows but could not parse (a
  changed type or a missing required field), with the parser's error;
- **unknown fields** with the `retain-unknown` feature (the workflow turns
  it on): object keys RDA has no field for, which the model then keeps.

Without `retain-unknown`, unknown fields in REST responses are **listed**
instead: each response body is parsed a second time, into the same model
type, through `serde_ignored`, which reports every key the model skipped.
The report's `unknown_fields` list (and the "Unknown fields" section of
`report.md`) gives each one as a type and a path, such as `Message` and
`embeds[].future_field`, with how many responses had it and the route of
the first. Array indices are written as `[]` and the keys of ID-keyed maps
as `{}`, so a path holds no values or IDs. These are **warnings**: they
never fail a run. The listing has two blind spots: gateway dispatches (the
client hands out typed events, not raw frames), and keys inside union
types such as `Channel` and `MessageComponent`, whose parsers keep or
buffer unknown keys instead of skipping them. With `retain-unknown` the
list stays empty, because the model keeps the keys and they are reported
as drift.

### Known fields

Discord sends keys its published API description does not document, so
with `retain-unknown` a run would never pass. `known-fields.txt` lists the
keys already seen, one `Type.field` per line (the model type that received
the key, and the key). A listed key is reported under "Known fields" as
information and does not fail the run; a key that is not listed is drift
and fails it, and `report.md` prints the lines that would accept it. Before
adding a line, check the Discord documentation: a documented field belongs
in the model, not in the list; when the API description lacks it, add it
with an `[[extra_field]]` entry in `codegen/overrides.toml`. Only unknown
fields are matched: unknown enum values, union shapes and
events, and parse failures always fail.

Missing optional fields cannot be seen (they parse as absent). A missing
required field shows up as a failed check on REST, and as a parse failure on
the gateway. The report's `limits` section lists
what a run could not see.

The report also records the `X-RateLimit-Bucket` header per route template,
and lists buckets that changed between walks.

To add a check, add a step to `Walker::walk` in `src/checks.rs` with
`Walk::check`, and a mock response for it in `tests/mock_walk.rs`.

## Set up a test guild and token

Use a separate application, never a production bot's token, and never a user
token.

1. Create an application in the Discord developer portal and add a bot to it.
   No privileged intents are needed. Keep the token secret.
2. Create a guild used only for these checks, with one text channel.
3. Invite the bot with the `bot` scope (which includes
   `applications.commands`) and these permissions in the test channel:
   View Channel, Send Messages, Embed Links, Attach Files, Add Reactions, Read
   Message History, Pin Messages, Create Public Threads and Manage Threads
   (permission integer `2251851353410624`).
4. Do not register global commands for this application: the client refuses
   to start when a bot with no local commands has global ones. The tool
   manages the guild command `/contract-check` itself.

The tool reads its configuration from the environment and refuses to run
without it:

| Variable | Value |
|---|---|
| `RDA_CONTRACT_TOKEN` | the test application's bot token |
| `RDA_CONTRACT_GUILD` | the test guild's ID |
| `RDA_CONTRACT_CHANNEL` | the test channel's ID |

The token is never printed or written. Reports keep only the IDs of the test
guild, the test channel, the bot user and the application; every other ID is
replaced with `<id>`.

## Run it

Once, writing `report.json` and `report.md` into a directory:

```sh
cargo run -p rda-contract-bot --features retain-unknown -- run-once --out contract-report
```

As a canary, walking every 15 minutes (change it with `--interval <minutes>`)
until Ctrl-C, or for a fixed time with `--duration <minutes>`:

```sh
cargo run --release -p rda-contract-bot --features retain-unknown -- \
    canary --out contract-report --duration 1500
```

The canary rewrites the report after every walk, so it can be read while it
runs. The process exits with `0` when every walk passed and nothing drifted,
`1` on a failure or drift, and `2` on a usage or configuration error.
Listed unknown fields do not change the exit code.

## In CI

`.github/workflows/contract.yml` runs `run-once` nightly and on demand and
uploads the report as the `contract-report` artifact. It does nothing until
the repository variable `RDA_CONTRACT_ENABLED` is `true`; then it also needs
the three variables above as secrets of the repository's `contract`
environment. Limit that environment's deployment branches to `main`, so
only workflows from `main` can read the bot token.

`tests/mock_walk.rs` runs a whole walk against `rda-test`'s mock Discord and
fake gateway, so the regular test suite covers the tool without a token.

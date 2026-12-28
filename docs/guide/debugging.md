# Recording, replay and dry runs

Some bugs only happen in production: a particular order of events, a
member with an unusual profile, a burst of commands at the wrong moment.
RDA has three tools for them:

- a **recorder** that writes what a running bot receives and sends to a
  file, with secrets and personal data removed,
- a **replay** harness that feeds such a file to the bot in a test, with a
  fake clock, and shows how its REST calls differ from the recorded ones,
- a **dry run**, in which a bot runs against the real gateway but sends no
  change to Discord.

## Start with the log

Before recording anything, make sure the log reaches you. Enable the
`telemetry` feature and call `rda::telemetry::init()` as the first line
of `main`:

```rust
#[rda::main]
async fn main() -> Result {
    rda::telemetry::init()?;
    // ...
#     Ok(())
}
```

It writes to standard error, filtered by `RUST_LOG`
(`RUST_LOG=rda=debug` shows what the client does step by step);
`Telemetry::json()` writes JSON lines for a log collector instead.

Every internal error a handler returns is logged with the reference the
user was shown ("Something went wrong (ref `1a2b3c`)."), so search the
log for the reference from a report. A bot that installs no `tracing`
subscriber at all still gets these errors on standard error, one block
per error with its causes; installing a subscriber replaces that
fallback.

## Recording a bot

Enable the `record` feature of `rda` and give the client a `Recorder`:

```rust
use rda::prelude::*;
use rda::record::{RecordOptions, Recorder};

let recorder = Recorder::start(RecordOptions::new("/var/lib/my-bot/recordings"))?;
Client::from_env()?
    .record(recorder)
    // ...
    .build()?
    .run()
    .await
```

The recorder writes one file per start, named
`rda-recording-<start time>-<process id>.jsonl`, with every gateway
dispatch the shards receive, every Reconnect (opcode 7) and Invalid
Session (opcode 9) frame with which Discord ended a connection or a
session, and every REST exchange the client makes, each with the time
since the start. If you build the REST client yourself
and run with `run_with_http`, wrap its transport with
`recorder.transport(..)` so REST is recorded as well.

Writing happens on a thread of its own behind a queue of 4096 entries, so
neither the shards nor the REST calls wait for the disk. If the writer
falls behind, entries are dropped and counted
(`rda_recording_dropped_total`). `rda_recording_active` is `1` while a
recording is being written.

### What is removed

A recording is personal data: it describes what people did on a server.
Recording is never on by default, and everything goes through a redactor
before it is written:

| What | Becomes |
|---|---|
| The bot token, `Authorization` headers | never seen: request headers are not recorded |
| Interaction and webhook tokens in paths | only the route template is recorded (`/webhooks/{webhook_id}/{webhook_token}`) |
| `token`, `*_token`, `*secret*` fields with all they hold, token-shaped words | `redacted` |
| IDs (snowflakes) | remapped with a random key that is never stored; the same ID maps to the same new ID throughout the file; the creation timestamp is kept |
| `username`, `global_name`, `nick` | `user_1`, `user_2`, … |
| Message content, what a search asks for, embed texts, attachment names, texts typed into a modal, polls, reasons, what a member's activity says | a placeholder of the same length: letters become `x`, digits `0`, Markdown and punctuation stay |
| `email`, `phone`, email addresses, IPv4 addresses, phone numbers in any text | `redacted` |
| Signed CDN links | the `ex`, `is` and `hm` parameters are stripped |
| Response headers | only the rate limit headers and the content type are kept |

`RecordOptions::keep_content()` keeps these texts, for
incidents that depend on the text (prefix commands, for example). Custom
IDs, option values and guild, channel and role names are kept in any case,
because the replay needs them.

The file is created new, readable only by its owner (mode `0600` on Unix;
on Windows it inherits the directory's permissions, so choose a private
directory). It stops growing at `max_bytes` (256 MiB by default), and
recordings in the same directory older than `retention` (7 days by
default) are deleted when the next recorder starts.

### The file format

Recordings are [JSON Lines](https://jsonlines.org). The first line is a
header with the format version; the reader reads every version up to its
own and refuses newer ones. Version 2 added the Reconnect and Invalid
Session frames; version 1 files still load.

```json
{"format":"rda-recording","version":2,"started_at":1767225600000,"keep_content":false}
{"at":12,"kind":"gateway","shard":0,"frame":{"op":0,"t":"MESSAGE_CREATE","s":5,"d":{...}}}
{"at":14,"kind":"gateway","shard":0,"frame":{"op":9,"d":false}}
{"at":15,"kind":"rest","method":"POST","route":"/channels/{channel_id}/messages","request":{"json":{...}},"status":200,"headers":{"x-ratelimit-remaining":"4"},"response":{"json":{...}}}
```

`rda::record::Recording::read(path)` reads a file back. `rda replay
summary <FILE>` prints an overview (duration, shards, events, reconnects
and lost sessions, REST calls, redaction) and `rda replay dump <FILE>`
lists the entries, filtered by kind, event, route, shard or time (see
[the CLI guide](cli.md#rda-replay-inspect-a-recording)). Since each line
is a JSON object, tools such as `jq` work on it too:

```sh
jq -c 'select(.kind == "gateway") | .frame.t' rda-recording-*.jsonl | sort | uniq -c
```

## Replaying an incident

Copy the recording into your tests and replay it with `rda-test` (feature
`replay`) and tokio (`cargo add --dev tokio --features full,test-util`) against the same bot setup:

```rust
# mod my_bot { pub fn client_builder(token: rda::prelude::Token) -> rda::prelude::ClientBuilder { unimplemented!() } }
# fn token() -> Token { unimplemented!() }
use rda::record::Recording;
use rda_test::replay::Replay;

#[tokio::test(start_paused = true)]
async fn the_double_post_of_monday_is_fixed() {
    let recording = Recording::read("tests/recordings/double-post.jsonl").unwrap();
    let report = Replay::new(recording).run(my_bot::client_builder(token())).await;
    report.assert_same_rest();
}
```

How a replay runs:

- The client runs as a worker fed by the recording, so nothing connects
  anywhere. Each dispatch is delivered at its recorded time on a
  `TestClock` that starts at the recording's wall time, so cooldowns,
  timers and timestamps behave as they did in production. Use
  `replay.clock()` where the test needs the same time.
- After each dispatch the replay lets the bot run until the event is done
  and the REST traffic has gone quiet, without moving time. Two replays of
  the same file make the same calls.
- REST calls are answered with the recorded responses (per method and
  route, in order). Calls the recording has no answer for get a `404`.
- Reconnects and lost sessions replay as they happened: each `READY`
  after the first on a shard starts a new session, so the events after an
  Invalid Session that could not be resumed are handled even though their
  sequence numbers start over. Reconnect and Invalid Session frames are
  not delivered to the bot; `report.signals()` lists them and
  `report.sessions(shard)` counts the sessions a shard went through.
- `report.differences()` lists recorded calls the bot did not make, calls
  it made that are not recorded, and calls whose body changed.
  `assert_same_rest()` panics with that list:

  ```text
  ~ POST /channels/{channel_id}/messages
      recorded: {"content":"xxxx: xxxxx xxxxx"}
      replayed: {"content":"xxxxxx: xxxxx xxxxx"}
  ```

Bodies are compared after the same redaction the recording went through.
Without `keep_content`, texts are placeholders on both sides, so a change
of wording with the same length and punctuation does not show; record
with `keep_content()` when the exact text matters. The replay assumes the
bot is set up like the recorded one (the same commands, so the startup
command sync matches).

What a replay does not reproduce: the order in which several shards'
events interleaved beyond the recorded order, rate limit waits (rate
limit headers are not replayed; `retry-after` of 429 responses is), and
work that does not go through REST (a database, for example).

## Dry runs

A dry run runs the bot against the real gateway, with real events and real
reads, but sends nothing that changes Discord: every `POST`, `PUT`,
`PATCH` and `DELETE` is logged and fails with `HttpError::DryRun`.
Interaction responses (the reply to a command) are still sent, so commands
do not show "The application did not respond";
`DryRun::new().block_interaction_responses()` refuses them too, for
example when a live process answers the same interactions.

Choose it in code:

```rust
use rda::http::dry_run::DryRun;

Client::from_env()?.dry_run(DryRun::new())
```

or without code changes: `mode = "dry-run"` in `rda.toml`,
`RDA_MODE=dry-run`, `--mode dry-run`, or `rda dev --dry-run`. The mode
must be unambiguous: code asking for a dry run while the configuration
says `mode = "live"` is refused at `build()`, and so is an unknown value.

A bot that receives its interactions over HTTP follows `RDA_MODE` and
`rda dev --dry-run` too; see
[HTTP interactions](http-interactions.md#dry-runs).

A dry run is hard to forget:

- the client logs a warning at start-up (`DRY RUN: REST calls that change
  anything on Discord are logged and not sent`),
- health stays `degraded (read_only)` for the whole run (`/readyz` is
  still ready),
- `rda_dry_run` is `1`, `rda_degraded_mode{mode="read_only"}` is `1`, and
  `rda_rest_dry_run_blocked_total{method}` counts the refused calls,
- the command sync only compares and reports.

Handlers see the refusal as an error, not as a fake success: a dry run
never pretends that a message was sent.

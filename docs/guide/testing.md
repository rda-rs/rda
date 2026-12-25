# Test your commands

`rda-test` (run `cargo add --dev rda-test`) runs commands without Discord: `TestBot`
sends a fake interaction through the same router and records what the
bot answered. `#[rda::test]` runs an async test on a paused clock, so
cooldowns and timeouts finish at once:

```rust
# /// Replies with Pong!
# #[command]
# async fn ping(ctx: Ctx) -> Result { Ok(()) }
use rda_test::bot::TestBot;

#[rda::test]
async fn ping_answers() -> rda::Result {
    let bot = TestBot::new(|router| router.register(ping));
    let out = bot.slash("ping").locale("de").send().await;
    out.assert_replied_with("Pong!");
    Ok(())
}
```

`#[rda::test]` needs the `test-util` feature of `rda`, which `rda-test`
turns on; do not enable it in the bot itself.

What the bot sent reads as typed values, so a test does not dig through
JSON:

| Call | What it gives |
|---|---|
| `out.assert_replied_with(text)` | Panics with everything that was sent unless a reply has exactly this text (user errors read `"❌ ..."`); returns that reply |
| `out.reply()`, `out.last_reply()` | The first and the last response that carries a message (after a defer, the last is the real answer) |
| `response.sent()` | That message as a `SentMessage`: `content`, `embeds` (Discord's embed model), `components`, `files`, `ephemeral()`, `button("Yes")`, `button_labels()`, `custom_ids()`, `texts()` |
| `out.deferred()`, `out.edits()`, `out.suggestions()`, `out.modal()` | Defers, edits, autocomplete suggestions and modals |
| `bot.discord().sent_messages()` | The messages sent to channels (`POST /channels/{channel_id}/messages`), each a `SentMessage` with its `channel_id` |
| `bot.discord().routes()` | Every request as `"METHOD /template"` lines, in order |
| `.message_fields(json!({..}))` on a click or message menu | What the clicked message holds, for handlers that read `ctx.message()` |
| `bot.discord().calls()` | Every request with its path, headers and body; `call.json()` and `call.message()` read the body |

`TestBot` runs commands, components and forms. For events, plugins and tasks,
[test the whole bot](test-whole-bot.md); that page also shows how to click
"Yes" when a command asks.

```rust
# use rda_test::bot::TestBot;
# /// Starts a poll
# #[command]
# async fn poll(ctx: Ctx) -> Result { Ok(()) }
#[rda::test]
async fn the_poll_offers_two_buttons() -> rda::Result {
    let bot = TestBot::new(|router| router.register(poll));
    let out = bot.slash("poll").send().await;
    let message = out.last_reply().unwrap().sent().unwrap();
    assert_eq!(message.embeds[0].title.as_deref(), Some("Lunch?"));
    assert_eq!(message.button_labels(), ["Yes", "No"]);
    assert_eq!(
        bot.discord().routes(),
        ["POST /interactions/{interaction_id}/{interaction_token}/callback"]
    );
    Ok(())
}
```

## Where a command is used

An interaction comes from the user 7 in a direct message with the bot, or in a
server after `guild(5)`. Set the rest as the command needs it:

| Call | What it says |
|---|---|
| `.user(8)`, `.member_roles(&[201])`, `.member_permissions(..)` | Who uses it, and what they may do |
| `.app_permissions(..)` | What the bot may do in the channel |
| `.context(InteractionContextType::PrivateChannel)` | In a direct message between other people, with an app the user installed |
| `.user_installed()` | In a server that has not added the bot |
| `.message_fields(json!({"content": "Hi"}))` | What the clicked message looks like |
| `.select_kind(MessageComponentType::UserSelect)` | A menu of users, roles or channels instead of texts |
| `.edit(\|interaction\| ..)` | Anything else, in Discord's JSON |

A click on a message that the bot sent in the same test brings that message.
All answers have the ID 900 in a `TestBot`; `TestBot::own_message_ids` gives
every followup its own, for a test with two questions at once.

## Websites

A [`Fetcher`](web-requests.md) opens no servers on your computer. `MockWeb`
gives you one that the test answers:

```rust
use rda::http::fetch::{FetchPolicy, WebResponse};
use rda_test::web::MockWeb;

let web = MockWeb::new();
web.respond_always("https://facts.example.com/random.json", WebResponse::new(200, "{}"));
let fetcher = web.fetcher(FetchPolicy::hosts(["facts.example.com"]));
// Give `fetcher` to the bot: `TestBot::new(|router| router.state(fetcher)..)`.
# let _ = fetcher;
```

`web.requests()` lists what the bot asked for. `WebResponse::failed` stands
for a server that is down or does not answer.

## Voice channels

A test has no voice server. With the feature `voice` of `rda-test`,
`FakeVoice` takes its place. The queue and the events work as in a real call,
but a song plays until the test says that it has ended:

```rust,ignore
let fake = rda_test::voice::FakeVoice::new();
let bot = TestBot::new(|router| router.register(play).state(fake.voice()));
bot.slash("play").send().await;

assert_eq!(fake.next_song(100).await.title(), "Ode to Joy"); // in the server 100
fake.finish(100).await; // the song ends, and the next one starts
fake.kick(100); // a moderator disconnects the bot
```

`fail`, `play_for`, `move_to`, `lose_connection` and `refuse_joins` play the
other things that can happen.

## Deterministic simulation

`rda_test::sim::Sim` runs a scenario against a misbehaving Discord and
makes every run with the same seed identical. `Sim::new(seed)` bundles a
`TestClock`, a seeded random number generator (`SimRng`, not
cryptographic), a `MockDiscord` behind a transport that injects latency,
`429`s with `retry_after`, `5xx` responses and transport errors, and a
trace of every request, fault and gateway step. It runs on tokio:
`cargo add --dev tokio --features full,test-util`.

```rust
use rda_test::sim::{Faults, Sim};

#[tokio::test(start_paused = true)]
async fn survives_a_flaky_discord() {
    for seed in 0..50 {
        Sim::new(seed)
            .with_faults(Faults::chaos())
            .run(async |sim: Sim| {
                // Build the client with `.transport(sim.transport())` and
                // `sim.clock()`, queue responses on `sim.discord()`, then
                // drive the bot and assert.
            })
            .await;
    }
}
```

When a scenario panics, the panic message and the test output name the
seed; `Sim::new(seed)` with the same faults reproduces the run exactly.
`Sim::dispatch` sends a dispatch on a `FakeGateway` connection or, with
`Faults::gateway_drops`, drops the connection instead. A trace prints as
text and reads back with `Trace::parse`; `sim.replay(&trace, scenario)`
runs the scenario again and fails at the first entry that differs, which
shows exactly what a change altered.

Runs repeat only on a current-thread runtime with paused time (the
default of `#[tokio::test(start_paused = true)]`) and when the scenario
takes its other random inputs from the simulation (`sim.random()`,
`sim.chance(..)`).

### Oracles

After a run, `trace.check_all()` (or `sim.check_all()`) checks the
properties that must hold whatever the faults, and names the seed of a
failing run:

| Oracle | Rule |
|---|---|
| `check_interactions_answered_once` | No interaction gets two successful initial responses, and every `INTERACTION_CREATE` sent with `Sim::dispatch` gets one. Failed attempts that were retried do not count. |
| `check_no_requests_after_shutdown` | No REST request after `sim.shutdown_complete()`. |
| `check_rate_limits_respected` | After an injected `429` arrives, nothing is sent to the same route until its `retry_after` has passed. |
| `check_per_key_ordering` | Events reported with `sim.handled(seq, key)` arrive in order per key (repeats allowed: delivery is at least once). Sequence numbers start again on a new connection, so events are compared by connection epoch and number. |
| `check_no_lost_events` | Every dispatch sent with `Sim::dispatch` is later reported with `sim.handled` or `sim.filtered`. Interactions are left out (their answer shows they arrived) unless the scenario calls `sim.expect_interaction_reports()`. |

```rust
# use rda_test::sim::{Faults, Sim};
# let seed: u64 = 7;
# let scenario = async |sim: Sim| {};
let trace = Sim::new(seed)
    .with_faults(Faults::chaos())
    .run(scenario)
    .await;
if let Err(failures) = trace.check_all() {
    panic!("{failures}");
}
```

The event oracles need the handlers to report what they got: call
`sim.handled(seq, key)` at the start of each handler (with the channel or
guild the event belongs to as the key) and `sim.filtered(seq)` for events
the bot drops on purpose. A scenario that dispatches events but reports
none fails `check_no_lost_events`, since that is also how a bot whose
handlers never run looks. Each report is matched with the earliest
unreported dispatch of its number; `Sim::dispatch` records the
connection's epoch (`Connection::epoch`, new for every accepted
connection and every READY) with each dispatch, so a reconnect that
starts the numbers again keeps both oracles right.

# Test your commands

A test clicks through your bot faster than you can. This one is for the bot
of the [tutorial](buttons-and-forms.md). Run `cargo add --dev rda-test`, put
the code at the end of `src/main.rs`, below everything else, and run
`cargo test`:

<!-- file: examples/tests/suggestion_box/tutorial.rs -->
```rust,ignore
#[cfg(test)]
mod tests {
    use super::*;
    use rda_test::bot::TestBot;

    #[rda::test]
    async fn a_moderator_approves_an_idea() -> Result {
        let bot = TestBot::new(|router| {
            router
                .register(suggest)
                .register_component(approve)
                .register_component(reject)
                .register_modal(rejected)
        });
        // User 7 sends an idea in the server 1.
        let out = bot
            .slash("suggest")
            .guild(1)
            .user(7)
            .option("idea", "A pet channel")
            .send()
            .await;
        let idea = out.reply().unwrap().sent().unwrap();
        assert_eq!(idea.button_labels(), ["Approve", "Reject"]);

        // User 8, a moderator, clicks on "Approve".
        let out = bot
            .click("approve:7", 900)
            .guild(1)
            .user(8)
            .member_permissions(Permissions::MANAGE_GUILD)
            .send()
            .await;
        let text = out.responses()[0].message().unwrap()["content"].to_string();
        assert!(text.contains("approved the idea of <@7>"), "{text}");
        Ok(())
    }
}
```

What the client gets with `.commands(..)`, `.components(..)` and
`.modals(..)` is registered here one by one with `register`,
`register_component` and `register_modal`. A click on something that is not
registered is answered with "This isn't available right now."

## Commands

`rda-test` runs commands without Discord: `TestBot`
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
| `out.assert_replied_with(text)` | Panics with everything that was sent, and the command's error, unless a reply has exactly this text (user errors read `"❌ ..."`); returns that reply |
| `out.error()` | The error the command ended with, where the user only reads "Something went wrong"; `None` when all went well |
| `out.reply()`, `out.last_reply()` | The first and the last response that carries a message (after a defer, the last is the real answer) |
| `response.sent()` | That message as a `SentMessage`: `content`, `embeds` (Discord's embed model), `components`, `files`, `ephemeral()`, `button("Yes")`, `button_labels()`, `custom_ids()`, `texts()` |
| `out.deferred()`, `out.edits()`, `out.suggestions()`, `out.modal()` | Defers, edits, autocomplete suggestions and modals |
| `bot.discord().sent_messages()` | The messages sent to channels (`POST /channels/{channel_id}/messages`), each a `SentMessage` with its `channel_id` |
| `bot.discord().routes()` | Every request as `"METHOD /template"` lines, in order |
| `.message_fields(json!({..}))` on a click or message menu | What the clicked message holds, for handlers that read `ctx.message()` |
| `bot.discord().unanswered()` | The requests that got a 404, because the test did not say what Discord answers: set it with `bot.discord().respond(..)` |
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

An interaction comes from the user 42 in a direct message with the bot, or in a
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

A bot that plays through Lavalink gets the same from the feature `lavalink`:

```rust,ignore
let fake = rda_test::lavalink::FakeLavalink::new();
let bot = TestBot::new(|router| router.register(play).state(fake.lavalink()));
fake.serve("ytsearch:noise", []); // this search finds nothing

bot.slash("play").option("song", "Ode to Joy").send().await;
assert_eq!(fake.next_track(100).await.info.title, "Ode to Joy");
fake.go_down().await; // the server is gone; `come_back` starts it again
```

## HTTP endpoints

`HttpBot` (feature `http-mode`) and `WebhookEvents` (feature
`webhook-events`) refuse requests that Discord did not sign. In a test,
`RequestSigner` signs them: build the bot with its key, and send its headers
with each body:

```rust,ignore
let signer = rda_test::signed::RequestSigner::new();
let bot = HttpBot::builder(signer.public_key()).commands(ping).build()?;
let headers = signer.headers(RealClock::new().wall(), body);
```

To test how your bot behaves when Discord fails, [simulate it](test-simulation.md).

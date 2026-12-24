# Test events, plugins and tasks

`TestBot` runs commands and components. `TestClient` runs the whole bot: its
event handlers, plugins, cache and tasks, connected to a fake Discord. Tell it
what happened, and look at what the bot did.

Let the function that sets up your bot take a `ClientBuilder`, so that the test
runs the same bot as `main`:

```rust
use rda::client::ClientBuilder;
use rda::event::{EventCtx, GuildMemberAdd};
use rda_test::client::{TestClient, TestGuild};
use serde_json::json;

const GENERAL: ChannelId = ChannelId::new(20).unwrap();

fn my_bot(client: ClientBuilder) -> ClientBuilder {
    client.on(welcome)
}

async fn welcome(member: GuildMemberAdd, ctx: EventCtx) -> Result {
    GENERAL.send(&ctx, format!("Welcome, {}!", member.user.username)).await?;
    Ok(())
}

#[rda::test]
async fn new_members_are_welcomed() {
    let server = TestGuild::new(100).channel(20, "general");
    let bot = TestClient::start_in([server], my_bot).await;

    let ada = json!({"guild_id": "100", "roles": [], "joined_at": "2026-01-01T00:00:00Z",
        "deaf": false, "mute": false, "flags": 0,
        "user": {"id": "7", "username": "ada", "discriminator": "0"}});
    bot.dispatch("GUILD_MEMBER_ADD", &ada).await;

    let sent = bot.discord().sent_messages();
    assert_eq!(sent[0].content.as_deref(), Some("Welcome, ada!"));
    bot.stop().await;
}
```

`dispatch` returns when the handlers are over, so a test can also check that
nothing was sent. The data of an event is what Discord's documentation shows
for it.

## What you can do

| Call | What happens |
|---|---|
| `bot.say(guild, channel, user, "hi")` | A member writes a message |
| `bot.slash("ping").guild(100).send()` | Commands, clicks and forms, as with [`TestBot`](testing.md) |
| `bot.run_task("cleanup")` | A task runs now |
| `bot.join(TestGuild::new(101))` | The bot is added to a server |
| `bot.deliver(name, &data)`, then `bot.idle()` | Several events at once, then wait for all handlers |
| `bot.gateway_requests()` | What the bot asked the gateway for, such as its status |
| `bot.client()` | The client, with its cache and tasks |

`TestGuild` has roles, members and channels, and `edit` changes its JSON for
everything else. The bot may do everything there; `bot_permissions` takes that
away.

The fake Discord accepts answers to commands and messages to channels. For any
other request it answers `404` until you say what it should answer:

```rust
use rda::http::route::Method;
use rda_test::mock::MockResponse;

# async fn example(bot: rda_test::client::TestClient) {
bot.discord().respond(
    Method::Put,
    "/guilds/{guild_id}/members/{user_id}/roles/{role_id}",
    MockResponse::no_content(),
);
# }
```

## Commands that ask something

`send` waits until the command is over. One with `ctx.confirm(..)` is not
before somebody clicks, so take `answered`, which waits for the first answer:

```rust
# async fn example(bot: rda_test::client::TestClient) {
let out = bot.slash("reset").answered().await;
let question = out.reply().unwrap().sent().unwrap();
let yes = question.button("Yes").unwrap().custom_id.clone().unwrap();
bot.click(&yes, 900).send().await;
bot.idle().await; // the command goes on after the click
# }
```

## With a database

`#[rda::test]` pauses the clock: whenever the bot waits, the time jumps to the
next thing that is due. That makes cooldowns quick, but a real database looks
infinitely slow. Use `#[tokio::test]` for those tests.

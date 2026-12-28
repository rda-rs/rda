# Test events, plugins and tasks

`TestBot` runs commands and components. `TestClient` runs the whole bot: its
event handlers, plugins, cache and tasks, connected to a fake Discord. Tell it
what happened, and look at what the bot did.

Let the function that sets up your bot take a `ClientBuilder`, so that the test
runs the same bot as `main`.

```rust
use rda::client::ClientBuilder;
use rda::event::{EventCtx, GuildMemberAdd};
use rda_test::client::{TestClient, TestGuild};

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

    bot.member_join(100, 7).await;

    let sent = bot.discord().sent_messages();
    assert_eq!(sent[0].content.as_deref(), Some("Welcome, user-7!"));
    bot.stop().await;
}
```

`member_join` returns when the handlers are over, so a test can also check that
nothing was sent.

## What you can do

| Call | What happens |
|---|---|
| `bot.say(guild, channel, user, "hi")` | A member writes a message; `say_with` changes its JSON, for an attachment or a reply |
| `bot.react(guild, channel, user, message, "👍")`, `bot.unreact(..)` | A member adds or removes a reaction |
| `bot.member_join(guild, user)`, `bot.member_leave(..)` | Somebody joins or leaves a server |
| `bot.voice_join(guild, channel, user)`, `bot.voice_leave(guild, user)` | Somebody joins, changes or leaves a voice channel |
| `bot.dispatch("CHANNEL_CREATE", &data)` | Any other event, with the JSON of Discord's documentation (`cargo add --dev serde_json`) |
| `bot.slash("ping").guild(100).send()` | Commands, clicks and forms, as with [`TestBot`](testing.md) |
| `bot.run_task("cleanup")` | A task runs now |
| `bot.advance(mins(10))` | Time passes, and what comes due happens |
| `bot.join(TestGuild::new(101))` | The bot is added to a server |
| `bot.deliver(name, &data)`, then `bot.idle()` | Several events at once, then wait for all handlers |
| `bot.gateway_requests()` | What the bot asked the gateway for, such as its status |
| `bot.client()` | The client, with its cache and tasks |

`TestGuild` has roles, members and channels, and `edit` changes its JSON for
everything else. A command or message of a member comes with the roles that
the member has there, and with the permissions of these roles, so a test can
check who may use a command:

```rust
use rda_test::client::{TestClient, TestGuild};

# /// Kicks a member
# #[command(user_permissions = KICK_MEMBERS)]
# async fn kick(ctx: Ctx) -> Result { Ok(()) }
#[rda::test]
async fn only_moderators_kick() {
    let server = TestGuild::new(100)
        .role(201, "Moderator", Permissions::KICK_MEMBERS)
        .member(7)
        .member_role(7, 201)
        .member(8);
    let bot = TestClient::start_in([server], |client| client.commands(kick)).await;
    bot.slash("kick").guild(100).user(7).send().await.assert_replied_with("Kicked.");
    let refused = bot.slash("kick").guild(100).user(8).send().await;
    assert!(refused.reply().unwrap().ephemeral());
}
```

A user whom the `TestGuild` does not name has no roles, and may do what
`@everyone` may. The bot may do everything; `bot_permissions` takes that away.

As with Discord, a bot without `Intents::MESSAGE_CONTENT` gets messages without
their text, unless they mention it (`<@3>`).

Messages the bot sends get an ID each, which `SentMessage::id` tells; the first
answer to a command is 900. A click on such a message brings the whole message:

```rust
# async fn example(bot: rda_test::client::TestClient) {
let out = bot.slash("quiz").send().await;
let question = out.last_reply().unwrap().sent().unwrap();
let id = question.id.unwrap().get();
bot.click("answer:4", id).send().await;
# }
```

The fake Discord accepts answers to commands, messages to channels and the
commands of a server. It knows the messages of the test and the `TestGuild`, so
the bot can edit and delete messages, read members, give roles, and kick or ban.
For any other request it answers `404` until you say what it should answer:

```rust
use rda::http::route::Method;
use rda_test::mock::MockResponse;

# async fn example(bot: rda_test::client::TestClient) {
bot.discord().respond(
    Method::Put,
    "/channels/{channel_id}/permissions/{overwrite_id}",
    MockResponse::no_content(),
);
# }
```

## Jobs and time

With `#[rda::test]`, time passes only when the test says so, and then at once.
`advance` runs the [jobs](jobs.md) and tasks that come due:

```rust
# async fn example(bot: rda_test::client::TestClient) {
use rda::time::mins;

bot.slash("remind").option("text", "Tea!").send().await;
bot.advance(mins(11)).await;
assert_eq!(bot.discord().sent_messages()[0].content.as_deref(), Some("Tea!"));
# }
```

That needs `Store::in_memory()`: the clock of a database does not follow a test.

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

## Forms

`submit_form` fills in the form that a command opened. It finds a field by
its label, and panics when the user could not send the form like that, for
example because a field is empty or a text is too long:

```rust
# async fn example(bot: rda_test::client::TestClient) {
let opened = bot.slash("apply").answered().await;
let out = bot
    .submit_form(&opened)
    .field("Your name", "Ada")
    .field("Languages", ["Rust", "C"])
    .upload("Picture", "ada.png", "image/png")
    .send()
    .await;
out.assert_replied_with("Thanks, Ada!");
# }
```

## With a database

`#[rda::test]` pauses the clock: whenever the bot waits, the time jumps to the
next thing that is due. That makes cooldowns quick, but a real database looks
infinitely slow. Use `#[tokio::test]` for those tests, after
`cargo add --dev tokio --features macros,rt`.

# Options and replies

From here on the bot becomes a **suggestion box**: members send ideas,
moderators approve or reject them. In this step `/suggest` takes an idea
and posts it.

You need: the running bot from [Your first bot](first-bot.md).

## The program

Replace `src/main.rs` with:

```rust
use rda::prelude::*;

/// Sends an idea to the server
#[command(guild_only)]
async fn suggest(
    ctx: Ctx,
    #[option(desc = "Your idea", min_length = 10, max_length = 1000)] idea: String,
) -> Result {
    let author = ctx.user_id();
    ctx.reply(
        Embed::new()
            .title("New suggestion")
            .description(idea)
            .field("From", author.mention().to_string()),
    )
    .await?;
    ctx.followup("Thanks! The moderators will look at it.")
        .ephemeral()
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    rda::telemetry::init()?;
    Client::from_env()?.commands(suggest).run().await
}
```

Run it and type `/suggest`. Discord asks for the idea and does not let you
send one shorter than 10 characters.

## Options

Every parameter after `ctx` is an option of the command. Its type decides
what the user can enter:

| Type | The user picks |
|---|---|
| `String`, `i64`, `f64`, `bool` | text, a number, true or false |
| `User`, `Role`, `TextChannel` | one of them from a list |
| `Option<T>` | the same, but may leave it out |

`min_length` and `max_length` are checked by Discord before your code runs.
[Command options](options.md) has the rest, such as durations and files, and
[Choices](option-choices.md) the lists to pick from.

## Replies

- `ctx.reply(..)` answers the command. It takes text, or an `Embed`: the
  box with a title and fields.
- `.ephemeral()` makes a message only this user can see.
- `ctx.followup(..)` sends another message after the answer.

Discord wants an answer within three seconds. If your command takes longer,
RDA shows "thinking..." for you, and your reply replaces it.

`author.mention()` shows a name but does not ping anyone: messages from RDA
never ping unless you ask for it.

## When something goes wrong

Return an error to stop the command. `ensure!` makes one for the user. Put
this line at the top of `suggest`, before `let author`:

```rust
# let idea = String::new();
ensure!(!idea.contains("http"), "Please describe the idea without links.");
```

The user sees the text, and only they do. Every other error, such as a
failed request, goes to the log, and the user sees "Something went wrong"
with a short reference to search for.

**Next:** [Buttons and forms](buttons-and-forms.md)

# Use the bot from your website

You want a page on which staff change the bot's settings, next to the buttons
in Discord. You do not have to write everything twice: your web server can hand
a click or a form to the running bot, and gets back what the handler answers.

(The answer is JSON: `cargo add serde_json`.)

```rust
use rda::interaction::local::{Interactor, LocalAnswerKind, LocalInteraction, LocalUser};
use rda::prelude::*;

/// A handler as always: a button in Discord
#[component("settings:{part}", unbounded, user_permissions = MANAGE_GUILD)]
async fn settings(ctx: ComponentCtx, part: String) -> Result {
    ctx.update(Reply::new().content(format!("{part} is on"))).await?;
    Ok(())
}

/// Called by your web server, for a visitor who is signed in
async fn page(bot: &Interactor, visitor: LocalUser) -> Result<serde_json::Value> {
    let click = LocalInteraction::button(visitor, "settings:welcome");
    let mut answers = bot.interact(click)?;
    while let Some(answer) = answers.next().await {
        match answer.kind {
            LocalAnswerKind::Defer | LocalAnswerKind::DeferUpdate => {} // still working
            _ => return Ok(answer.body),
        }
    }
    Ok(serde_json::Value::Null)
}
```

`answer.body` is the message as the bot would send it to Discord: `content`,
`embeds` and `components` for your page to show. Files are in `answer.files`.

Everything else works as in Discord: checks, middleware, cooldowns, errors.
Requests that are not an answer, such as a ban or a message to a channel, are
real.

## Get the `Interactor`

- In `main`: `client.interactor()`, after `build()`.
- In a handler: `ctx.state::<Interactor>()?`.

It works while the bot runs. Before that, `interact` returns an error.

## Who is the visitor?

Discord checks who clicks a button. On your website, **you** do:

1. Sign the visitor in with Discord ([OAuth2](oauth2.md)).
2. For every use, look the member up. Never take the permissions from the
   page.

```rust
# async fn visit(bot: rda::interaction::local::Interactor, guild: GuildId, user: UserId) -> Result {
match bot.member(guild, user).await? {
    Some(visitor) => { /* use `visitor` as below */ }
    None => { /* not a member: refuse */ }
}
# Ok(()) }
```

A visitor who is a member may use the commands whose `default_permissions` they
have, as in Discord, and `guild_only` and `contexts` count too. What a server
changed in its own settings (**Server Settings > Integrations**) is not known
here, and neither is the visitor's age: check that yourself before you offer an
`nsfw` command.

## Never trust the page

In Discord, people can only click the buttons you sent. Your web server gets
whatever a browser sends, also buttons that were never on the page:

- Do not take a custom ID from the page. Let it send a short name, and choose
  the custom ID on the server.
- Compare the values of a menu with those you offered, and check the length of
  what was typed. Discord does that in its own forms; here it is up to you.
- Let handlers check permissions themselves (`user_permissions`), as above.

```rust
# use rda::interaction::local::{LocalInteraction, LocalUser};
fn click(visitor: LocalUser, sent: &str) -> Option<LocalInteraction> {
    let custom_id = match sent {
        "welcome" => "settings:welcome",
        "log" => "settings:log",
        _ => return None, // not on the page
    };
    Some(LocalInteraction::button(visitor, custom_id))
}
```

## What you can send

| In Discord | On your page |
|---|---|
| A button | `LocalInteraction::button(visitor, "settings:welcome")` |
| A menu | `LocalInteraction::select(visitor, "settings:colour", ["red"])` |
| A form | `LocalInteraction::modal(visitor, "note").field("text", "Hello")` |
| A command | `LocalInteraction::command(visitor, "greet").option("who", "Ada")` |

Add `.channel(..)` or `.message(..)` when a handler does something with the
channel or the message.

An [in-memory view](views.md) that stays open keeps `answers` open too. Send your
page after the first answer you can show, as above.

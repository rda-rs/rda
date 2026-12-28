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

## Run both in one program

Start the web server beside the client, and stop it when `run` returns. With
[axum](https://docs.rs/axum) (`cargo add axum tokio`):

```rust,ignore
use axum::Router;
use axum::extract::State as Shared;
use axum::routing::post;

async fn welcome(Shared(bot): Shared<Interactor>) -> String {
    // Find out who the visitor is, then call `page(&bot, visitor)`.
    format!("ready: {bot:?}")
}

let client = Client::from_env()?.components(settings).build()?;
let site = Router::new().route("/welcome", post(welcome)).with_state(client.interactor());
let listener = tokio::net::TcpListener::bind("127.0.0.1:8080").await?;
let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
let serving = axum::serve(listener, site).with_graceful_shutdown(async {
    let _ = stopped.await; // when `stop` is dropped
});
let server = tokio::spawn(serving.into_future());
client.run().await?; // until Ctrl+C
drop(stop);
server.await??;
```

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
use rda::interaction::local::{LocalInteraction, LocalUser};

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

## A website inside Discord

An Activity is a website that people open in a voice channel or chat. Turn on
proxy authentication for it in the Developer Portal: Discord then tells your
server with every request who made it. `ActivityProxy` checks that the request
really comes from Discord:

```rust
use rda::activity::{ActivityProxy, PAYLOAD_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER};
# let (proxy, now): (ActivityProxy, Timestamp) = any();
# let headers: std::collections::HashMap<String, String> = any();

let header = |name: &str| headers.get(name).map(String::as_str).unwrap_or_default();
let user = proxy.verify(
    header(SIGNATURE_HEADER),
    header(TIMESTAMP_HEADER),
    header(PAYLOAD_HEADER),
    now,
)?; // an error: answer with status 401
println!("{} asks", user.user_id);
```

To act for the person, for example to read their servers, let the page call
`authorize` of Discord's Embedded App SDK and send your server the code it gets.
That code comes without a redirect, so exchange it like this:

```rust
use rda::http::oauth::{AuthorizationCode, OAuth};
# let (oauth, code): (OAuth, String) = any();

let grant = oauth
    .exchange(&AuthorizationCode::new(code))
    .without_redirect_uri()
    .await?;
let access_token = grant.access_token().expose_secret(); // the page's `authenticate` needs it
# let _ = access_token;
```

[OAuth2](oauth2.md) shows how to make the `OAuth` client.

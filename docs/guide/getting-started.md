# Getting started

This chapter takes you from nothing to a bot that answers a slash command.
You need Rust 1.95 or newer (`rustup update`) and a Discord account.

## 1. Create the application

1. Open the [Discord Developer Portal](https://discord.com/developers/applications)
   and click **New Application**. Give it a name; this is the name users
   see.
2. On the **Bot** page, under **Token**, click **Reset Token** and copy
   the token. Discord shows it only once; if you lose it, reset it again.

The token is the bot's password. Anyone who has it can act as your bot.
Never commit it, paste it in a chat or put it in a screenshot. See
[Keeping the token safe](#keeping-the-token-safe) below.

### Privileged intents

Some data is "privileged" and must be switched on for the bot on the
**Bot** page, under **Privileged Gateway Intents**:

- **Server Members**: member join, leave and update events.
- **Message Content**: the text of messages that do not mention the bot.
- **Presence**: users' online status and activities.

A bot that only uses slash commands, buttons and modals needs none of
them. If your code asks for an intent that is not switched on, RDA stops
at start-up and tells you which one to enable.

## 2. Invite the bot

The bot must be added to a server before it can see anything there.
Build an invite link with your application ID (on the **General
Information** page) and the scopes `bot` and `applications.commands`:

```text
https://discord.com/oauth2/authorize?client_id=YOUR_APPLICATION_ID&scope=bot+applications.commands&permissions=3072
```

`permissions` is the set of permissions the bot asks for, as a number;
`3072` is View Channels and Send Messages. You can also configure an
install link with scopes and permissions on the **Installation** page of
the portal and copy it from there.

Open the link, pick a server you manage (a private test server is best)
and confirm.

## 3. Create the project

```sh
cargo new my-bot
cd my-bot
```

Add RDA to `Cargo.toml`; it brings its own async runtime. RDA is not on
crates.io yet, so depend on the repository:

```toml
[dependencies]
rda = { git = "https://github.com/rda-rs/rda", features = ["telemetry"] }
```

The `telemetry` feature adds `rda::telemetry::init()`, which sets up
logging in one call (see [Seeing what went wrong](#seeing-what-went-wrong)).

The default TLS backend (aws-lc-rs) compiles a C library, so you need a
C toolchain: `cc` or `clang` on Linux and macOS, the Visual Studio build
tools on Windows. If that is a problem, or you want faster clean builds,
use ring instead: turn off the default features and list them with
`tls-ring` in place of `tls-aws-lc`:

```toml
[dependencies]
rda = { git = "https://github.com/rda-rs/rda", default-features = false, features = [
    "gateway", "framework", "cache", "compress-zlib", "tls-ring", "telemetry",
] }
```

ring still compiles a little C and assembly, but needs nothing beyond a
basic C compiler. It has no post-quantum key exchange; aws-lc-rs does.

## 4. Write the bot

Replace `src/main.rs` with:

```rust
use rda::prelude::*;

/// Says hello
#[command]
async fn hello(ctx: Ctx) -> Result {
    ctx.reply(format!("Hello, {}!", ctx.user_id().mention()))
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    rda::telemetry::init()?;
    Client::from_env()?
        .commands(hello)
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        .run()
        .await
}
```

What happens here:

- `use rda::prelude::*;` brings in the names most bots need: `Client`,
  `Ctx`, `Result`, the macros, the event types and the builders.
- `#[command]` turns the function into the slash command `/hello`. The
  first paragraph of the doc comment is the description users see.
- `#[rda::main]` starts the async runtime the bot runs on (no `tokio`
  dependency needed). When `main` returns an error, it is printed and the
  process exits with a code that tells a wrong setup (78) from a failure
  worth retrying later (75).
- `rda::telemetry::init()` writes RDA's log to standard error, filtered
  by `RUST_LOG` (RDA's own messages from `info` up when it is not set).
  Call it first, so the start of the bot is logged too.
- `Client::from_env()` sets up the bot with the token from the
  environment; `.commands(..)` registers commands, `.on(..)` registers an
  event handler. To take the token from somewhere else, use
  `Client::builder(token)`.
- `.run()` connects, makes Discord's list of commands match yours (only
  changes are sent), and runs until you press Ctrl-C.

Mentions such as `ctx.user_id().mention()` (written `<@id>` in the
message) show a name but ping nobody: RDA's messages never ping anyone
unless you ask for it.

## 5. Run it

Pass the token through an environment variable:

```sh
RDA_TOKEN=your-token cargo run
```

On Windows PowerShell:

```powershell
$env:RDA_TOKEN = "your-token"; cargo run
```

`Client::from_env` reads the token from `RDA_TOKEN`, then the file named
by `RDA_TOKEN_FILE`, then `DISCORD_TOKEN`. When none is set, or the value does
not look like a token, the error says what is wrong without printing the
token.

You should see `Logged in as ...`. Type `/hello` in your server.

### Seeing new commands at once

Commands are synced globally by default. While you develop, sync them to
your test server instead, where changes show immediately: copy the
server's ID (enable Developer Mode in Discord's settings, then right-click
the server and choose **Copy Server ID**) and set it in `RDA_DEV_GUILD`:

```sh
RDA_TOKEN=your-token RDA_DEV_GUILD=your-server-id cargo run
```

`Client::from_env` reads it; a value that is not a server ID stops the
bot with an error naming the variable. To set the server in code
instead, call `.dev_guild(guild)` on the builder. The dev guild only
applies to debug builds; a release build always syncs globally. See [Deploying](deploying.md#command-sync).

### Seeing what went wrong

When a command fails with an error that is not meant for the user (a
database error, a failed request), the user sees "Something went wrong
(ref `1a2b3c`)." and the full error goes to the log with the same
reference, so you can find it.

With `rda::telemetry::init()` the log is written to standard error;
`RUST_LOG=debug cargo run` shows more of it. If you install no logger at
all, RDA still prints these errors to standard error, with the reference
and their causes, so a failing command is never silent. Installing a
logger replaces that fallback with the full log.

## Keeping the token safe

- Keep the token out of your source code and out of Git. Read it from the
  environment, or from a file with `RDA_TOKEN_FILE` (handy for container
  secrets).
- If you keep it in a local file such as `.env`, add that file to
  `.gitignore`. RDA does not read `.env` files itself; load it in your
  shell or with a tool of your choice.
- RDA never prints the token: its `Debug` output is redacted and error
  messages name the variable, not the value.
- If the token leaks, reset it on the **Bot** page right away; resetting
  replaces the old token.

RDA is for bot accounts. Automating a user account with its token
("self-bot") is against Discord's terms and not supported.

## Using the REST API without a bot

Scripts, CI jobs and web backends often only need to call Discord's REST
API, without connecting to the gateway. `Http::new` makes a REST client
from the token alone; it has the same rate limiter, retries and errors as
the client a bot uses:

```rust
use rda::http::api::MessageCreateRequest;
use rda::prelude::*;

#[tokio::main]
async fn main() -> Result {
    let http = Http::new(Token::from_env()?);
    let channel = ChannelId::new(80351110224678912).unwrap();
    http.api()
        .create_message(channel, MessageCreateRequest::new().content("Deploy finished"))
        .await?;
    Ok(())
}
```

`Http::new` must run inside a tokio runtime. To change a setting first
(a REST proxy, a dry run, metrics), start with `Http::builder(token)` and
finish with `.build_default()?`.

When Discord adds an endpoint that RDA has no method for yet, call it
with `http.raw(method, path)`. A path RDA knows uses that endpoint's rate
limit; any other path is limited by its channel, guild or webhook, like
Discord does:

```rust
use rda::http::route::Method;
# let http: Http = any();

let response = http
    .raw(Method::Get, "/channels/80351110224678912/new-feature")
    .query("limit", 5)
    .await?;
let value: serde_json::Value = response.json()?;
```

The request takes `.json(..)`, `.query(..)`, `.header(..)` and
`.reason(..)` like any other, and goes through the same rate limiter and
retries.

## Next

- [Commands](commands.md): options, choices, groups and more.
- The [`hello`](../../examples/examples/hello.rs) and
  [`slash_options`](../../examples/examples/slash_options.rs) examples.

# Your first bot

A bot with one command, `/ping`, running on your computer.

You need: the token from [Create your app](create-app.md) and Rust 1.95 or
newer (`rustup update`).

## 1. Create the project

```sh
cargo new suggestion-box
cd suggestion-box
cargo add rda --features telemetry
```

RDA brings its own async runtime; there is nothing else to add.

## 2. Write the bot

Replace `src/main.rs` with:

```rust
use rda::prelude::*;

/// Checks that the bot is alive
#[command]
async fn ping(ctx: Ctx) -> Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    rda::telemetry::init()?;
    Client::from_env()?.commands(ping).run().await
}
```

- `#[command]` turns the function into the slash command `/ping`. The line
  starting with `///` is the description users see.
- `rda::telemetry::init()` shows RDA's log in the terminal.
- `Client::from_env()` reads the token from the environment.
- `.run()` tells Discord about your commands, connects, and runs until you
  press Ctrl-C.

## 3. Run it

In Discord, turn on **Developer Mode** (User Settings, under Advanced or
Developer), then right-click your test server and choose **Copy Server ID**.

On Linux and macOS:

```sh
export RDA_TOKEN=your-token
export RDA_DEV_GUILD=your-server-id
cargo run
```

On Windows (PowerShell):

```powershell
$env:RDA_TOKEN = "your-token"
$env:RDA_DEV_GUILD = "your-server-id"
cargo run
```

The first build takes a few minutes; later ones take seconds. Then type
`/ping` in your server.

`RDA_DEV_GUILD` registers the commands in your test server only, where
changes show at once.

## 4. Change it

Change `"Pong!"` to something else, stop the bot with Ctrl-C and run it
again. That is the whole loop. The [`rda` tool](cli.md) can do it for you:
`rda dev` rebuilds and restarts the bot whenever you save a file.

<details>
<summary>It does not work?</summary>

- **The command does not show up.** Check that `RDA_DEV_GUILD` is the ID of
  the server you are looking at, then restart Discord (Ctrl-R).
- **The bot stops with an error.** The message ends with a link to a page
  that explains it. The usual one is a [rejected token](errors/token-invalid.md).
- **The build fails in `aws-lc-sys`.** A C compiler is missing. Install
  one, or [use the ring backend](compatibility.md#tls-backends).

</details>

**Next:** [Options and replies](options-and-replies.md)

# Your first bot

A bot with one command, `/ping`, running on your computer.

You need: the token from [Create your app](create-app.md) and Rust 1.95 or
newer from [rustup.rs](https://rustup.rs) (`rustup update` if you have it).
On Windows, let the installer add the Visual Studio C++ build tools. On
Debian or Ubuntu, run `sudo apt install build-essential`.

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

The first build takes a few minutes; later ones take seconds. The bot is
ready when the log shows these messages:

```text
gateway intents: GUILDS; none of them is privileged
synced the commands commands=1 ...
the shard is connected shard=0 resumed=false
```

Type `/ping` in your server. The bot answers "Pong!". (A *shard* is one
connection to Discord; your bot has one.)

`RDA_DEV_GUILD` registers the commands in your test server only, where
changes show at once.

## 4. Change it

Change `"Pong!"` to something else, stop the bot with Ctrl-C and run it
again. That is the whole loop.

The token and the server ID are gone when you close the terminal. The
[`rda` tool](cli.md) keeps them for you:

1. Install it with `cargo install rda-cli`.
2. Add a line `.env` to the file `.gitignore`, so the token never gets into
   Git.
3. Write both values into a file `.env` in the project folder:

   ```text
   RDA_TOKEN=your-token
   RDA_DEV_GUILD=your-server-id
   ```

4. Start the bot with `rda dev`. It also restarts the bot whenever you save
   a file.

`cargo run` does not read `.env`.

<details>
<summary>It does not work?</summary>

- **The bot stops with `syncing the commands: ...`.** The bot is not in the
  server that `RDA_DEV_GUILD` names. Open the
  [invite link](create-app.md#3-invite-the-bot) again, and copy the ID with
  a right-click on the **server's** icon.
- **The bot stops with another error.** The message ends with a link that
  explains it. The usual one is a [rejected token](errors/token-invalid.md).
- **The bot runs, but the command does not show up.** Restart Discord
  (Ctrl-R).
- **The build fails in `aws-lc-sys`.** A C compiler is missing. Install the
  build tools named at the top, or
  [use the ring backend](compatibility.md#tls-backends).

</details>

**Next:** [Options and replies](options-and-replies.md)

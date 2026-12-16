//! The smallest useful bot: one slash command and a log line when the bot
//! is online. Start here.
//!
//! Run it with a bot token in `RDA_TOKEN` (or `DISCORD_TOKEN`):
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example hello
//! ```
//!
//! Then type `/hello` in a server the bot is in. The command is synced
//! globally; while developing, set `RDA_DEV_GUILD` to the ID of a test
//! server to sync it there instead, where changes show at once.

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use rda::prelude::*;

/// Says hello
// The first paragraph of the doc comment is the description users see in
// Discord. The function name is the command name: `/hello`.
#[command]
async fn hello(ctx: Ctx) -> Result {
    // `ctx.reply` answers the interaction. Mentions in a reply ping nobody
    // unless you ask for it, so the mention only shows the name.
    ctx.reply(format!("Hello, {}!", ctx.user_id().mention()))
        .await?;
    Ok(())
}

// `#[rda::main]` starts the async runtime; the bot needs no `tokio`
// dependency of its own. An error ends the process with an exit code that
// says whether the setup is wrong (78) or a retry may work (75).
#[rda::main]
async fn main() -> Result {
    // `Client::from_env` reads the token from `RDA_TOKEN`, `RDA_TOKEN_FILE`
    // or `DISCORD_TOKEN` (and explains what to do when none is set), and
    // the test server from `RDA_DEV_GUILD`, if set.
    Client::from_env()?
        // Registered commands are synced to Discord when the bot starts;
        // only changes are sent.
        .commands(hello)
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        // Runs until Ctrl-C, then shuts down cleanly.
        .run()
        .await
}

//! Slash command options: every parameter after the context becomes an
//! option, typed by its Rust type. Shows required and optional options,
//! number and length limits, users, channels and roles, predefined
//! choices from an enum, and a reusable group of options (`Args`).
//!
//! ```text
//! RDA_TOKEN=... RDA_DEV_GUILD=<server id> cargo run -p rda-examples --example slash_options
//! ```
//!
//! With `RDA_DEV_GUILD` set, debug builds sync the commands to that one
//! server, where changes show at once; release builds always sync
//! globally.

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use rda::prelude::*;

/// Rolls dice
#[command]
async fn roll(
    ctx: Ctx,
    // `i64` is an integer option; `min`/`max` are enforced by Discord, so
    // the handler never sees other values. `Option<T>` makes it optional.
    #[option(desc = "How many sides (default 6)", min = 2, max = 100)] sides: Option<i64>,
    // Narrow integer types are checked to fit, too.
    #[option(desc = "How many dice (default 1)", min = 1, max = 10)] count: Option<u8>,
) -> Result {
    let sides = sides.unwrap_or(6);
    let count = count.unwrap_or(1);
    // Not random, to keep the example free of extra dependencies.
    let seed = ctx
        .interaction()
        .ok_or_else(Error::needs_interaction)?
        .core
        .id
        .get();
    let rolls: Vec<String> = (0..u64::from(count))
        .map(|index| ((seed / (index + 1)) % sides.unsigned_abs() + 1).to_string())
        .collect();
    ctx.reply(format!("You rolled {}", rolls.join(", ")))
        .await?;
    Ok(())
}

/// How formal the greeting is. Each variant is one predefined choice; the
/// user picks from a list instead of typing.
#[derive(Choice, Clone, Copy, Debug)]
enum Tone {
    Friendly,
    Formal,
    // `name` changes what the user sees; the value stays `pirate`.
    #[choice(name = "Like a pirate")]
    Pirate,
}

/// Greets someone
#[command(guild_only)]
async fn greet(
    ctx: Ctx,
    // A user option: Discord shows a member picker and sends the ID.
    #[option(desc = "Who to greet")] user: UserId,
    #[option(desc = "How to greet them")] tone: Tone,
    // Strings can have length limits.
    #[option(desc = "Something to add", max_length = 100)] note: Option<String>,
) -> Result {
    let text = match tone {
        Tone::Friendly => format!("Hi <@{user}>!"),
        Tone::Formal => format!("Good day, <@{user}>."),
        Tone::Pirate => format!("Ahoy, <@{user}>!"),
    };
    let text = match note {
        Some(note) => format!("{text} {note}"),
        None => text,
    };
    ctx.reply(text).await?;
    Ok(())
}

/// Options shared by several commands. Each field is one option, described
/// by its doc comment; the fields are flattened into the command.
#[derive(Args)]
struct Target {
    /// The channel to look at
    channel: ChannelId,
    /// A role to mention in the answer
    role: Option<RoleId>,
}

/// Points at a channel
#[command(guild_only)]
async fn point(ctx: Ctx, target: Target) -> Result {
    let role = target
        .role
        .map(|role| format!(" (for <@&{role}>)"))
        .unwrap_or_default();
    ctx.reply(format!("Look over there: <#{}>{role}", target.channel))
        .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = Client::builder(Token::from_env()?)
        // A tuple registers several commands at once.
        .commands((roll, greet, point))
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        });
    if let Some(guild) = std::env::var("RDA_DEV_GUILD")
        .ok()
        .and_then(|id| id.parse().ok())
        .and_then(GuildId::new)
    {
        builder = builder.dev_guild(guild);
    }
    builder.run().await.map_err(|error| error.to_string())?;
    Ok(())
}

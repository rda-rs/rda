//! A small bot showing the main building blocks: slash commands with
//! options and choices, a subcommand group, buttons routed by custom ID, a
//! modal, shared state, event handlers, message replies and waiting for
//! the user's next message.
//!
//! Run it with a bot token in `RDA_TOKEN` (or `DISCORD_TOKEN`):
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example basic
//! ```
//!
//! Set `RDA_DEV_GUILD` to a server ID to sync the commands there at once
//! while developing; otherwise they are synced globally.
//!
//! `!ping` and `/guess` read message text, so they need the privileged
//! Message Content intent: turn it on for the bot in the Developer Portal.

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use std::sync::atomic::{AtomicU64, Ordering};

use rda::prelude::*;

/// How many polls were started, shared by every handler.
#[derive(Default)]
struct Stats {
    polls: AtomicU64,
}

/// Checks that the bot is alive
#[command]
async fn ping(ctx: Ctx) -> Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

/// A temperature unit.
#[derive(Choice, Clone, Copy, Debug)]
enum Unit {
    Celsius,
    Fahrenheit,
}

/// Converts a temperature
#[command]
async fn convert(
    ctx: Ctx,
    #[option(desc = "The temperature to convert", min = -273, max = 10000)] degrees: f64,
    #[option(desc = "The unit it is in")] from: Unit,
) -> Result {
    let (value, to) = match from {
        Unit::Celsius => (degrees * 9.0 / 5.0 + 32.0, "°F"),
        Unit::Fahrenheit => ((degrees - 32.0) * 5.0 / 9.0, "°C"),
    };
    ctx.reply(format!(
        "{degrees} {} is {value:.1} {to}",
        from.choice_name()
    ))
    .await?;
    Ok(())
}

/// Quick polls
#[group(subcommands(poll_start), guild_only)]
pub struct poll;

/// Starts a yes/no poll
#[command(name = "start")]
async fn poll_start(
    ctx: Ctx,
    State(stats): State<Stats>,
    #[option(desc = "The question", max_length = 200)] question: String,
) -> Result {
    let number = stats.polls.fetch_add(1, Ordering::Relaxed) + 1;
    let buttons = Component::row([
        Button::success("Yes", vote::id(number, true)),
        Button::danger("No", vote::id(number, false)),
    ]);
    ctx.reply(
        Reply::new()
            .content(format!("Poll #{number}: {question}"))
            .component(buttons),
    )
    .await?;
    Ok(())
}

/// A click on a poll button; works after a restart too, because the poll
/// number and the answer travel in the custom ID.
#[component("vote:{number}:{yes}")]
async fn vote(ctx: ComponentCtx, number: u64, yes: bool) -> Result {
    let answer = if yes { "yes" } else { "no" };
    ctx.reply(
        Reply::new()
            .content(format!("You voted {answer} in poll #{number}."))
            .ephemeral(),
    )
    .await?;
    Ok(())
}

/// The feedback form.
#[derive(Modal)]
#[modal(title = "Feedback")]
struct Feedback {
    #[input(label = "Subject", max_length = 100)]
    subject: String,
    #[input(label = "Details", paragraph, placeholder = "What happened?")]
    details: Option<String>,
}

/// Sends feedback to the developers
#[command]
async fn feedback(ctx: Ctx) -> Result {
    ctx.show_modal(Feedback::form(feedback_sent::id())).await
}

/// A submitted feedback form.
#[modal("feedback")]
async fn feedback_sent(ctx: ModalCtx, form: Feedback) -> Result {
    let details = form.details.as_deref().unwrap_or("no details");
    ctx.reply(
        Reply::new()
            .content(format!("Thanks! Got “{}” ({details}).", form.subject))
            .ephemeral(),
    )
    .await?;
    Ok(())
}

/// Guess the number I am thinking of
#[command]
async fn guess(ctx: Ctx) -> Result {
    // Not random, to keep the example free of extra dependencies. A slash
    // command always has an interaction; `interaction()` is `None` only
    // when a command with the `prefix` key runs from a message.
    let interaction = ctx.interaction().ok_or_else(Error::needs_interaction)?;
    let secret = interaction.core.id.get() % 10 + 1;
    let user = ctx.user_id();
    let channel = ctx.channel_id();
    // Start waiting before asking, so a quick answer is not missed.
    let answer = ctx
        .wait_for(move |message: &MessageCreate| {
            message.author.id == user && Some(message.channel_id) == channel
        })
        .timeout(secs(30));
    ctx.reply("I am thinking of a number from 1 to 10. Type it!")
        .await?;
    let Some(message) = answer.await? else {
        ctx.followup(format!("Too slow! It was {secret}.")).await?;
        return Ok(());
    };
    let text = match message.content.trim().parse::<u64>() {
        Ok(number) if number == secret => "Right!".to_owned(),
        Ok(_) => format!("No, it was {secret}."),
        Err(_) => format!("That is not a number. It was {secret}."),
    };
    message.reply(text).await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Logs to standard error; RUST_LOG=debug shows more.
    rda::telemetry::init()?;
    let mut builder = Client::builder(Token::from_env()?)
        .intents(Intents::MESSAGE_CONTENT)
        .commands((ping, convert, poll, feedback, guess))
        .components(vote)
        .modals(feedback_sent)
        .state(Stats::default())
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        .on(async |message: MessageCreate| {
            if message.content == "!ping" {
                message.reply("Pong!").await?;
            }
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

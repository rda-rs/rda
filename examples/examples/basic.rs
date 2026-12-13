//! A small bot showing the main building blocks: slash commands with
//! options and choices, a subcommand group, buttons routed by custom ID, a
//! modal, shared state and an event handler.
//!
//! Run it with a bot token in `RDA_TOKEN` (or `DISCORD_TOKEN`):
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example basic
//! ```
//!
//! Set `RDA_DEV_GUILD` to a server ID to sync the commands there at once
//! while developing; otherwise they are synced globally.

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use std::sync::atomic::{AtomicU64, Ordering};

use rda::builders::Reply;
use rda::builders::component::{Button, Component};
use rda::client::Client;
use rda::event::Ready;
use rda::interaction::component::ComponentCtx;
use rda::interaction::ctx::{Ctx, State};
use rda::interaction::modal::{Modal, ModalCtx};
use rda::model::id::GuildId;
use rda::model::secret::Token;

/// How many polls were started, shared by every handler.
#[derive(Default)]
struct Stats {
    polls: AtomicU64,
}

/// Checks that the bot is alive
#[rda::command]
async fn ping(ctx: Ctx) -> rda::Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

/// A temperature unit.
#[derive(rda::Choice, Clone, Copy, Debug)]
enum Unit {
    Celsius,
    Fahrenheit,
}

/// Converts a temperature
#[rda::command]
async fn convert(
    ctx: Ctx,
    #[option(desc = "The temperature to convert", min = -273, max = 10000)] degrees: f64,
    #[option(desc = "The unit it is in")] from: Unit,
) -> rda::Result {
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
#[rda::group(subcommands(poll_start), guild_only)]
pub struct poll;

/// Starts a yes/no poll
#[rda::command(name = "start")]
async fn poll_start(
    ctx: Ctx,
    State(stats): State<Stats>,
    #[option(desc = "The question", max_length = 200)] question: String,
) -> rda::Result {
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
#[rda::component("vote:{number}:{yes}")]
async fn vote(ctx: ComponentCtx, number: u64, yes: bool) -> rda::Result {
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
#[derive(rda::Modal)]
#[modal(title = "Feedback")]
struct Feedback {
    #[input(label = "Subject", max_length = 100)]
    subject: String,
    #[input(label = "Details", paragraph, placeholder = "What happened?")]
    details: Option<String>,
}

/// Sends feedback to the developers
#[rda::command]
async fn feedback(ctx: Ctx) -> rda::Result {
    ctx.show_modal(Feedback::form(feedback_sent::id())).await
}

/// A submitted feedback form.
#[rda::modal("feedback")]
async fn feedback_sent(ctx: ModalCtx, form: Feedback) -> rda::Result {
    let details = form.details.as_deref().unwrap_or("no details");
    ctx.reply(
        Reply::new()
            .content(format!("Thanks! Got “{}” ({details}).", form.subject))
            .ephemeral(),
    )
    .await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut builder = Client::builder(Token::from_env()?)
        .commands((ping, convert, poll, feedback))
        .components(vote)
        .modals(feedback_sent)
        .state(Stats::default())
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

//! Parts of the `basic` example written without macros: commands with
//! `CommandBuilder`, a button with `ComponentBuilder`, and plain async
//! closures. Use this style for commands decided at run time, or to
//! define commands without the attribute macros.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example basic_without_macros
//! ```

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use std::sync::atomic::{AtomicU64, Ordering};

use rda::builders::component::{Button, Component};
use rda::client::Client;
use rda::event::Ready;
use rda::interaction::builder::{CommandBuilder, ComponentBuilder};
use rda::interaction::command::Defer;
use rda::interaction::component::ComponentCtx;
use rda::interaction::ctx::{Ctx, State};
use rda::model::command::{ChoiceValue, CommandOption};

/// How many conversions were made, shared by every handler.
#[derive(Default)]
struct Stats {
    conversions: AtomicU64,
}

// `#[rda::main]` only starts the async runtime and turns the result into
// the exit code; `#[tokio::main]` or a runtime built by hand works too.
#[rda::main]
async fn main() -> rda::Result {
    let ping =
        CommandBuilder::slash("ping", "Checks that the bot is alive").handler(async |ctx: Ctx| {
            let again = Component::row([Button::secondary("Ping again", "ping-again")]);
            ctx.reply("Pong!").component(again).await?;
            Ok(())
        });
    let ping_again = ComponentBuilder::new("ping-again").handler(async |ctx: ComponentCtx| {
        ctx.reply("Pong again!").ephemeral().await?;
        Ok(())
    });

    let convert = CommandBuilder::slash("convert", "Converts a temperature")
        .option(
            CommandOption::number("degrees", "The temperature to convert")
                .required()
                .value_range(Some(-273.0), Some(10_000.0)),
        )
        .option(
            CommandOption::string("from", "The unit it is in")
                .required()
                .choice("Celsius", ChoiceValue::String("celsius".into()))
                .choice("Fahrenheit", ChoiceValue::String("fahrenheit".into())),
        )
        .defer(Defer::Off)
        .handler(async |ctx: Ctx, State(stats): State<Stats>| {
            let degrees: f64 = ctx.option("degrees")?;
            let from: String = ctx.option("from")?;
            let (value, to) = if from == "celsius" {
                (degrees * 9.0 / 5.0 + 32.0, "°F")
            } else {
                ((degrees - 32.0) * 5.0 / 9.0, "°C")
            };
            let count = stats.conversions.fetch_add(1, Ordering::Relaxed) + 1;
            ctx.reply(format!("{value:.1} {to} (conversion #{count})"))
                .await?;
            Ok(())
        });

    Client::from_env()?
        .commands((ping, convert))
        .components(ping_again)
        .state(Stats::default())
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        .run()
        .await
}

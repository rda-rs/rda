//! Autocomplete: suggestions while the user types an option. A completer
//! gets the text typed so far and returns up to 25 suggestions; it can
//! also read the other options the user filled in.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example autocomplete
//! ```
//!
//! Discord does not force the user to pick a suggestion, so the command
//! still checks the final value.

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use rda::interaction::autocomplete::filter;
use rda::prelude::*;

const FRUITS: &[&str] = &[
    "Apple",
    "Apricot",
    "Banana",
    "Blackberry",
    "Blueberry",
    "Cherry",
    "Grape",
    "Lemon",
    "Mango",
    "Orange",
    "Peach",
    "Pear",
    "Plum",
    "Raspberry",
    "Strawberry",
];

const VEGETABLES: &[&str] = &[
    "Broccoli", "Carrot", "Cucumber", "Leek", "Onion", "Pepper", "Potato", "Spinach",
];

/// Which list to search.
#[derive(Choice, Clone, Copy, Debug)]
enum Kind {
    Fruit,
    Vegetable,
}

/// Suggests names from the chosen list: those starting with what was
/// typed first, then those containing it. It must answer within about
/// 2.5 seconds; keep completers fast.
async fn complete_name(ctx: AutocompleteCtx, typed: String) -> Vec<&'static str> {
    // The other options arrive as partial values, read with the same
    // types as the command's parameters (`None` until they are filled in).
    let list = match ctx.partial::<Kind>("kind") {
        Some(Kind::Vegetable) => VEGETABLES,
        _ => FRUITS,
    };
    // Case-insensitive, best matches first, at most 25 (Discord's limit).
    filter(list.iter().copied(), &typed)
}

/// Finds a fruit or vegetable
#[command]
async fn find(
    ctx: Ctx,
    #[option(desc = "Fruit or vegetable")] kind: Kind,
    #[option(desc = "Start typing a name", autocomplete = complete_name)] name: String,
) -> Result {
    let list = match kind {
        Kind::Fruit => FRUITS,
        Kind::Vegetable => VEGETABLES,
    };
    // The user may have ignored the suggestions; check the value.
    let found = list
        .iter()
        .find(|item| item.eq_ignore_ascii_case(&name))
        .or_user(format!(
            "I don't know “{name}”. Pick one of the suggestions."
        ))?;
    ctx.reply(format!(
        "{found} is a fine {}.",
        kind.choice_name().to_lowercase()
    ))
    .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands(find)
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        .run()
        .await
}

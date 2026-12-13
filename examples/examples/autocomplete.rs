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

/// Suggests names from the chosen list that contain what was typed. It
/// must answer within about 2.5 seconds; keep completers fast.
async fn complete_name(ctx: AutocompleteCtx, typed: String) -> Vec<&'static str> {
    // The other options arrive as partial values: read them as strings.
    // A choice option sends its value, the variant name in snake_case.
    let list = match ctx.option::<String>("kind").as_deref() {
        Some("vegetable") => VEGETABLES,
        _ => FRUITS,
    };
    let typed = typed.to_lowercase();
    list.iter()
        .copied()
        .filter(|name| name.to_lowercase().contains(&typed))
        .take(25)
        .collect()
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

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    Client::builder(Token::from_env()?)
        .commands(find)
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        .run()
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

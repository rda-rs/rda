# Autocomplete from a list

`/timezone` suggests time zones while the user types, names that start
with the typed text first, then names that contain it.

**Needs:** no intents and no permissions.

<!-- file: examples/examples/cookbook_autocomplete.rs -->
```rust
//! Cookbook: `/timezone` suggests time zones from a fixed list while the
//! user types, best matches first.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_autocomplete
//! ```

use rda::interaction::autocomplete::filter_by;
use rda::prelude::*;

/// The list to suggest from: (what the user sees, the value sent back).
const ZONES: &[(&str, &str)] = &[
    ("Amsterdam (Europe)", "Europe/Amsterdam"),
    ("Berlin (Europe)", "Europe/Berlin"),
    ("Chicago (America)", "America/Chicago"),
    ("Lagos (Africa)", "Africa/Lagos"),
    ("London (Europe)", "Europe/London"),
    ("Los Angeles (America)", "America/Los_Angeles"),
    ("New York (America)", "America/New_York"),
    ("Paris (Europe)", "Europe/Paris"),
    ("São Paulo (America)", "America/Sao_Paulo"),
    ("Seoul (Asia)", "Asia/Seoul"),
    ("Singapore (Asia)", "Asia/Singapore"),
    ("Sydney (Australia)", "Australia/Sydney"),
    ("Tokyo (Asia)", "Asia/Tokyo"),
    ("Vienna (Europe)", "Europe/Vienna"),
    ("Zurich (Europe)", "Europe/Zurich"),
];

/// Names that start with what was typed first, then names that contain
/// it; at most 25, Discord's limit.
async fn complete_zone(_ctx: AutocompleteCtx, typed: String) -> Vec<(&'static str, String)> {
    filter_by(ZONES.iter().copied(), &typed, |(name, _)| name)
        .into_iter()
        .map(|(name, value)| (name, value.to_owned()))
        .collect()
}

/// Sets your time zone
#[command]
async fn timezone(
    ctx: Ctx,
    #[option(desc = "Start typing a city", autocomplete = complete_zone)] zone: String,
) -> Result {
    // Discord lets the user send any text; accept only values of the list.
    let (name, _) = ZONES
        .iter()
        .find(|(_, value)| *value == zone)
        .or_user("Pick one of the suggested time zones.")?;
    ctx.reply(format!("Your time zone is now {name}."))
        .ephemeral()
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?.commands(timezone).run().await
}
```

Notes:

- A suggestion has a name the user sees and a value the command gets;
  here the value is the IANA time zone name.
- Discord shows at most 25 suggestions, and the completer must answer
  within about 2.5 seconds, so keep it to in-memory lookups.
- The user can ignore the suggestions and send any text, so the command
  checks the value against the list again.
- For a fixed list of up to 25 values, a `#[derive(Choice)]` enum is
  simpler and needs no completer. See
  [Autocomplete](autocomplete.md) for reading other options from
  the completer and for who gets suggestions.

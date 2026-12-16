//! Cookbook: `/timezone` suggests time zones from a fixed list while the
//! user types, best matches first.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_autocomplete
//! ```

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
    let typed = typed.to_lowercase();
    let (mut starts, contains): (Vec<_>, Vec<_>) = ZONES
        .iter()
        .filter(|(name, _)| name.to_lowercase().contains(&typed))
        .partition(|(name, _)| name.to_lowercase().starts_with(&typed));
    starts.extend(contains);
    starts
        .into_iter()
        .take(25)
        .map(|&(name, value)| (name, value.to_owned()))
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

//! Cookbook: reaction roles. Members react to the message `ROLES_MESSAGE`
//! with 🎮 or 📰 to get the role in `GAMES_ROLE` or `NEWS_ROLE`; removing
//! the reaction removes the role again.
//!
//! ```text
//! RDA_TOKEN=... ROLES_MESSAGE=... GAMES_ROLE=... NEWS_ROLE=... \
//!     cargo run -p rda-examples --example cookbook_reaction_roles
//! ```

use rda::plugin::ReactionRoles;
use rda::prelude::*;

/// The ID in the environment variable `name`.
fn id_from_env<T: std::str::FromStr>(name: &str) -> Result<T> {
    std::env::var(name)
        .ok()
        .and_then(|text| text.parse().ok())
        .or_user(format!("Set {name} to the ID to use."))
}

#[rda::main]
async fn main() -> Result {
    let message: MessageId = id_from_env("ROLES_MESSAGE")?;
    Client::from_env()?
        // The plugin asks for the reaction intent by itself.
        .plugin(
            ReactionRoles::new()
                .message(message)
                .bind("🎮", id_from_env("GAMES_ROLE")?)
                .bind("📰", id_from_env("NEWS_ROLE")?),
        )
        .run()
        .await
}

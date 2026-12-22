# Reaction roles

Members get a role by reacting to a message: 🎮 gives the role in
`GAMES_ROLE`, 📰 the role in `NEWS_ROLE`, on the message whose ID is in
`ROLES_MESSAGE`. Removing the reaction removes the role. Post the message
yourself (or with the bot), add the two reactions so members only have
to click them, and copy its ID (Developer Mode, then right-click › Copy
Message ID).

**Needs:** the **Guild Message Reactions** intent, which the plugin asks
for by itself (it is not privileged). The bot needs **Manage Roles**, and
both roles must be **below the bot's highest role**.

<!-- file: examples/examples/cookbook_reaction_roles.rs -->
```rust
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
```

Notes:

- `ReactionRoles` is a [plugin](plugins.md#plugins): chain
  more `.message(id)` calls with their own `.bind(..)`s for more
  messages. `.mode(ReactionRoleMode::Unique)` makes a message hand out
  one of its roles at a time (picking a color removes the old one), and
  `ReactionRoleMode::AddOnly` keeps the role when the reaction goes.
- Custom emojis are bound by ID: `.bind(EmojiId::new(..)?, role)`, or
  `.bind("name:id", role)`.
- The reaction events carry the message and emoji, so the plugin works
  without the message cache and in any channel. Reactions by bots,
  including the bot's own, are ignored.
- Discord does not replay reactions made while the bot is offline; those
  members get their role the next time they react. Compared to the
  [role menu](recipe-role-menu.md), reactions are quicker to set up, while the menu
  shows the roles by name and needs no intent.

//! Command groups, checks and cooldowns: a `/tag` command with the
//! subcommands `/tag add`, `/tag show`, `/tag list` and `/tag remove`
//! that stores short texts per server.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example groups_tags
//! ```
//!
//! Tags live in memory and are gone when the bot stops; a real bot would
//! keep them in a database.

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use std::collections::BTreeMap;
use std::sync::Mutex;

use rda::prelude::*;

/// The tags of every server: (server, tag name) to text.
#[derive(Default)]
struct Tags(Mutex<BTreeMap<(GuildId, String), String>>);

/// Stores, shows and removes tags
// A group is a unit struct; only the group is registered. `guild_only`
// is a top-level setting, so it goes here and covers every subcommand.
#[group(subcommands(tag_add, tag_show, tag_list, tag_remove), guild_only)]
pub struct tag;

/// A check: it runs before the command and can reject it. A user error
/// (from `ensure!`, `bail!` or `or_user`) is shown to the user; the
/// command does not run.
async fn server_has_tags(ctx: Ctx) -> Result {
    let guild = ctx.guild_id()?;
    let State(tags) = ctx.state::<Tags>()?;
    let any = tags
        .0
        .lock()
        .expect("tags lock")
        .keys()
        .any(|(server, _)| *server == guild);
    rda::ensure!(any, "This server has no tags yet. Add one with `/tag add`.");
    Ok(())
}

/// Adds a tag
// The subcommand's name comes from its own `name` key. The cooldown lets
// each user add one tag every ten seconds; a user on cooldown is told how
// long to wait.
#[command(name = "add", cooldown = per_user(secs(10)))]
async fn tag_add(
    ctx: Ctx,
    State(tags): State<Tags>,
    #[option(desc = "The tag's name", min_length = 1, max_length = 32)] name: String,
    #[option(desc = "The text to store", max_length = 1000)] text: String,
) -> Result {
    let guild = ctx.guild_id()?;
    let name = name.to_lowercase();
    {
        let mut tags = tags.0.lock().expect("tags lock");
        rda::ensure!(
            !tags.contains_key(&(guild, name.clone())),
            "The tag `{name}` exists already."
        );
        tags.insert((guild, name.clone()), text);
    }
    ctx.reply(Reply::new().content(format!("Added `{name}`.")).ephemeral())
        .await?;
    Ok(())
}

/// Shows a tag
#[command(name = "show")]
async fn tag_show(
    ctx: Ctx,
    State(tags): State<Tags>,
    #[option(desc = "The tag's name")] name: String,
) -> Result {
    let guild = ctx.guild_id()?;
    let text = tags
        .0
        .lock()
        .expect("tags lock")
        .get(&(guild, name.to_lowercase()))
        .cloned()
        .or_user(format!("There is no tag `{name}`."))?;
    ctx.reply(text).await?;
    Ok(())
}

/// Lists the tags of this server
#[command(name = "list", check = server_has_tags, ephemeral)]
async fn tag_list(ctx: Ctx, State(tags): State<Tags>) -> Result {
    let guild = ctx.guild_id()?;
    let names: Vec<String> = tags
        .0
        .lock()
        .expect("tags lock")
        .keys()
        .filter(|(server, _)| *server == guild)
        .map(|(_, name)| format!("`{name}`"))
        .collect();
    // `ephemeral` on the command makes this reply visible only to the user.
    ctx.reply(format!("Tags: {}", names.join(", "))).await?;
    Ok(())
}

/// Removes a tag
#[command(name = "remove", check = server_has_tags)]
async fn tag_remove(
    ctx: Ctx,
    State(tags): State<Tags>,
    #[option(desc = "The tag's name")] name: String,
) -> Result {
    let guild = ctx.guild_id()?;
    tags.0
        .lock()
        .expect("tags lock")
        .remove(&(guild, name.to_lowercase()))
        .or_user(format!("There is no tag `{name}`."))?;
    ctx.reply(format!("Removed `{name}`.")).await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    Client::builder(Token::from_env()?)
        .commands(tag)
        .state(Tags::default())
        .on(async |ready: Ready| {
            println!("Logged in as {}", ready.user.username);
            Ok(())
        })
        .run()
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

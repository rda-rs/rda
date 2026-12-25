# How commands reach Discord

You do not have to do anything: the bot syncs its commands when it
starts. This page is for when you want to know what happens, or change
it.

Every time the bot starts, the client compares your registered commands
with what Discord has and changes only what differs: one request to read
them, and one to overwrite them if anything changed. Unchanged commands
cost nothing, and commands that stay keep their IDs.

- **Debug builds with a dev guild** sync to that one server, where
  changes show at once. The dev guild comes from `.dev_guild(..)` in
  code, from `RDA_DEV_GUILD` read by `Client::from_env`, or from a
  configuration (`dev_guild` in `rda.toml`, `RDA_DEV_GUILD`,
  `--dev-guild`). `Client::builder` alone never reads the environment. Use a private test server. A server shows both its own and the
  global commands, so if the bot also has global commands they appear
  twice there: RDA warns about it, and `.dev_mode(DevMode::ClearGlobal)`
  removes the global ones (only for a development application nobody
  else uses).
- **Release builds** (and debug builds without `dev_guild`) sync
  globally, to every server and DM where the bot is available.

Two guards protect a running bot from a bad deploy:

- An empty command list is never synced over registered commands, so a
  build that forgot `.commands(..)` cannot wipe them.
- A sync that would remove more than 20% of the registered commands (and
  more than three) is refused: the bot logs an error, keeps the registered
  commands and starts with them. For the deployment that removes them on
  purpose, call `.allow_command_mass_delete()` on the builder, or run
  `rda commands sync --apply --allow-delete` once.

This also matters when you go back to an older build: it knows fewer
commands. If that is more than the guard allows, the newer commands stay
visible and answer "This isn't available right now." until the next build that
has them, or until you remove them as above.

## Remove the copies in a test server

Commands synced to the test server while developing stay there. Once the
same commands are also registered globally, that server shows both
copies. They do no harm. To remove them, save this program as
`examples/clear.rs` in your project, put in your server's ID and run
`cargo run --example clear` once, with the bot's token set as usual:

```rust
use rda::prelude::*;

#[rda::main]
async fn main() -> Result {
    let http = Http::new(Token::from_env()?);
    let app = http.api().get_my_application().await?.id;
    let test_server = GuildId::new(123456789012345678).unwrap();
    http.clear_commands(app, Some(test_server)).await?;
    println!("Done.");
    Ok(())
}
```

A debug build of the bot with `RDA_DEV_GUILD` adds them again.

## Other things to know

Commands that a server adds while the bot runs are a page of their own:
[Commands a server makes itself](server-commands.md).

Run only **one process per bot token**, unless the processes split the
shards between them ([shard ranges](sharding.md)). Two processes that
run the same shards both receive the same interactions and events, and
both try to answer them.

# Wrong setup

Code: `setup` · `ErrorKind::Setup` · the bot does not start

## What happens

Something about the bot itself is wrong, so it stops before it connects,
or right at the start. The message says what:

- **"the client setup has 2 problem(s)"**: the client builder refuses what
  you gave it, such as two commands with the same name, a name or a
  description Discord does not allow, custom ID templates that overlap,
  or a plugin that needs another one. Every problem is listed, not only
  the first.
- **an invalid setting**: a value in `rda.toml`, in an environment variable
  or on the command line cannot be used; the message names it.
- **"syncing the commands to the dev guild .."**: Discord does not let the
  bot into that server. The ID is wrong, or the bot was never invited.
- **a shard setup** that Discord would refuse.

One message of this kind does not stop the bot: **"refusing to remove 12 of 20
registered commands"**. The new version of the bot has far fewer commands than
Discord knows, which usually means that a `.commands(..)` line is missing. The
bot runs and leaves the registered commands as they are.

## What to do

Change what the message names and start again; nothing else helps.

- For the dev guild, turn on Developer Mode in Discord, right-click your
  test server and choose Copy Server ID. Put that number into
  `RDA_DEV_GUILD`, and [invite the bot](../create-app.md) to the server.
- If the commands are meant to go, call `.allow_command_mass_delete()` on
  the client builder for this one deployment. The log names them. See
  [How commands reach Discord](../command-sync.md).
- For settings, see [Configuration](../configuration.md); for shards,
  [Sharding](../sharding.md).

## Seen as

- The error `run` or `build` returns, printed as `Error: ..` with a link to
  this page.
- `#[rda::main]` exits with code 78, so a supervisor can stop restarting
  the bot.

# Ready-made plugins

`rda::plugin` has the features many servers ask for. Add the ones you
want; each brings its commands, buttons and intents with it:

```rust
use rda::plugin::{Giveaways, ServerLog, Starboard, Tickets, Welcome};
use rda::store::Store;

Client::from_env()?
    .store(Store::local("bot.redb")?)
    .plugin(ServerLog::new().command())
    .plugin(Welcome::new().command())
    .plugin(Starboard::new().command())
    .plugin(Giveaways::new())
    .plugin(Tickets::new())
    .run()
    .await?;
```

| Plugin | What it does | Commands |
|---|---|---|
| `ServerLog` | Reports bans, deleted messages, changed channels and more | `/server-log` |
| `Welcome` | Greets new members and gives them a role | `/welcome` |
| `Starboard` | Copies messages with enough ⭐ to a channel | `/starboard` |
| `Giveaways` | Members enter with a button; winners are drawn at the end | `/giveaway` |
| `Tickets` | Members open a private thread with the staff | `/ticket-panel` |
| `ReactionRoles` | Gives roles for reactions, see the [cookbook](recipe-reaction-roles.md) | none |

Only members with the Manage Server permission see the commands. You can
change that per command in the server settings, under Integrations.

## Settings

`ServerLog`, `Welcome` and `Starboard` need to know their channel. A bot for
one server can name it in the code. A bot for many servers lets each of
them choose, with `.command()`; this needs a store:

```rust
# use rda::plugin::Welcome;
# let (guild, channel, role): (GuildId, ChannelId, RoleId) = any();
let plugin = Welcome::new()
    .channel(guild, channel)
    .role(guild, role)
    .message("Welcome to {server}, {member}!")
    .goodbye("{name} has left.");
```

## What they need

- `ServerLog` needs the View Audit Log permission for moderation reports.
  Reports about members and messages need the *Server Members* and *Message
  Content* intents, which you switch on in the Developer Portal. Choose what
  is reported with `.only(..)` and `.also(..)`.
- `Welcome` needs the *Server Members* intent, and Manage Roles with a role
  above the one it gives.
- `Starboard` copies only messages from channels everyone can see.
- `Giveaways` needs a store. With one that outlasts a restart, such as
  `Store::local`, a giveaway that runs out while the bot is offline ends
  when it is back.
- `Tickets` needs Create Private Threads, Send Messages in Threads and
  Manage Threads. A closed ticket is saved as a file if `/ticket-panel` was
  given a log channel; the *Message Content* intent puts the texts in it.

The documentation of each type lists its options.

## Transcripts

`rda::ext::transcript` turns a channel or thread into a file, as `Tickets`
does:

```rust
# async fn save(ctx: Ctx, thread: ChannelId, log: ChannelId) -> Result {
let transcript = rda::ext::transcript(thread, &ctx).limit(500).await?;
log.send(&ctx, Reply::new().file(transcript.html_file("talk.html")))
    .await?;
# Ok(())
# }
```

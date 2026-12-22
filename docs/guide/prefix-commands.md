# Prefix commands

Before slash commands, bots read commands from ordinary messages:
`!roll 20`. RDA supports this for bots that need it, as **hybrid
commands**: one `#[command]` that runs both as a slash command and from
messages, with the same handler and the same `Ctx`.

> **Not recommended for new bots.** Reading commands from messages needs
> the privileged **Message Content** intent. Once your bot can reach
> 10,000 users you must apply for it, and reapply every year to keep it.
> Without it, Discord hides the
> text of almost every message from your bot. Slash commands need no
> intent, show users what options exist, validate input before your code
> runs and work in DMs and servers alike. Use prefix commands to keep an
> existing bot's commands working, not as the default.

## A hybrid command

Add `prefix` (and optionally `aliases`) to a slash command:

```rust
use rda::prelude::*;

/// Rolls a die
#[command(prefix, aliases = ["r"])]
async fn roll(ctx: Ctx, #[option(min = 2, max = 100)] sides: Option<i64>) -> Result {
    let sides = sides.unwrap_or(6);
    ctx.reply(format!("You rolled a {}.", sides / 2)).await?;
    Ok(())
}
```

Then tell the client which prefixes to accept:

```rust
# /// Rolls a die
# #[command(prefix)]
# async fn roll(ctx: Ctx) -> Result { Ok(()) }
use rda::prelude::*;

Client::from_env()?
    .commands(roll)
    .prefix(PrefixConfig::new().prefix("!"))
    .intents(Intents::GUILDS | Intents::MESSAGE_CONTENT)
    .run()
    .await?;
```

Now `/roll 20`, `!roll 20`, `!r 20` and `@YourBot roll 20` all run the
same handler. Command names and aliases match regardless of case
(`!Roll`); prefixes are matched exactly.

## Prefix-only commands

`prefix_only` instead of `prefix` makes a command that is used from
messages only:

```rust
/// Repeats what you say
#[command(prefix_only, aliases = ["echo"])]
async fn say(ctx: Ctx, #[option(rest)] text: String) -> Result {
    ctx.reply(text).await?;
    Ok(())
}
```

It is not registered with Discord, so it has no slash form and no
interaction ever reaches it; everything else (options, checks,
permissions, middleware) works as for a hybrid command. It still needs
a description and option descriptions: help listings show them. The
`/help` command lists slash commands only and leaves it out.

## Groups and subcommands

A `#[group]` with `prefix` is invoked from messages too: the word after
the group's name picks the subcommand, and the rest are its options.

```rust
/// Sets a setting
#[command(name = "set", prefix, aliases = ["put"])]
async fn config_set(ctx: Ctx, key: String, #[option(rest)] value: String) -> Result {
    ctx.reply(format!("{key} = {value}")).await?;
    Ok(())
}
#
# /// Shows a setting
# #[command(name = "get", prefix)]
# async fn config_get(ctx: Ctx, key: String) -> Result { Ok(()) }

/// Changes the settings
#[group(name = "config", prefix, aliases = ["cfg"], subcommands(config_set, config_get))]
pub struct settings;
```

`!config set lang de` and `!cfg put lang de` both run `config_set`.
Every subcommand needs `prefix` (or `prefix_only`) itself, or the client
does not build; nested groups follow the same rule. Subcommand names
and aliases are matched like command names (case-insensitively when the
config says so). `!config` alone or with an unknown word is answered
with the subcommands to choose from. The group's checks, permissions,
middleware and error handler apply to every subcommand, as for slash
uses. `prefix_only` on a group keeps the whole group off Discord.

## Re-running edited commands

With edit tracking on, a user who fixes a command message gets the
answer fixed too: the command runs again and edits the bot's earlier
answer instead of posting a second one.

```rust
use std::time::Duration;
use rda::interaction::prefix::{EditTracking, PrefixConfig};

let config = PrefixConfig::new()
    .prefix("!")
    .edit_tracking(EditTracking::new(Duration::from_secs(5 * 60)).track_deletion());
```

- Only edits within the window (here five minutes after sending) count,
  and only when the text changed; Discord also sends edits for link
  previews and pins, which run nothing.
- Every message starting with a trigger is remembered, so turning
  `!rol 6` into `!roll 6` works. Memory is bounded by the window and by
  `capacity` (1000 by default).
- The re-run's first message replaces the earlier answer completely
  (text, embeds, components, files). A poll cannot be added by an edit,
  so such an answer is posted new, as is one whose predecessor was
  deleted.
- `track_deletion` deletes the answer when the invocation is deleted
  within the window.
- The re-run passes the same checks, cooldowns and middleware as any
  use; a cooldown can therefore refuse it.

## A help command for messages

`rda::builtins::prefix_help()` adds `!help`, which lists the prefix
commands and subcommands with their descriptions (20 per page, `!help 2`
for the next) and explains one in detail with `!help config set`:
description, usage (`!config set <key> <value>`), aliases and options.

The usage line shows each parameter as it is typed:

| Parameter | Usage |
|---|---|
| required | `<name>` |
| optional (`Option<T>`, a default) | `[name]` |
| `#[option(rest)]` | `<name...>` (or `[name...]` when optional) |
| `#[option(greedy)]` | `<name...>` |
| `#[option(flag)]` | `[--name]`, or `[--name <value>]` |
| `CodeBlock`, `KeyValueArgs` | `<code (code block)>`, `<fields (key=value ...)>` |

`#[command(prefix)]` records this in the command's `PrefixSpec::args`.
A command written by hand can list its parameters with
`PrefixSpec::args([PrefixArg::new("user", PrefixArgKind::One), ..])`;
without them the help falls back to the slash options. A `FromArg` type
of your own can set `USAGE_HINT` to get a hint like `CodeBlock`'s.

```rust
# let token: Token = any();
use rda::builtins::{help, prefix_help};

Client::builder(token)
    .prefix(PrefixConfig::new().prefix("!"))
    .commands((help(), prefix_help().aliases(["commands"])))
```

It is prefix-only, so it sits next to the slash `/help` without a name
clash. Commands are shown with the prefix the user typed. Hidden
commands are left out, owner-only commands are shown to the owners
only, as in `/help`. Its texts are English, or your default locale's
translations of the `rda-help-*` keys (German is built in).

## Triggers

`PrefixConfig` decides what starts a command:

| Method | Meaning |
|---|---|
| `.prefix("!")`, `.prefixes(["!", "?"])` | Static prefixes. The longest match wins, so `!` and `!!` can coexist |
| `.dynamic(\|message\| ..)` | A function returning more `Prefixes` per message, read from memory. It runs for every message |
| `.guild_config(\|settings: &T\| ..)` | Prefixes from each server's `GuildConfig<T>` settings (needs a store); DMs use the others |
| `.dynamic_async(\|message, ctx\| async { .. })` | An async function returning more `Prefixes`, for prefixes kept elsewhere (a database) |
| `.lookup_timeout(duration)` | How long the two above may take per message (two seconds by default) |
| `.mention(true)` | Mentioning the bot first (`@YourBot roll`). On by default |
| `.case_insensitive(true)` | Whether command names ignore case. On by default |

Without `.prefix(..)` on the builder, prefix commands still answer a
mention of the bot. Discord sends the text of messages that mention the
bot, and of DMs, **even without the Message Content intent**, so the
mention trigger is the one that always works. When you set prefixes but
not the intent, the client logs a warning at start-up.

Messages from bots (your own bot included), webhooks and system messages
never invoke a command.

### A prefix per server

Keep the prefix in the server's settings and let the config read it:

```rust
use rda::config::{ConfigSection, GuildConfig};
use rda::interaction::prefix::Prefixes;

#[derive(Clone, Default, serde::Serialize, serde::Deserialize)]
struct PrefixSettings {
    prefix: Option<String>,
}

impl ConfigSection for PrefixSettings {
    const NAME: &'static str = "prefix";
}

/// Sets this server's prefix
#[command(prefix, guild_only, default_permissions = MANAGE_GUILD)]
async fn setprefix(ctx: Ctx, mut stored: GuildConfig<PrefixSettings>, prefix: String) -> Result {
    stored.update(|stored| stored.prefix = Some(prefix.clone())).await?;
    ctx.reply(format!("The prefix is now `{prefix}`.")).await?;
    Ok(())
}

let config = PrefixConfig::new().guild_config(|stored: &PrefixSettings| {
    Prefixes::from(stored.prefix.as_deref().unwrap_or("!"))
});
```

The settings are read for each message in a server, from the store's
cache, so most messages cost no request; a change through
`GuildConfig::update` applies to the next message. With prefixes kept
somewhere else, `dynamic_async` runs your own async function instead;
cache what it reads yourself, since it runs for every message. Either
lookup gets two seconds (`lookup_timeout`): one that fails or takes
longer is logged and the message is matched against the static prefixes
and the mention only, so `@YourBot` keeps working when the store is
down.

## Options from text

The options of a hybrid command are read from the message text, in order,
with RDA's argument reader (`rda_model::utils::args`):

- Words are separated by spaces; quotes group them: `!tag "release notes"`.
- `Option<T>` options may be left out; when the next word does not parse
  as `T`, it is left for the next option.
- `#[option(rest)]` on the last option takes the rest of the text as typed:

  ```rust
  /// Repeats a text
  #[command(prefix)]
  async fn echo(ctx: Ctx, times: u8, #[option(rest)] text: String) -> Result {
      ctx.reply(text.repeat(usize::from(times))).await?;
      Ok(())
  }
  ```

- `#[option(greedy)]` on a `Vec<T>` takes as many arguments as parse as
  `T` (at least one), and leaves the first one that does not for the
  next option: `!tag @alex @sam release notes`. `T` is any type a prefix
  option can be, `Member` and `Role` included. Discord has no list
  options, so the command must be `prefix_only` (a hybrid command gets a
  compile error; take a `String` and split it there).
- `#[option(flag)]` on a `bool` is `true` when the text has `--name`
  (the option's name, any case) anywhere, and `false` otherwise; the flag
  is taken out before the other options are read. `—name` counts too,
  since phone keyboards turn `--` into an em dash, and a quoted
  `"--name"` is plain text. In the slash form a flag is an optional
  boolean option.
- `#[option(flag)]` on any other type takes a value: with
  `#[option(flag)] days: Option<u8>`, both `!warnings --days 7` and
  `!warnings --days=7` give `Some(7)`. Quotes group words, as in
  `--kind "two words"`. In the slash form it is an ordinary option.

  ```rust
  /// Tags users
  #[command(prefix_only)]
  async fn tag(
      ctx: Ctx,
      #[option(greedy)] users: Vec<Member>,
      #[option(flag)] silent: bool,
      #[option(rest)] note: Option<String>,
  ) -> Result {
      // `!tag @alex @sam --silent release notes`
      Ok(())
  }
  ```

  `rest`, `greedy` and `flag` exclude each other, and none of them works
  in a `#[derive(Args)]` group. The built-in prefix help shows the
  command above as `!tag <users...> [--silent] [note...]`.
- `CodeBlock` and `KeyValueArgs` (from `rda::interaction::prefix`) read
  text with structure; take them with `#[option(rest)]` so they get all
  of it. A `CodeBlock` must be a code span or fenced block (with its
  language, if named on the first line); `KeyValueArgs` reads
  `color=red title="Release notes"` (values quoted like any argument, a
  repeated key keeps its last value). In the slash form both are string
  options; there a `CodeBlock` also takes plain text as code, since
  backticks are awkward to type in an option.

  ```rust
  use rda::interaction::prefix::KeyValueArgs;

  /// Creates an embed
  #[command(prefix)]
  async fn embed(ctx: Ctx, #[option(rest)] fields: KeyValueArgs) -> Result {
      let title = fields.get("title").unwrap_or("Untitled");
      ctx.reply(format!("{title} ({} fields)", fields.len())).await?;
      Ok(())
  }
  ```

- `min`, `max`, `min_length` and `max_length` are checked by the framework
  for messages, as Discord checks them for slash commands.
- Text that does not fit gets a reply explaining what is wrong, such as
  "Argument 1: expected an integer, got `abc`."

Option types must work both ways: strings, integers, `f64`, `bool`,
`Duration`, `UserId`, `ChannelId` and `RoleId` (a mention or an ID),
and `MessageLink`: a link such as
`https://discord.com/channels/<server>/<channel>/<message>` (also from
the `canary.` and `ptb.` clients, with `@me` for DMs, or wrapped in
`<..>`), read as its three IDs.

`User`, `Member` and `Role` (and `Option` of them) work too, with
the `cache` feature (on by default). From a message they are looked up
in this order:

1. A mention (`<@id>`, `<@!id>`, `<@&id>` for roles) or a raw ID: the
   object is fetched (the invoking user and member come from the
   message; roles from the cache, else from Discord). An ID that names
   nothing is an error.
2. Otherwise a name, compared without case: for users and members their
   username, display name or server nickname, found with Discord's
   member search (one request per lookup, so mentions are cheaper); for
   roles the role name, from the cache or else from Discord. Only exact
   names count: `ale` does not find `alex`. A name several members or
   roles share is refused with "use a mention or an ID".

`Member` and `Role` need a server: in a DM a required one answers
"This only works in a server.", an optional one reads as `None`. In a DM
a `User` name matches only the author. An optional parameter whose name
matches nothing reads as `None` and leaves the word for the next option,
like other optional options.

Channels work the same way: `ResolvedChannel` (any channel or thread),
`TextChannel`, `VoiceChannel`, `Thread` and `ForumChannel` (and
`Option` of them). A mention (`<#id>`) or an ID is looked up in the
cache, else fetched from Discord; a name (with or without `#`, compared
without case) is searched among the server's cached channels and
threads, or its channels from Discord when the cache does not have the
server. Only channels of the server the command was used in count, and
channels the cache knows the user cannot see count as missing, as in the
slash command's channel picker. A channel of the wrong type is refused
("<#id> is not a voice channel"); a name is matched against the
channels of the right type only.

A `Message` parameter (and `Option<Message>`) takes a message link
(**Copy Message Link**), `channel-message` (the client's
**Copy ID** with Shift held) or a message ID in the channel the command
was used in, and fetches the message from Discord. The message must be in
the same server (or DM); one in another channel needs a channel the user
can read (View Channel and Read Message History, from the cache; when
the cache cannot tell, the command asks for a message from the current
channel). When the bot lacks access the user is told which permissions
it needs there; an unknown message is "there is no message with the ID
`..` in <#channel>". In the slash form a `Message` is a string option
read the same way.

`Attachment` and `#[derive(Args)]` groups don't compile in a `prefix`
command. Extractors must implement `HybridExtract` (`State<T>`,
`Http`, the cache and `GuildConfig<T>` do); an interaction-only extractor such as
`Target<User>` is a compile error, and the first parameter must be `Ctx`.

## Answering

Check where a use came from with `ctx.origin()`:

```rust
# let ctx: Ctx = any();
match ctx.origin() {
    Origin::Interaction(_) => { /* a slash command */ }
    Origin::Message(message) => { /* message.content, message.author, .. */ }
    _ => {}
}
```

`ctx.interaction()` is an `Option`: `Some` for a slash use, `None` for a
message. Most handlers never need it: `ctx.user_id()`, `ctx.guild_id()`,
`ctx.channel_id()`, `ctx.command_name()` and the answers below work for
both. A slash-only helper that does need the interaction can turn the
`None` into the user error "This only works with the slash command.":

```rust
# let ctx: Ctx = any();
let interaction = ctx.interaction().ok_or_else(Error::needs_interaction)?;
```

`ctx.prefix()` is the prefix the user typed (`"!"`, or the bot's mention
followed by a space), `None` for a slash use. `ctx.invocation()` is the
whole invocation as typed, without the options: `"!cfg put"` when an
alias was used, `"/config set"` for the slash command. Use it in usage
messages, so they show the form the user knows:

```rust
# let ctx: Ctx = any();
ctx.reply(format!("Usage: `{} <key> <value>`", ctx.invocation())).await?;
```

For a message, the answers become channel messages:

| Call | From a message |
|---|---|
| `ctx.reply(..)` | A reply to the invoking message (without pinging its author) |
| `ctx.followup(..)` | A plain message in the channel |
| `ctx.defer()` | The typing indicator (up to 10 seconds, or until the bot sends a message) |
| `handle.edit(..)` / `handle.delete()` on the `ReplyHandle` an answer returns | Edits or deletes the channel message, with the same code as for a slash command |
| `.ephemeral()` / `#[command(ephemeral)]` | Follows `PrefixConfig::ephemeral`: `EphemeralFallback::Error` (the default) refuses with "This only works with the slash command.", `Dm` sends it as a DM, `Public` posts it normally |
| Views (`ctx.reply_view`, `ctx.open_view`), persistent Views, `ctx.wait_for_component`, `ctx.collect_components`, `handle.wait_for_click()` | Work as for a slash command: a click on the bot's message is an interaction, answered by the View, the wait or the `#[component]` handler. Owner and `only_invoker` checks use the message's author |
| `ctx.paginate(..)`, `ctx.confirm(..)` | Work as for a slash command (see the note on time limits below); `confirm(..).in_place()` fails with `ErrorKind::NeedsInteraction`, there is no click to update |
| `ctx.show_modal(..)`, `ctx.modal::<M>()`, Activities | Fail with `ErrorKind::NeedsInteraction`: Discord opens a modal or an Activity only as the answer to an interaction. Put a button on the reply and open the modal from its click (`click.modal::<M>()`), which is one |

A prefix use passes the same middleware and error handlers as a slash
use of the command: the global ones, its plugin's (including the
per-server switch of `App::toggleable`) and the command's own. Command
middleware therefore also see prefix uses; read them with methods that
work for both (`ctx.command_name()`, `ctx.user_id()`,
`ctx.channel_id()`, `ctx.guild_id()`); `ctx.interaction()` is `None` for
a message. In an error handler, `ErrorCtx::message()` gives the invoking
message and `ErrorCtx::reply` answers either kind of use.

Errors no handler takes are answered as a reply to the invoking
message: `❌` and the message for user errors, the generic text with a
reference for internal ones.

### Commands that take a while

`ctx.defer()` shows the typing indicator once, for up to ten seconds.
For longer work, keep it on with a guard: `ctx.typing_guard()` sends the
indicator again every eight seconds until the guard is dropped (or the
bot shuts down). `#[command(typing)]` does this for the whole run of a
prefix command, from the moment its options are read:

```rust
# async fn build_report() -> Result<String> { Ok(String::new()) }
/// Builds the monthly report
#[command(prefix, typing)]
async fn report(ctx: Ctx) -> Result {
    let text = build_report().await?; // the indicator is on meanwhile
    ctx.reply(text).await?;
    Ok(())
}
```

Outside a command, `channel.typing_guard(&ctx)?` (from the prelude's
`TypingExt`) does the same in any channel with any context. Discord
stops showing the indicator when the bot sends a message, and some
clients keep it a few seconds after the guard is dropped.

A prefix command runs like an event handler: in its channel's turn and
with the event handler time limit (60 seconds by default). Spawn work that
takes longer.

This matters for answers with components. A wait for a click, a View's
own clicks aside, runs inside the handler: while it waits, later
messages in the same channel wait too, and `paginate` and `confirm` stop
taking clicks a few seconds before the 60 seconds are up (they then
remove or disable their buttons). A View opened with `ctx.reply_view`
does not wait in the handler, so it is not limited this way: its clicks
are handled for five minutes after the last one. For a long wait, run it
in a task:

```rust
/// Asks before wiping
#[command(prefix)]
async fn wipe(ctx: Ctx) -> Result {
    let task = ctx.clone();
    let _ = ctx.spawn(async move {
        if let Ok(true) = task.confirm("Wipe every note?").await {
            let _ = task.followup("Wiped.").await;
        }
    });
    Ok(())
}
```

## Permissions and checks

Discord enforces a slash command's settings itself; for messages RDA
enforces them:

- `guild_only` (or `contexts` without `bot_dm`) refuses DMs, and
  `contexts` without `guild` refuses server channels ("This only works
  in DMs."). A message in a DM with the bot is the `bot_dm` context;
  `private_channel` alone does not allow it.
- `default_permissions` is required like `user_permissions`
  (`admins_only` means Administrator).
- `user_permissions` are computed from the roles in the message and the
  roles and channel overwrites in the **cache**. When the cache cannot
  tell (the server is still loading, or the cache is off), the use is
  refused with "This is temporarily unavailable." Authority is never
  assumed.
- `bot_permissions` are checked against the cache when it knows them;
  otherwise the request goes to Discord, which refuses what the bot may
  not do.
- `owners_only`, `check`, `cooldown` and `concurrency` work as for slash
  commands. The role checks `requires_role` and `any_role` read the
  roles of the message's member; in DMs they refuse with "This only
  works in a server.".
- `nsfw` and `requires_sku` commands are refused from messages: only an
  interaction tells reliably whether a channel is age-restricted for the
  user and what they are entitled to.

Middleware and error handlers run for prefix uses as for slash uses; see
[Answering](#answering).

### Server command permissions (Integrations)

> **Read this if servers restrict your commands.** Server admins can
> allow or deny each command for users, roles and channels under
> *Server Settings > Integrations*. Discord applies these overwrites to
> the slash command only; a message reaches your bot regardless.

RDA reads a server's overwrites (one request, kept for a minute and
refreshed when Discord reports a change) and **refuses** a prefix use
with "This only works with the slash command." when any overwrite of
the command, or of the whole bot, **denies** the user, one of their
roles, `@everyone`, the channel, a thread's parent channel or all
channels. Members with Administrator pass, as on Discord. When the
overwrites cannot be read, uses in that server are refused as
temporarily unavailable.

Discord does not document how it weighs overwrites against each other,
so RDA does not imitate it: **allow overwrites grant nothing from
messages**. With "`@everyone` denied, Moderators allowed", moderators
must use the slash command too, where Discord decides exactly. Without
any deny overwrite nothing changes.

To ignore the overwrites for messages, for a bot whose servers do not
use them or that guards its prefix commands with `user_permissions` and
checks, turn the check off:

```rust
PrefixConfig::new().prefix("!").command_permissions(false)
```

Then a member an admin barred from a command can still run it from a
message.

## Limits

- Only top-level commands can be hybrid; groups and subcommands are
  slash-only.
- Edited messages do not re-run commands.

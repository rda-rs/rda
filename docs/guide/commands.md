# Commands

Application commands are what users type after `/`, or pick from the
**Apps** menu of a user or message. In RDA a command is an `async fn` with
the `#[command]` attribute. Its options, limits and names are checked when
your bot compiles, and the client checks the whole set again before it
syncs them to Discord, so a mistake shows up on your machine instead of
as a rejected request.

All examples below assume `use rda::prelude::*;`.

## A command

```rust
/// Checks that the bot is alive
#[command]
async fn ping(ctx: Ctx) -> Result {
    ctx.reply("Pong!").await?;
    Ok(())
}
```

- The function name is the command name (`/ping`); change it with
  `#[command(name = "...")]`. Names are 1-32 lowercase letters, digits,
  `-` or `_`.
- The first paragraph of the doc comment is the description, or set it
  with `desc = "..."`.
- The first parameter is the context, `Ctx`. It knows who used the
  command and where (`ctx.user_id()`, `ctx.guild_id()`,
  `ctx.channel_id()`) and answers the interaction.
- The return type is `rda::Result`. Returning an error answers the user
  for you; see [Errors](#errors).

Register commands on the client, one or a tuple of several:

```rust
# /// Replies with Pong!
# #[command]
# async fn ping(ctx: Ctx) -> Result { Ok(()) }
# /// Rolls a die
# #[command]
# async fn roll(ctx: Ctx) -> Result { Ok(()) }
# /// Greets you
# #[command]
# async fn greet(ctx: Ctx) -> Result { Ok(()) }
Client::from_env()?
    .commands((ping, roll, greet))
```

The function also becomes a unit struct of the same name, so no variable
or parameter in that module may be called like a command (`ping`, `roll`,
...). The compiler reports such a clash as a type mismatch.

## Answering

| Call | What it does |
|---|---|
| `ctx.reply(..)` | The answer. After a defer it fills in the "thinking..." placeholder; after an answer it sends a followup. |
| `ctx.followup(..)` | An additional message after the first answer. |
| `ctx.defer()` / `ctx.defer_ephemeral()` | Shows "thinking..." before slow work. |
| `ctx.show_modal(..)` | Opens a form; must be the first answer. See [Components and modals](components-and-modals.md). |

`reply` and `followup` take a string or a whole `Reply`, and options can
be chained before the `.await`. These two send the same message:

```rust
# let ctx: Ctx = any();
ctx.reply("Only you can see this.").ephemeral().await?;

ctx.reply(Reply::new().content("Only you can see this.").ephemeral())
    .await?;
```

Awaiting an answer gives a `ReplyHandle` to the sent message. It works
the same for a slash command and a prefix command, for the first answer
and for a followup, so editing or deleting a reply needs one code path:

```rust
/// Counts down
#[command]
async fn countdown(ctx: Ctx) -> Result {
    let handle = ctx.reply("3...").await?;
    handle.edit("2...").await?;
    handle.edit("Lift-off!").await?;
    let message = handle.message().await?; // the `Message`, fetched if needed
    ctx.reply(format!("That was message {}.", message.id)).await?;
    Ok(())
}
```

| On a `ReplyHandle` | What it does |
|---|---|
| `.edit(..)` | Changes the message; only what you set changes. |
| `.delete()` | Deletes the message. |
| `.message()` | The `Message`; fetched from Discord when it was not returned. |
| `.followup(..)` | Sends another message after it. |
| `.wait_for_click()` | Waits for the next click on the message's buttons or menus (gateway bots). |
| `.clicks()` | Collects clicks on the message until a limit: `.max(n)`, `.timeout(..)`, `.idle(..)`. |

Interaction replies are reached with the interaction token, which works
for 15 minutes. After that a public reply is changed with the bot token;
an ephemeral reply can no longer be changed, and the call fails with an
error that says so.

Discord wants a first answer within three seconds. You rarely need to
defer by hand: a command that has not answered after 2.5 seconds is
deferred automatically, and your later `reply` fills in the placeholder.
Control this per command with `defer = off | auto | ephemeral`. The key
`ephemeral` makes every answer of the command visible only to the user.

```rust
/// Builds a long report
#[command(defer = ephemeral, cooldown = per_guild(mins(1)).uses(3), concurrency = per_guild(1))]
async fn report(ctx: Ctx) -> Result {
    ctx.defer_ephemeral().await?;
    ctx.reply("Report ready.").await?;
    ctx.followup("One more thing.").await?;
    Ok(())
}
```

Messages sent through RDA ping nobody unless you allow it, so a mention
such as `<@id>` in a reply shows the name without a notification.

## Options

Every parameter after the context is an option. Its Rust type decides the
option type, and `Option<T>` makes it optional:

| Rust type | Discord option |
|---|---|
| `String` | Text |
| `i64`, `i32`, `u8`, ... | Integer (narrow types are limited to their range) |
| `f64` | Number |
| `bool` | True/false |
| `User` | A user picker, read as the user |
| `Member` | A user picker, read as the user and their server membership |
| `Role` | A role picker, read as the role |
| `ResolvedChannel` | A channel picker, read as the channel |
| `TextChannel`, `VoiceChannel`, `Thread`, `ForumChannel` | A channel picker offering only that kind |
| `Mentionable` | A user or role picker, read as a member, user or role |
| `Attachment` | A file upload, read as the file's name, size, type and URL |
| `UserId`, `ChannelId`, `RoleId` | A user, channel or role picker, read as the ID |
| `rda::model::id::GenericId` | A user or role (mentionable), read as the ID |
| `rda::model::id::AttachmentId` | A file upload, read as the ID |
| `Duration` | Text such as `10m`, `2h` or `1h30m`, read as a `std::time::Duration` |
| `MessageLink` (`rda::model::utils::args`) | Text holding a message link ("Copy Message Link"), read as the server, channel and message IDs |
| a `#[derive(Choice)]` enum | A fixed list of choices |

`Member` (also in the prelude) and the channel types live in
`rda::interaction::resolved`,
`User` in `rda::model::user`, `Role` (also in the prelude; the short name of `GuildRole`) in `rda::model::guild` and
`Attachment` in `rda::model::message`. Discord sends the users, members,
roles, channels and files an option names together with the command, so
reading them makes no request and needs no cache.

A `Member` exists only in a server. Used outside one, a required `Member`
answers the user "This only works in a server." and the handler does not
run; an `Option<Member>` is `None`, so the command can fall back to a
`User`. A user who is not a member of the server is treated the same way
(with its own message).

```rust
use rda::interaction::resolved::TextChannel;

/// Announces a member in a channel
#[command(guild_only)]
async fn welcome(
    ctx: Ctx,
    #[option(desc = "Who to welcome")] member: Member,
    #[option(desc = "Where to post")] channel: TextChannel,
) -> Result {
    ctx.reply(format!("Welcome {} in #{}!", member.display_name(), channel.name))
        .await?;
    Ok(())
}
```

Describe and limit an option with `#[option(..)]`:

```rust
/// Rolls dice
#[command]
async fn roll(
    ctx: Ctx,
    #[option(desc = "How many sides (default 6)", min = 2, max = 100, default = 6)] sides: i64,
    #[option(desc = "How many dice (default 1)", min = 1, max = 10, default = 1)] count: u8,
) -> Result {
    ctx.reply(format!("Rolling {count}d{sides}...")).await?;
    Ok(())
}
```

Keys: `name`, `desc`, `min`, `max` (numbers), `min_length`, `max_length`
(text), `channel_types` (channels), `types` (files), `default`, and
`autocomplete` (see below). Discord enforces the limits in its client, so
the handler only sees valid values. Required options must come before
optional ones; the macro tells you if they do not.

`default = <expr>` makes an option optional while the parameter keeps its
plain type: when the user leaves the option out, the handler gets the
expression's value instead of `None`. Write the type itself (`sides: i64`,
not `Option<i64>`); a string literal works for `String`
(`default = "en"`), and any other expression of the parameter's type is
fine too (`default = Unit::Celsius`, `default = MAX_SIDES`). The
expression is evaluated each time the option is missing. Discord never
sees the default, so mention it in the description if users should know
it. Defaults work the same in `#[derive(Args)]` fields and for prefix
commands, where a missing word takes the default.

`channel_types = [text, announcement]` limits the channels a
`ResolvedChannel` or `ChannelId` option offers. The names are Discord's
channel types in lowercase without `GUILD_`: `text`, `dm`, `voice`,
`group_dm`, `category`, `announcement`, `announcement_thread`,
`public_thread`, `private_thread`, `stage_voice`, `directory`, `forum`,
`media`. `TextChannel` (text and announcement), `VoiceChannel` (voice and
stage), `Thread` (all threads) and `ForumChannel` (forum and media) set it
for you.

`types = ["image", ".zip"]` limits the files an `Attachment` option
accepts: the groups `image`, `video` and `audio`, or extensions starting
with a dot, at most 10. Discord filters the file picker, but only by file
name and only in clients that support it, so RDA checks the file again
and answers the user "`file` must be an image or a .zip file." when it
does not match. Still check the file's contents before trusting them.

```rust
use rda::model::message::Attachment;

/// Sets the server banner
#[command(guild_only)]
async fn banner(
    ctx: Ctx,
    #[option(desc = "The new banner", types = ["image"])] image: Attachment,
) -> Result {
    ctx.reply(format!("Got {} ({} bytes).", image.filename, image.size))
        .await?;
    Ok(())
}
```

### Durations

Discord has no duration option, so a `Duration` parameter is a text
option that RDA parses: whole numbers, each followed by a unit (`s`, `m`,
`h`, `d`, `w`, or the words `seconds`, `minutes`, `hours`, `days`,
`weeks`), such as `30s`, `10m`, `1h30m`, `1 day` or `2w`. A bare number is
refused, since `10` could mean seconds or minutes. Text that does not
parse answers the user "`length` is not a duration such as `10m`, `2h` or
`1h30m`." (in German for German users; the key `rda-invalid-duration`
translates it) and the handler does not run. A prefix command reads the
same syntax.

```rust
/// Starts a slow mode
#[command(guild_only)]
async fn slowmode(
    ctx: Ctx,
    #[option(desc = "Time between messages, such as 30s or 5m")] interval: Duration,
) -> Result {
    // Discord allows up to 6 hours.
    rda::ensure!(interval <= hours(6), "At most 6 hours, please.");
    ctx.reply(format!("Slow mode: {} seconds.", interval.as_secs()))
        .await?;
    Ok(())
}
```

`0s` is a valid duration; check the range the command allows in the
handler, as above.

### Choices

A fieldless enum with `#[derive(Choice)]` is an option with one choice per
variant. The user sees the variant name (or `#[choice(name = "..")]`);
Discord sends back a stable value, the variant name in snake_case (or
`#[choice(value = "..")]`), so reordering variants is safe.

```rust
#[derive(Choice, Clone, Copy, Debug)]
enum Tone {
    Friendly,
    Formal,
    #[choice(name = "Like a pirate")]
    Pirate,
}

/// Greets someone
#[command(guild_only)]
async fn greet(
    ctx: Ctx,
    #[option(desc = "Who to greet")] user: UserId,
    #[option(desc = "How to greet them")] tone: Tone,
) -> Result {
    let text = match tone {
        Tone::Friendly => format!("Hi {}!", user.mention()),
        Tone::Formal => format!("Good day, {}.", user.mention()),
        Tone::Pirate => format!("Ahoy, {}!", user.mention()),
    };
    ctx.reply(text).await?;
    Ok(())
}
```

`tone.choice_name()` gives the name shown for a value. An enum can have at
most 25 variants; use autocomplete for longer lists.

### Option groups

Options used by several commands can live in a struct with
`#[derive(Args)]`. Its fields are flattened into the command; each field's
doc comment is its description:

```rust
#[derive(Args)]
struct Target {
    /// The channel to look at
    channel: ChannelId,
    /// A role to mention in the answer
    role: Option<RoleId>,
}

/// Points at a channel
#[command(guild_only)]
async fn point(ctx: Ctx, target: Target) -> Result {
    ctx.reply(format!("Look over there: <#{}>", target.channel)).await?;
    Ok(())
}
```

## Shared state

Give every handler access to a value (a database pool, a configuration,
counters) with `.state(value)` on the client, and take it as a
`State<T>` parameter. State parameters are not options:

```rust
# use std::sync::atomic::{AtomicU64, Ordering};
#[derive(Default)]
struct Stats {
    polls: AtomicU64,
}

/// Starts a poll
#[command]
async fn poll(ctx: Ctx, State(stats): State<Stats>) -> Result {
    let number = stats.polls.fetch_add(1, Ordering::Relaxed) + 1;
    ctx.reply(format!("Poll #{number}")).await?;
    Ok(())
}

// Client::from_env()?.commands(poll).state(Stats::default())
```

For a value per server, take `GuildState<T>` instead: each guild gets its
own `T`, made with `T::default()` on first use, and no `.state(..)` call
is needed. It lives in memory (gone after a restart; use `GuildConfig`
for saved settings) and is the user error "This only works in a server."
in DMs, so take `Option<GuildState<T>>` for commands that run there too:

```rust
# use std::sync::atomic::{AtomicU64, Ordering};
# #[derive(Default)]
# struct Stats { polls: AtomicU64 }
/// Starts a poll, numbered per server
#[command]
async fn poll(ctx: Ctx, GuildState(stats): GuildState<Stats>) -> Result {
    let number = stats.polls.fetch_add(1, Ordering::Relaxed) + 1;
    ctx.reply(format!("Poll #{number} in this server")).await?;
    Ok(())
}
```

Handlers can also take `Arc<Cache>` (the in-memory cache) and `Http` (the
REST client) the same way.

## Helpers for any context

Each handler kind has its own context type (`Ctx`, `ComponentCtx`,
`ModalCtx`, `EventCtx`, `TaskCtx`, ...). To write a helper once for
several of them, take one of the context traits from the prelude:

- `Context`, on every context: `http()` (the REST client, which every
  context has) and `state::<T>()`.
- `InteractionContext`, on `Ctx`, `ComponentCtx` and `ModalCtx`:
  `user_id()`, `user()`, `member()`, `guild_id()`, `channel_id()`,
  `locale()`, `reply(..)`, `followup(..)` and `defer()`.
- `CanOpenModal`, on `Ctx` and `ComponentCtx`: `modal::<M>()` and
  `show_modal(..)`. A modal submission cannot answer with another modal.

```rust
# struct Db;
# impl Db { async fn greeting(&self, user: UserId) -> Result<String> { Ok(String::new()) } }
/// Answers from a command, a button or a modal alike.
async fn greet(ctx: &impl InteractionContext) -> Result {
    let db = ctx.state::<Db>()?;
    ctx.reply(db.greeting(ctx.user_id()).await?).ephemeral().await?;
    Ok(())
}
```

## Groups and subcommands

A group is a unit struct with `#[group]` that lists its subcommands. Only
the group is registered:

```rust
/// Stores, shows and removes tags
#[group(subcommands(tag_add, tag_show), guild_only)]
pub struct tag;

/// Adds a tag
#[command(name = "add")]
async fn tag_add(ctx: Ctx, #[option(desc = "The tag's name")] name: String) -> Result {
    ctx.reply(format!("Added `{name}`.")).await?;
    Ok(())
}

/// Shows a tag
#[command(name = "show")]
async fn tag_show(ctx: Ctx, #[option(desc = "The tag's name")] name: String) -> Result {
    ctx.reply(format!("This is `{name}`.")).await?;
    Ok(())
}

// Client::from_env()?.commands(tag)  ->  /tag add, /tag show
```

Groups can nest one level (`/tag config reset`: a `#[group(name =
"config", ..)]` inside the top group), which is as deep as Discord allows.
Settings that only a top-level command can have (`guild_only`, `nsfw`,
`default_permissions`, `contexts` and `install`) go on the top group: a
subcommand or nested group that sets one does not compile, and a
`GroupBuilder` subcommand with one makes `build()` of the client fail.
Checks, cooldowns, `defer` and `ephemeral` on a group apply to all its
subcommands. See the
[`groups_tags`](../../examples/examples/groups_tags.rs) example.

## Where a command shows up and who sees it

| Key | Effect |
|---|---|
| `guild_only` | Only in servers, not in DMs |
| `contexts = [guild, bot_dm, private_channel]` | Where it can be used |
| `install = [guild, user]` | Which installations show it (server or user-installed app) |
| `default_permissions = BAN_MEMBERS \| KICK_MEMBERS` | Who sees it by default; server admins can change this |
| `permissions = BAN_MEMBERS` | `default_permissions`, `user_permissions` and `bot_permissions` at once (see [Required permissions](#required-permissions)) |
| `admins_only` | Only administrators by default |
| `nsfw` | Only in age-restricted channels |

`contexts` and `install` apply to global commands only; commands synced to
a guild (such as the development guild of a debug build) are sent without
them. Without `install`, a new command gets the installation types the
application is configured for, and the sync leaves those of a registered
command as they are; write `install = [..]` to change them.

```rust
/// Bans a member
#[command(guild_only, default_permissions = BAN_MEMBERS)]
async fn ban(ctx: Ctx, #[option(desc = "Who to ban")] member: UserId) -> Result {
    rda::ensure!(member != ctx.user_id(), "You cannot ban yourself.");
    ctx.reply(format!("Would ban {}.", member.mention())).await?;
    Ok(())
}
```

`default_permissions` hides the command; it is not a security check on its
own, because server admins can override it. Use `user_permissions` when it
matters (see below).

### Required permissions

`user_permissions` and `bot_permissions` are checked every time the
command is used, before its checks, cooldown and concurrency limit:

```rust
/// Bans a member
#[command(
    guild_only,
    default_permissions = BAN_MEMBERS,  // who sees it by default
    user_permissions = BAN_MEMBERS,     // who may use it
    bot_permissions = BAN_MEMBERS,      // what the bot needs in the channel
)]
async fn ban(ctx: Ctx, member: UserId) -> Result {
    ctx.reply(format!("Would ban {}.", member.mention())).await?;
    Ok(())
}
```

Most commands need the same permission on all three sides, so
`permissions = ..` sets them together; this is the same command:

```rust
/// Bans a member
#[command(guild_only, permissions = BAN_MEMBERS)]
async fn ban(ctx: Ctx, member: UserId) -> Result {
    ctx.reply(format!("Would ban {}.", member.mention())).await?;
    Ok(())
}
```

A separate key wins over the shorthand for its side, so
`permissions = MANAGE_ROLES, bot_permissions = MANAGE_ROLES | EMBED_LINKS`
asks more of the bot only. Like `default_permissions`, `permissions` goes
on a top-level command or group, not on a subcommand. The builder
equivalent is `.permissions(Permissions::BAN_MEMBERS)` on `CommandBuilder`
and `GroupBuilder`.

| Key | Checked against | When it fails |
|---|---|---|
| `user_permissions` | the member's permissions in the channel, from the interaction | "You need the Ban Members permission to use this command." |
| `bot_permissions` | the bot's permissions in the channel, from the interaction | "I need the Manage Roles, Pin Messages permissions here to do that." |

- Both come from the interaction itself, so no cache is needed, and
  channel overwrites are already applied.
- Outside a server (DMs, group DMs) there are no server permissions, so
  `user_permissions` is skipped there. Combine it with `guild_only` for
  commands that only make sense in a server.
- A member with Administrator passes every requirement.
- The user is checked first; the handler does not run when either check
  fails. The error is a user error of kind `MissingPermissions`, so an
  `on_error` handler can tell it apart.
- On a `#[group]` the keys apply to every subcommand, and a subcommand's
  own keys add to the group's.
- These requirements are not sent to Discord; they are the framework's own
  checks. The builder has the same: `.user_permissions(..)` and
  `.bot_permissions(..)` on `CommandBuilder` and `GroupBuilder`.

The bot's invite link can ask for exactly what the commands declare:

```rust
# let application_id: rda::model::id::ApplicationId = any();
# /// Bans a member
# #[command]
# async fn ban(ctx: Ctx) -> Result { Ok(()) }
# /// Deletes messages
# #[command]
# async fn purge(ctx: Ctx) -> Result { Ok(()) }
# /// Manages tags
# #[command]
# async fn tag(ctx: Ctx) -> Result { Ok(()) }
use rda_http::oauth::AuthorizationUrl;

let commands = (ban, purge, tag);
let invite = AuthorizationUrl::bot(application_id)
    .permissions(Permissions::from_commands(&commands))
    .build()?;
// ...and register the same set: `.commands(commands)`.
```

`Permissions::from_commands` (in the prelude) is the union of the
commands' `bot_permissions`, subcommands included. Permissions a handler
needs but does not declare are not in it, so declare them.

### Where it was used

Besides the options, every interaction says where it came from and what
the app may do there. `ctx.details()` (or `interaction.details()`) has
them typed:

| Field | What it is |
|---|---|
| `locale`, `guild_locale` | The user's and the server's language (`ctx.locale()`, `ctx.guild_locale()`) |
| `app_permissions` | The bot's permissions in that channel, overwrites applied (`ctx.app_permissions()`) |
| `context` | `Guild`, `BotDm` or `PrivateChannel` |
| `authorizing_integration_owners` | The server install (`guild_id`) and the user install (`user_install`) that authorized it |
| `attachment_size_limit` | The largest file a reply may attach, in bytes |

```rust
/// Pins the last message
#[command(guild_only)]
async fn pin(ctx: Ctx) -> Result {
    let allowed = ctx
        .app_permissions()
        .is_some_and(|granted| granted.contains(Permissions::PIN_MESSAGES));
    rda::ensure!(allowed, "I may not pin messages here.");
    ctx.reply("Pinned.").await?;
    Ok(())
}
```

These fields are read like the options: a field Discord sends in a shape
RDA does not expect is `None` and never stops the command, and it counts
in the worker's `parse_partial` statistic. `interaction.entitlements()`
has the entitlements typed the same way (an unreadable one is
`Parsed::Unparsed`), and the raw `interaction.payload` keeps everything as
sent.

### Owner-only commands

`#[command(owners_only)]` (or `.owners_only()` on a builder) limits a
command to the people who own the bot: the owner of its team in the
Developer Portal and the accepted members with the admin or developer
role (read-only members are not owners), or its owner. The client reads
them when it
starts; `ClientBuilder::owners([..])` sets the list yourself. Everyone
else gets "Only the bot's owners can use this." Hide such commands from
others too, with `default_permissions = ADMINISTRATOR`.

### Premium commands

`#[command(requires_sku = PRO)]` (or `.requires_sku(PRO)`), where `PRO` is
a `SkuId` constant from your app's monetization settings, limits a command
to users (or servers) entitled to that SKU. Discord sends the entitlements
with every interaction, so no request is made. Others get "This is a
premium feature." with a button that opens the purchase screen for the
SKU. `rda::interaction::command::has_entitlement` runs the same check on
any payload, for handlers that offer a premium extra inside a free
command.

## Context menus

A context menu command appears in the **Apps** menu of a user or message.
It takes no options; name it with `user_menu` or `message_menu` (the name
may contain spaces and capitals):

Take the user or message the menu was opened on as a `Target<User>` or
`Target<Message>` parameter; it derefs to the value, and Discord sends it
with the interaction, so no request is made:

```rust
#[command(user_menu = "Account age")]
async fn account_age(ctx: Ctx, target: Target<User>) -> Result {
    ctx.reply(format!("{} joined Discord a while ago.", target.username)).await?;
    Ok(())
}

#[command(message_menu = "Count words")]
async fn count_words(ctx: Ctx, target: Target<Message>) -> Result {
    let words = target.content.split_whitespace().count();
    ctx.reply(format!("That message has {words} words.")).await?;
    Ok(())
}
```

Register them with `.commands(..)` like slash commands. The text of a
message target is included even without the Message Content intent. See
the [`context_menu`](../../examples/examples/context_menu.rs) example.

## Mentioning commands

A command mention (`</roll:123>`) shows as a link that fills in the command
when clicked. It needs the ID Discord gave the command, which the client
learns when it syncs the commands at start-up:

```rust
# let ctx: Ctx = any();
# /// Rolls a die
# #[command]
# async fn roll(ctx: Ctx) -> Result { Ok(()) }
# /// Stores and shows tags
# #[group(subcommands(tag_add))]
# pub struct tag;
# /// Adds a tag
# #[command(name = "add")]
# async fn tag_add(ctx: Ctx) -> Result { Ok(()) }
ctx.reply(format!("Try {}!", ctx.mention_command(roll)?)).await?;
ctx.reply(format!("Add one with {}.", ctx.mention_subcommand(tag, "add")?)).await?;
```

Only slash commands can be mentioned. In a debug build with a development
guild the IDs are those of the guild's commands, so the links work in that
guild. Outside handlers, use `client.command_ids()`.

## Ready-made commands

`rda::builtins` has commands most bots want. Nothing is registered unless
you add them:

```rust
# /// Rolls a die
# #[command]
# async fn roll(ctx: Ctx) -> Result { Ok(()) }
# /// Stores and shows tags
# #[group(subcommands(tag_add))]
# pub struct tag;
# /// Adds a tag
# #[command(name = "add")]
# async fn tag_add(ctx: Ctx) -> Result { Ok(()) }
Client::from_env()?
    .commands((roll, tag, rda::builtins::help(), rda::builtins::ping()))
    .run()
    .await?;
```

- `/help` lists every slash command and subcommand with its description,
  as clickable mentions, in the user's language where your commands have
  translations. Long lists are split into pages of 20 (`/help page:2`);
  `/help command:tag add` shows one command with its options. The answer
  is ephemeral.
- `/ping` answers "Pong!" and then shows the gateway heartbeat latency of
  the user's shard and the REST round trip of that answer. In HTTP mode it
  shows only the REST round trip.
- `register` and `servers` are for the bot's owners only, as slash
  commands and, with prefixes set up, as prefix commands (`!register
  guild`). `register` syncs the commands globally, to the current server
  (`register guild`), or removes the server's commands (`register
  clear-guild`). `register clear-global confirm` removes every global
  command, in every server; without `confirm` it only explains what it
  would do. `servers` shows how many servers the bot is in and the
  largest ten.

`/help` leaves out commands marked `hidden` (`#[command(hidden)]`,
`#[group(hidden)]`, or `.hidden()` on a builder); `register` and
`servers` are hidden by default, and `.hidden_if(false)` lists them.
Hidden commands are still registered and work for everyone allowed to
use them; hiding only keeps them out of the list. Asked for by name
(`/help command:register`), a hidden command is shown to the bot's
owners and is "no such command" for everyone else.

Commands only the owners may run (`owners_only` on the command or on a
group above it) are shown to the owners only: listed for them, and left
out for everyone else, also when asked for by name. With
`.hidden_if(false)`, `register` and `servers` appear in the owners' list
and stay invisible to everyone else. Your own `Command` implementations
get this from their `permissions()`; a group of your own answers for its
subcommands with `is_owners_only_at`.

Their texts ship in English and German. Your Fluent files can replace
them like RDA's other texts (see [RDA's own texts](#rdas-own-texts)); the
keys are listed in the `rda::builtins` documentation.

## Entry point (Activities)

An app with an [Activity](https://discord.com/developers/docs/activities/overview)
has one entry point command: the command that opens the Activity from the
App Launcher. Mark it with `entry_point`; it takes no options and needs a
description. Its handler usually launches the Activity:

```rust
/// Open the game
#[command(entry_point, name = "Launch")]
async fn launch(ctx: Ctx) -> Result {
    ctx.launch_activity().await?;
    Ok(())
}
```

Discord accepts the entry point command only as a global command, so it is
not synced to a development guild. If your app keeps an entry point command
that the bot does not define, for example the one Discord creates when
Activities are turned on, command sync leaves it in place.

## Translations

With the `i18n` feature, commands and replies can be translated from
[Fluent](https://projectfluent.org) files. Make one folder per Discord
locale, named exactly like Discord's locale tags:

```text
locales/
  en-US/main.ftl
  de/main.ftl
```

```ftl
# locales/de/main.ftl
cmd-roll-name = wuerfeln
cmd-roll-desc = Wirf einen Wuerfel
cmd-roll-opt-sides-desc = Anzahl der Seiten
rolled = { $user } hat eine { $number } geworfen.
```

`rda::i18n!` reads the folder at compile time and generates a `msg`
module: one struct per message, with one field per `$variable`, and
`msg::locales()`, which builds every file into the binary.

```rust,ignore
rda::i18n!("locales");

let client = Client::from_env()?
    .commands(roll)
    .locales(msg::locales()?)
    .build()?;
```

- **Commands** get their translations from keys that follow their shape:
  `cmd-<command>-name` and `-desc`, `cmd-<command>-opt-<option>-name` and
  `-desc`, `cmd-<command>-opt-<option>-choice-<value>` for a choice, and
  `cmd-<command>-<subcommand>-...` inside groups. Context menus and entry
  points have keys of their own, so they never share one with a slash
  command of the same name: `user-cmd-<menu>-name` for a user menu,
  `msg-cmd-<menu>-name` for a message menu and `entry-cmd-<command>-name`
  and `-desc` for an entry point. Names with spaces use `-`
  (`user-cmd-report-user-name` for the `Report user` menu). Missing keys are
  fine; translations set in code win. `build()` checks translated names
  against Discord's rules, so a capital letter in a translated name is
  caught before the bot starts.
- **Replies** use `ctx.t(msg::Key { .. })`. A misspelled key or a missing
  argument does not compile:

  ```rust,ignore
  ctx.reply(ctx.t(msg::Rolled { user: &name, number: 4 })).await?;
  ```

  It picks the user's language, falls back to `es-ES` for `es-419` and
  then to the default locale, and returns the key itself when nothing
  matches, so a gap shows in the reply. `ctx.t_key("rolled", &[..])`
  takes a key known only at run time. `ctx.locale()` is the user's
  language and `ctx.guild_locale()` the server's, for messages everyone in
  a channel reads; both are a `Locale` (`Locale::De`, ...), and
  `Locale::value()` gives the tag (`"de"`).

Every key must exist in the default locale (`en-US`, or
`i18n!("locales", default = "en-GB")`); a key only some translation has is
a compile error. Cargo rebuilds when a file changes; after adding a new
file, touch the source file that calls `i18n!`. To read the folder at
start-up instead, use `Locales::from_dir("locales", "en-US")?` with
`ctx.t_key`.

### RDA's own texts

RDA answers some interactions itself: a cooldown, a missing permission,
"Something went wrong". Each of these texts has a key starting with
`rda-` (the full list is in the `rda::texts` docs). Put
the key in a locale's `.ftl` file and users with that language see your
text. RDA picks the first text it finds in this order:

1. your text in the user's language (or a related one, `es-ES` for
   `es-419`);
2. your text in your default locale;
3. RDA's built-in translation for the user's language (German);
4. the built-in English.

So a text you override in your default locale replaces RDA's built-in
German too, and the bot keeps one voice. Add a `de` text as well if you
want German users to read German.

```ftl
# locales/de/rda.ftl
rda-missing-bot-permissions = Mir fehlt hier die Berechtigung { $permissions }.
rda-something-went-wrong = Etwas ist schiefgelaufen (Referenz { $reference }).
```

### Checking translations in CI

The compiler only checks the default locale. `rda i18n check` (from the
`rda-cli` crate) checks every language and is made for CI:

```sh
rda i18n check                       # reads ./locales, default locale en-US
rda i18n check bot/locales --default en-GB --strict
rda i18n check --format json         # for CI annotations and dashboards
```

It fails (exit code 1) for files that are not valid Fluent (with file and
line), folders that are not Discord locales, a missing default locale
folder, keys defined twice, keys the default locale does not have, and
`$variables` a translation uses that the default text does not (callers
never pass them). Keys missing from a translation are warnings, since the
default text is shown instead; `--strict` makes them errors. Command keys
(`cmd-...`) need not be in the default locale, because the default command
texts are in code. Exit code 2 means a wrong command line or a folder that
cannot be read.

```yaml
# .github/workflows/ci.yml
- run: rda i18n check --strict   # the rda binary of the rda-cli crate
```

`--format json` prints one line: `version` (1), `dir`,
`default_locale`, `strict`, `passed`, a `summary` with `locales`, `files`,
`keys`, `errors` and `warnings`, the same counts per entry of `locales`,
and `findings`, each with `severity` (`error` or `warning`), `code`
(`parse-error`, `unknown-locale`, `missing-default-locale`,
`duplicate-key`, `unknown-key`, `unknown-variable`, `missing-key`),
`locale`, `file` (relative to `dir`), `line`, `key`, `variable` and a
`message`. Fields that do not apply are `null`.

## Autocomplete

For options with too many values for a choice list, suggest values while
the user types. A completer is an `async fn` that gets what was typed so
far and returns up to 25 suggestions (`Vec<&str>`, `Vec<String>`, or
`Vec<(name, value)>` pairs):

```rust
use rda::interaction::autocomplete::filter;

async fn complete_fruit(_ctx: AutocompleteCtx, typed: String) -> Vec<&'static str> {
    filter(["Apple", "Banana", "Cherry", "Grape"], &typed)
}

/// Finds a fruit
#[command]
async fn fruit(
    ctx: Ctx,
    #[option(desc = "Start typing", autocomplete = complete_fruit)] name: String,
) -> Result {
    ctx.reply(format!("You picked {name}.")).await?;
    Ok(())
}
```

- `filter(candidates, &typed)` picks the suggestions from a list: those
  starting with what was typed first, then those containing it, ignoring
  case, at most 25 (Discord's limit). `filter_by(candidates, &typed,
  |item| name)` does the same for pairs or structs, matching the text
  the closure returns.
- The completer can read the other options the user filled in so far with
  `ctx.option::<T>("name")`, typed like the command's parameters: a
  `#[derive(Choice)]` enum, a number, a user, ... They arrive as partial
  values, so an option that is not filled in yet or does not parse yet is
  `None`:

  ```rust
  async fn complete_name(ctx: AutocompleteCtx, typed: String) -> Vec<&'static str> {
  # use rda::interaction::autocomplete::filter;
  # #[derive(Choice)]
  # enum Kind { Fruit, Vegetable }
  # const FRUITS: &[&str] = &["Apple", "Banana"];
  # const VEGETABLES: &[&str] = &["Carrot", "Leek"];
      let list = match ctx.option::<Kind>("kind") {
          Some(Kind::Vegetable) => VEGETABLES,
          _ => FRUITS,
      };
      filter(list.iter().copied(), &typed)
  }
  ```
- It must answer within about 2.5 seconds and cannot be deferred, so keep
  it fast (no slow requests).
- Discord does not force the user to pick a suggestion. Validate the final
  value in the command.

### Who gets suggestions

The command's cheap checks run on autocomplete too, before the completer:
its required permissions (`user_permissions`, `bot_permissions`),
`owners_only`, `requires_sku` and its `check` functions, and those of its
groups. A user who may not run the command gets an empty list, so the
suggestions of an owner-only command do not leak. The user never sees an
error message while typing; the reason is logged at debug level (a check
that fails with an internal error, at warning level). Cooldowns and
concurrency limits do not apply to autocomplete, so typing does not use up
a cooldown.

Since checks run while the user types, keep them fast and do not answer
from them. To skip them for one option, for suggestions that reveal
nothing, add `checks = false`:

```rust
# async fn complete_region(ctx: AutocompleteCtx, typed: String) -> Vec<String> { Vec::new() }
# /// Shows the weather
# #[command]
# async fn weather(
# ctx: Ctx,
#[option(desc = "Region", autocomplete = complete_region, checks = false)]
region: String,
# ) -> Result { Ok(()) }
```

The same key works on `#[derive(Args)]` fields. With the builders, use
`CommandBuilder::autocomplete_unchecked` instead of `autocomplete`.

See the [`autocomplete`](../../examples/examples/autocomplete.rs) example.

## Checks and cooldowns

A check is an `async fn(Ctx) -> Result` that runs before the command. If
it returns a user error, the user sees the message and the command does
not run:

```rust
async fn is_owner(ctx: Ctx) -> Result {
    rda::ensure!(ctx.user_id().get() == 1, "Only the owner can do that.");
    Ok(())
}

/// Owner only
#[command(check = is_owner)]
async fn secret(ctx: Ctx) -> Result {
    ctx.reply("Hi, owner.").await?;
    Ok(())
}
```

`check` can be repeated; `check = all(a, b)` needs every check (and shows
the first rejection), `check = any(a, b)` needs one (and shows the last
rejection, so put the most helpful one last).

### Role checks

`requires_role` and `any_role` are ready-made checks that let only
members with a role use a command:

```rust
const MODERATOR: RoleId = RoleId::new(80351110224678912).unwrap();
const ADMIN: RoleId = RoleId::new(80351110224678913).unwrap();

/// Warns a member
#[command(guild_only, check = requires_role(MODERATOR))]
async fn warn(ctx: Ctx, user: UserId) -> Result { /* .. */ Ok(()) }

/// Kicks a member
#[command(guild_only, check = any_role(MODERATOR, ADMIN))]
async fn kick(ctx: Ctx, user: UserId) -> Result { /* .. */ Ok(()) }
```

- They read the roles Discord sends with the use (the interaction's or
  the message's member), so they work for slash and prefix uses alike
  and need no cache.
- Roles exist only in servers: a use in a DM is refused with "This only
  works in a server.". Add `guild_only` so the slash command is not
  offered in DMs at all.
- Only roles count. An administrator without the role is refused too;
  write `check = any(is_admin, requires_role(MODERATOR))` with your own
  `is_admin` check to let them through.
- A refused member sees "You don't have the role needed to use this."
  (or "... any of the roles ..." for several). The roles are not named,
  so the answer never pings one. The text's key is `rda-missing-role`.
- On a `#[group]` the check covers every subcommand. The builders have
  `.requires_role(role)` and `.any_role([..])`, and a whole plugin or
  scope takes one as middleware: `app.middleware(requires_role(MODERATOR))`
  (import it from `rda::interaction::checks`).

A cooldown limits how often a command can be used. A user on cooldown is
told how long to wait:

```rust
#[command(cooldown = per_user(secs(10)))]           // once per 10 s per user
# /// Daily
# async fn daily(ctx: Ctx) -> Result { Ok(()) }
#[command(cooldown = per_guild(mins(1)).uses(3))]   // 3 uses per minute per server
# /// Stats
# async fn stats(ctx: Ctx) -> Result { Ok(()) }
```

Scopes: `per_user`, `per_member` (per user per server), `per_channel`,
`per_guild` and `global`. On a group, one count covers all its
subcommands.

Cooldowns are counted in the process's memory. A bot of several
processes (shard ranges, HTTP interactions behind a load balancer) counts
a use where it lands, so a user could get one use per process. Add
`.shared()` to count in the client's store instead, shared by every
process:

```rust
#[command(cooldown = per_user(hours(24)).shared())] // once a day, bot-wide
# /// Daily
# async fn daily(ctx: Ctx) -> Result { Ok(()) }
```

A shared cooldown is one store entry per user (or server, channel...)
that expires when the cooldown is over, and costs two or three round
trips to the store per use, timed by the store's clock. It is named
after the command; `.named("daily")` gives it another name, for example
to share one count between two commands. Without a store, or while the
store is unreachable, the use is counted in the process and a warning is
logged.

`concurrency = per_guild(1)` limits how many uses run at the
same time; add `.queue()` to make extra uses wait instead of being
rejected.

## Errors

A handler returns `rda::Result`. There are two kinds of error:

- **User errors** are meant for the user: wrong input, a missing
  permission, an unknown name. Create them with `rda::bail!("..")`,
  `rda::ensure!(condition, "..")` or `.or_user("..")` on an `Option` or
  `Result`. The user sees the message (prefixed with ❌).
- **Internal errors** are everything else, such as a failed request
  (`?` on any RDA call). The user sees a generic message with a short
  reference, and the details stay in your logs.

```rust
# let (tags, name): (std::collections::HashMap<String, String>, String) = any();
let text = tags
    .get(&name)
    .or_user(format!("There is no tag `{name}`."))?;
```

Never put internal details (paths, tokens, SQL) in a user error: it is
shown as is.

To log errors or answer differently, set an error handler on the client:

```rust
use rda::interaction::router::ErrorCtx;

Client::from_env()?
    .on_error(async |ctx: ErrorCtx| {
        if !ctx.error().is_user() {
            eprintln!("command failed: {}", ctx.error());
        }
        ctx.reply_default().await;
        Ok(())
    })
```

### Error handlers per command, group and plugin

An error handler can also belong to one command, one group or one
plugin, and then sees only their errors. It is an
`async fn(ErrorCtx) -> Result`, given with the `on_error` key:

```rust
use rda::interaction::router::ErrorCtx;

async fn archive_offline(ctx: ErrorCtx) -> Result {
    if ctx.error().is_user() {
        return ctx.propagate(); // let the next handler deal with it
    }
    ctx.reply("The archive is offline. Try again in a few minutes.").await?;
    Ok(())
}

/// Searches the archive
#[command(on_error = archive_offline)]
async fn search(ctx: Ctx, query: String) -> Result {
    // ...
    Ok(())
}
```

- On a `#[group]`, `on_error = ..` gets the errors of every subcommand,
  after the subcommand's own handler.
- A plugin sets one with `app.on_error(..)` in its `build`; it gets the
  errors of the commands, components and modals the plugin registered.
- The builders have the same: `.on_error(..)` on `CommandBuilder` and
  `GroupBuilder`.
- A command takes one `on_error`; giving the key twice is a compile
  error.

An error goes **inside-out**: first to the command's handler, then to
each group's on the way to it (the innermost first), then the plugin's
(and the plugins around it, when plugins add plugins), then the client's
`.on_error(..)`, and last to the default answer. Scopes without a
handler are skipped. The first handler that returns `Ok` ends the chain;
one that returns `ctx.propagate()` hands the error to the next. Wrapping
the error is allowed too: an `Err` made from `ctx.into_error()` (for
example with more context) goes on like `propagate`.

A handler that fails with an error of its own, or panics, is logged, and
the original error goes on to the next handler, so a bug in an error
handler never leaves the user without an answer. Rejections by the
command's own guards (missing permissions, a failed check, a cooldown)
are errors like any other and pass the same chain; `ctx.error().kind()`
tells them apart. Prefix uses of a hybrid command go through the same
handlers.

## Moderation

`GuildIdExt` (in the prelude) bans, kicks, times out, changes roles and
nicknames, with an optional audit log reason:

```rust,ignore
let guild = ctx.guild_id()?;
guild.ban(&ctx, user).delete_messages(Duration::from_secs(86_400)).reason("Spam").await?;
guild.kick(&ctx, user).reason("Asked to leave").await?;
guild.timeout(&ctx, user, Duration::from_secs(600)).await?;
guild.remove_timeout(&ctx, user).await?;
guild.add_role(&ctx, user, role).reason("Verified").await?;
guild.remove_role(&ctx, user, role).await?;
guild.set_nickname(&ctx, user, Some("Klaus")).await?; // None removes it
guild.set_my_nickname(&ctx, Some("Helper")).await?;   // the bot's own
let outcome = guild.bulk_ban(&ctx, users).reason("Raid").await?; // ok / failed
```

The same trait has `guild.leave(&ctx)`, `guild.fetch_owner(&ctx)` and
`guild.me(&ctx)` (the bot's own member, with its roles and timeout).

A timeout of zero or longer than 28 days, and a nickname of more than
32 characters, is a user error, so a value the user typed can be passed
straight through. With the permission preflight (on unless
`ClientBuilder::preflight(false)`), a bot known to lack the permission,
or to sit below the target in the role hierarchy, gets a
`MissingPermissions` user error and nothing is sent.

A bulk ban or a prune that would remove more than 3 members and more
than 20% of the guild fails with a user error and removes nobody, unless
you add `.confirm()`. Ask the moderator first (a button works well), then
send the confirmed version. This keeps a bug or a mistyped number from
emptying a server.

Pruning removes members who have been inactive for a number of days (1
to 30, 7 by default) and have no roles beyond those you include. Count
first with a dry run; on large guilds, Discord advises not counting the
real prune:

```rust,ignore
let count = guild.prune(&ctx).days(30).include_roles([member_role]).dry_run().await?;
guild.prune(&ctx).days(30).include_roles([member_role]).reason("Inactive").await?;
guild.prune(&ctx).days(30).compute_prune_count(false).await?; // returns None
```

`search_members` finds members whose username or nickname starts with
a name. It returns up to 25 members (Discord alone would return one);
set a limit of up to 1000 for more:

```rust,ignore
let members = guild.search_members(&ctx, "alex").limit(25).await?;
```

`audit_log` reads the guild's audit log newest first, a page at a time
as you go, filtered by user, target or action type:

```rust,ignore
use rda::model::audit_log::AuditLogActionType;

let mut bans = guild.audit_log(&ctx).action(AuditLogActionType::MemberBanAdd).limit(50);
while let Some(entry) = bans.next().await {
    let entry = entry?;
    // entry.user_id banned entry.target_id, entry.reason says why
}
```

Use `next_page` instead of `next` to get whole pages with the users and
other objects the entries refer to, and `cursor` with `before` to resume
later. Days, limits and search names out of range are user errors and
nothing is sent.

### Who may act on whom

Before acting, a moderation command should ask two questions: may the
*bot* do it (otherwise Discord refuses), and may the *moderator* who
used the command (Discord does not check that, so without it a
moderator could use the bot on someone above them). `ModerationExt`, in
the prelude, answers both for any member type from the cache:

```rust,ignore
#[command(guild_only, default_permissions = BAN_MEMBERS)]
async fn ban(ctx: Ctx, cache: Arc<Cache>, target: Member) -> Result {
    // The moderator: `None`, or the first rule in the way.
    if let Some(block) =
        target.moderation_block_by(&ctx, &cache, ctx.member()?, ModerationAction::Ban)?
    {
        bail!("You can't ban {}: {block}.", target.display_name());
    }
    // The bot, as a bool.
    ensure!(target.bannable(&ctx, &cache)?, "I can't ban {}.", target.display_name());
    ctx.guild_id()?.ban(&ctx, target.id()).await?;
    Ok(())
}
```

`bannable`, `kickable`, `moderatable` (timeouts) and `manageable`
(nickname and roles) answer for the bot; `moderation_block` and
`moderation_block_by` return the reason as a `ModerationBlock`, so you
can word your own message:

| `ModerationBlock` | When |
|---|---|
| `TargetIsSelf` | the actor is the target |
| `TargetIsOwner` | the target owns the server; nobody can act on them |
| `MissingPermission(p)` | the actor lacks Ban Members, Kick Members or Timeout Members (Administrator and the owner have all) |
| `TargetIsAdministrator` | a timeout of a member with Administrator; Discord refuses it, even from the owner |
| `RoleHierarchy { target_role, actor_role }` | the target's highest role is not below the actor's |

The highest role is the one with the greatest position; between roles
of the same position the one with the lower ID ranks higher, and two
members whose highest role is the same role do not outrank each other.
The owner outranks everyone; Administrator does not lift anyone above
the hierarchy. `manageable` checks only the owner and the hierarchy;
check `MANAGE_NICKNAMES` or `MANAGE_ROLES` for the change itself.

The answers come from the cache: when it lacks the guild, the bot's
membership or a role, the methods fail with
`ErrorKind::PermissionsUnknown` rather than guess. Passed on with `?`,
that error asks the user to try again in a moment ("The server is not
loaded yet; try again in a moment.", also in German, translatable under
`rda-permissions-unknown`): the cache usually fills within seconds of
the bot connecting. Without a handler
context, `Cache::moderation_by_bot` and `Cache::moderation_by` take the
guild, the members and the time directly.

## Polls

A `Poll` (in the prelude) rides along with any new message: a command
reply, a followup or `channel.send(..)`. Discord counts the votes and
closes the poll when its duration runs out (24 hours unless set):

```rust,ignore
let poll = Poll::new("Where should we eat?")
    .answer("Burgers")
    .answer_with_emoji("Pizza", "🍕")
    .duration(Duration::from_secs(8 * 3600)) // whole hours, 1 to 768
    .multiselect();
let message = channel.send(&ctx, Reply::new().poll(poll)).await?;

// Later: list who picked an answer (IDs count from 1 in the order the
// answers were added), or close the poll early.
let mut voters = message.poll_voters(&ctx, 2);
while let Some(user) = voters.next().await {
    let user = user?;
    // ..
}
message.end_poll(&ctx).await?;
```

The poll is checked before sending: a question of 1 to 300 characters,
1 to 10 answers of 1 to 55 characters, and a duration of whole hours up
to 32 days. A broken rule fails with an `InvalidMessage` error and
nothing is sent. A poll cannot be edited or added to a sent message, and
it cannot share a message with Components V2. The voter list fetches up
to 100 users per request as you read it; `.limit(n)` stops early and
`.collect()` gathers them all. When a poll ends, the `PollEnded` event
arrives with the final tally. With the permission preflight (on unless
`ClientBuilder::preflight(false)`), a bot known to lack the Send Polls
permission gets a `MissingPermissions` user error.

## Plugins

A plugin packages a feature (its commands, components, event handlers,
middleware, state and intents) as one value you add with `.plugin(..)`.
Implement `Plugin` and register everything on the `App` that `build`
gets; `App` has the same registration methods as the client builder:

```rust
# /// Shows your rank
# #[command]
# async fn rank(ctx: Ctx) -> Result { Ok(()) }
# /// Shows the leaderboard
# #[command]
# async fn leaderboard(ctx: Ctx) -> Result { Ok(()) }
pub struct Leveling {
    pub xp_per_message: u32,
}

impl Plugin for Leveling {
    fn build(self, app: &mut App) -> Result {
        app.state(self)
            .commands((rank, leaderboard))
            .on(async |_: Ready| {
                tracing::info!("leveling ready");
                Ok(())
            });
        Ok(())
    }
}

// Client::from_env()?.plugin(Leveling { xp_per_message: 5 })
```

A closure is a plugin too, added with `plugin_fn`:
`.plugin_fn(|app: &mut App| { app.commands(ping); Ok(()) })`.

- A plugin's `build` runs when it is added, so plugins set up in the
  order they are added. Lifecycle work goes into ordinary event
  handlers, such as one for `Ready`.
- `build()` on the client reports a plugin whose `build` returned an
  error, two plugins with the same `name()` (the type's path by default),
  and a plugin that called `app.depends_on::<Other>()` without `Other`
  being added.
- `app.intents(..)` only adds intents: the intents of all plugins and
  the builder are combined.
- Middleware a plugin adds runs around every call of its point, not only
  around the plugin's own commands.

RDA ships one ready-made plugin: `rda::plugin::ReactionRoles` gives
members roles for reacting to a message (see the
[cookbook](cookbook.md#reaction-roles)).

## Testing commands

`rda-test` (a dev-dependency) runs commands without Discord: `TestBot`
sends a fake interaction through the same router and records what the
bot answered. `#[rda::test]` runs an async test on a paused clock, so
cooldowns and timeouts finish at once:

```rust
# /// Replies with Pong!
# #[command]
# async fn ping(ctx: Ctx) -> Result { Ok(()) }
use rda_test::bot::TestBot;

#[rda::test]
async fn ping_answers() -> rda::Result {
    let bot = TestBot::new(|router| router.register(ping));
    let out = bot.slash("ping").locale("de").send().await;
    out.assert_replied_with("Pong!");
    Ok(())
}
```

`#[rda::test]` needs the `test-util` feature of `rda`, which `rda-test`
turns on; do not enable it in the bot itself.

What the bot sent reads as typed values, so a test does not dig through
JSON:

| Call | What it gives |
|---|---|
| `out.assert_replied_with(text)` | Panics with everything that was sent unless a reply has exactly this text (user errors read `"❌ ..."`); returns that reply |
| `out.reply()`, `out.last_reply()` | The first and the last response that carries a message (after a defer, the last is the real answer) |
| `response.sent()` | That message as a `SentMessage`: `content`, `embeds` (Discord's embed model), `components`, `files`, `ephemeral()`, `button("Yes")`, `button_labels()`, `custom_ids()`, `texts()` |
| `out.deferred()`, `out.edits()`, `out.suggestions()`, `out.modal()` | Defers, edits, autocomplete suggestions and modals |
| `bot.discord().sent_messages()` | The messages sent to channels (`POST /channels/{channel_id}/messages`), each a `SentMessage` with its `channel_id` |
| `bot.discord().routes()` | Every request as `"METHOD /template"` lines, in order |
| `bot.discord().calls()` | Every request with its path, headers and body; `call.json()` and `call.message()` read the body |

```rust
# use rda_test::bot::TestBot;
# /// Starts a poll
# #[command]
# async fn poll(ctx: Ctx) -> Result { Ok(()) }
#[rda::test]
async fn the_poll_offers_two_buttons() -> rda::Result {
    let bot = TestBot::new(|router| router.register(poll));
    let out = bot.slash("poll").send().await;
    let message = out.last_reply().unwrap().sent().unwrap();
    assert_eq!(message.embeds[0].title.as_deref(), Some("Lunch?"));
    assert_eq!(message.button_labels(), ["Yes", "No"]);
    assert_eq!(
        bot.discord().routes(),
        ["POST /interactions/{interaction_id}/{interaction_token}/callback"]
    );
    Ok(())
}
```

### Deterministic simulation

`rda_test::sim::Sim` runs a scenario against a misbehaving Discord and
makes every run with the same seed identical. `Sim::new(seed)` bundles a
`TestClock`, a seeded random number generator (`SimRng`, not
cryptographic), a `MockDiscord` behind a transport that injects latency,
`429`s with `retry_after`, `5xx` responses and transport errors, and a
trace of every request, fault and gateway step:

```rust
use rda_test::sim::{Faults, Sim};

#[tokio::test(start_paused = true)]
async fn survives_a_flaky_discord() {
    for seed in 0..50 {
        Sim::new(seed)
            .with_faults(Faults::chaos())
            .run(async |sim: Sim| {
                // Build the client with `.transport(sim.transport())` and
                // `sim.clock()`, queue responses on `sim.discord()`, then
                // drive the bot and assert.
            })
            .await;
    }
}
```

When a scenario panics, the panic message and the test output name the
seed; `Sim::new(seed)` with the same faults reproduces the run exactly.
`Sim::dispatch` sends a dispatch on a `FakeGateway` connection or, with
`Faults::gateway_drops`, drops the connection instead. A trace prints as
text and reads back with `Trace::parse`; `sim.replay(&trace, scenario)`
runs the scenario again and fails at the first entry that differs, which
shows exactly what a change altered.

Runs repeat only on a current-thread runtime with paused time (the
default of `#[tokio::test(start_paused = true)]`) and when the scenario
takes its other random inputs from the simulation (`sim.random()`,
`sim.chance(..)`).

#### Oracles

After a run, `trace.check_all()` (or `sim.check_all()`) checks the
properties that must hold whatever the faults, and names the seed of a
failing run:

| Oracle | Rule |
|---|---|
| `check_interactions_answered_once` | No interaction gets two successful initial responses, and every `INTERACTION_CREATE` sent with `Sim::dispatch` gets one. Failed attempts that were retried do not count. |
| `check_no_requests_after_shutdown` | No REST request after `sim.shutdown_complete()`. |
| `check_rate_limits_respected` | After an injected `429` arrives, nothing is sent to the same route until its `retry_after` has passed. |
| `check_per_key_ordering` | Events reported with `sim.handled(seq, key)` arrive in order per key (repeats allowed: delivery is at least once). Sequence numbers start again on a new connection, so events are compared by connection epoch and number. |
| `check_no_lost_events` | Every dispatch sent with `Sim::dispatch` is later reported with `sim.handled` or `sim.filtered`. Interactions are left out (their answer shows they arrived) unless the scenario calls `sim.expect_interaction_reports()`. |

```rust
# use rda_test::sim::{Faults, Sim};
# let seed: u64 = 7;
# let scenario = async |sim: Sim| {};
let trace = Sim::new(seed)
    .with_faults(Faults::chaos())
    .run(scenario)
    .await;
if let Err(failures) = trace.check_all() {
    panic!("{failures}");
}
```

The event oracles need the handlers to report what they got: call
`sim.handled(seq, key)` at the start of each handler (with the channel or
guild the event belongs to as the key) and `sim.filtered(seq)` for events
the bot drops on purpose. A scenario that dispatches events but reports
none fails `check_no_lost_events`, since that is also how a bot whose
handlers never run looks. Each report is matched with the earliest
unreported dispatch of its number; `Sim::dispatch` records the
connection's epoch (`Connection::epoch`, new for every accepted
connection and every READY) with each dispatch, so a reconnect that
starts the numbers again keeps both oracles right.

## Commands without macros

Commands decided at run time, or code that avoids procedural macros, can
use `CommandBuilder` from `rda::interaction::builder` instead. The
[`basic_without_macros`](../../examples/examples/basic_without_macros.rs)
example shows the same building blocks written that way.

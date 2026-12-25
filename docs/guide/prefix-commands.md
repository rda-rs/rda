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

More pages about them: [choose the prefix](prefix-triggers.md),
[options from text](prefix-options.md), [answers](prefix-answers.md) and
[permissions](prefix-permissions.md).

## A hybrid command

Add `prefix` (and optionally `aliases`) to a slash command:

```rust
use rda::prelude::*;

/// Rolls a die
#[command(prefix, aliases = ["r"])]
async fn roll(ctx: Ctx, #[option(min = 2, max = 100)] sides: Option<i64>) -> Result {
    let sides = sides.unwrap_or(6);
    let rolled = rand::random_range(1..=sides);
    ctx.reply(format!("You rolled a {rolled}.")).await?;
    Ok(())
}
```

(`rand` is a crate for random numbers: `cargo add rand`.) Then tell the client which prefixes to accept:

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

/// Shows a setting
#[command(name = "get", prefix)]
async fn config_get(ctx: Ctx, key: String) -> Result {
    ctx.reply(format!("The value of {key}")).await?;
    Ok(())
}

/// Changes the settings
#[group(name = "config", prefix, aliases = ["cfg"], subcommands(config_set, config_get))]
pub struct settings;
```

`!config set lang de` and `!cfg put lang de` both run `config_set`.
Every subcommand needs `prefix` (or `prefix_only`) itself, or the client
does not build; nested groups follow the same rule. Subcommand names
and aliases are matched like command names (case-insensitively when the
config says so). `!config` alone or with an unknown word is answered
with the subcommands to choose from, unless the group has a
[default](#a-default-subcommand). The group's checks, permissions,
middleware and error handler apply to every subcommand, as for slash
uses. `prefix_only` on a group keeps the whole group off Discord.

### A default subcommand

`default` names the subcommand that runs when the message names none, so
`!tag rules` works like `!tag show rules`:

```rust
/// Shows a tag
#[command(name = "show", prefix)]
async fn tag_show(ctx: Ctx, #[option(rest)] name: Option<String>) -> Result {
    ctx.reply(format!("Showing {}.", name.as_deref().unwrap_or("every tag"))).await?;
    Ok(())
}
#
# /// Adds a tag
# #[command(name = "add", prefix)]
# async fn tag_add(ctx: Ctx, name: String) -> Result { Ok(()) }

/// Reads and writes tags
#[group(prefix, subcommands(tag_show, tag_add), default = tag_show)]
pub struct tag;
```

The names of subcommands win: a tag called "add" is shown only by
`!tag show add`. Slash commands always name their subcommand, so there
`default` changes nothing.

## Re-running edited commands

With edit tracking on, a user who fixes a command message gets the
answer fixed too: the command runs again and edits the bot's earlier
answer instead of posting a second one.

> **The command runs again in full.** `!pay @Sam 50` corrected to
> `!pay @Sam 60` pays both amounts. Put `rerun_on_edit = false` on every
> command that must not do its work twice.

```rust
use std::time::Duration;
use rda::interaction::prefix::{EditTracking, PrefixConfig};

let config = PrefixConfig::new()
    .prefix("!")
    .edit_tracking(EditTracking::new(Duration::from_secs(5 * 60)).track_deletion());
```

```rust
/// Pays coins to a member
#[command(prefix, rerun_on_edit = false)]
async fn pay(ctx: Ctx, to: UserId, coins: u32) -> Result {
    ctx.reply(format!("Paid {coins} coins to {}.", to.mention())).await?;
    Ok(())
}
```

- With `rerun_on_edit = false` an edit still runs the command if it did
  not run before: the name had a typo, a value could not be read, or a
  check refused it. On a group the key covers every subcommand.
- `ctx.is_rerun()` tells a command that it ran for this message before,
  for example to change the entry it made instead of adding another one.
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
- The waits, prompts and Views of the run before end: only a click on the new
  answer counts.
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

## Limits

A message is not an interaction, so a command used from one cannot open a
form or an Activity, and `nsfw` and `requires_sku` are refused. See
[Answering](prefix-answers.md) for what works instead.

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
  `-` or `_`. For hyphens in all names, see [below](#names-of-two-words).
- The first paragraph of the doc comment is the description, or set it
  with `desc = "..."`.
- The first parameter is the context, `Ctx`. It knows who used the
  command and where (`ctx.user_id()`, `ctx.guild_id()`,
  `ctx.channel_id()`) and answers the interaction.
- Every parameter after it is an [option](options.md), described by its own
  doc comment (or `#[option(desc = "...")]`).
- The return type is `rda::Result`. Returning an error answers the user
  for you; see [Errors](command-errors.md).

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

The function also becomes a unit struct of the same name. A parameter may be
called like its own command (`color` with an option `color`), but no other
variable or parameter in that module may be called like a command. The
compiler reports such a clash as a
[type mismatch](troubleshooting.md#a-variable-is-called-like-a-handler).

## Names of two words

A Rust function cannot have a hyphen in its name, so `level_roles` becomes
`/level_roles`. If you prefer `/level-roles`, tell RDA in `Cargo.toml`:

```toml
[package.metadata.rda]
command-names = "kebab-case"
```

This changes every command and group of the crate that has no `name` of its
own. Names of options stay as they are. Bots made with `rda new` have this
setting already.

## Shared state

Give every handler access to a value (a database pool, a configuration,
counters) with `.state(value)` on the client, and take it as a
`State<T>` parameter. State parameters are not options:

```rust
use std::sync::atomic::{AtomicU64, Ordering};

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

`State(stats): State<Stats>` takes the value out of its wrapper;
`stats: State<Stats>` works too. All handlers share one value, so change it
through something like `AtomicU64` or a `Mutex`. (`Arc`, which you see around
such values, is Rust's pointer for sharing.)

If you forget the `.state(..)` call, the bot logs a warning at start that
names the command and the type. Take an `Option<State<Stats>>` when a value may
be missing.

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

`Option<..>` around such a parameter is `None` when there is nothing: outside
a server, or when Discord says that it does not exist. When the store or
Discord fails, the command stops with an error, since the answer is not known.

## Helpers for any context

Each handler kind has its own context type (`Ctx`, `ComponentCtx`,
`ModalCtx`, `EventCtx`, `TaskCtx`, ...). To write a helper once for
several of them, take one of the context traits from the prelude:

- `Context`, on every context: `http()` (the REST client), `state::<T>()`,
  `cache()`, `now()`, `spawn(..)`, `guild_config(..)` and more.
- `InteractionContext`, on `Ctx`, `ComponentCtx` and `ModalCtx`:
  `user_id()`, `user()`, `member()`, `guild_id()`, `channel_id()`,
  `locale()`, `guild_locale()`, `user_permissions()`, `app_permissions()`, `voice_channel()`, `reply(..)`,
  `followup(..)` and `defer()`.
- `CanUpdate`, on `ComponentCtx` and `ModalCtx`: `update(..)`, for a panel
  that buttons and forms redraw.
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

## Commands without macros

Commands decided at run time, or code that avoids procedural macros, can
use `CommandBuilder` from `rda::interaction::builder` instead. The
[`basic_without_macros`](../../examples/examples/basic_without_macros.rs)
example shows the same building blocks written that way.

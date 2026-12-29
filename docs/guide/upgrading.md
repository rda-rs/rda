# Upgrade from 0.1.1

What to do when you move a bot from 0.1.1 to the next release. Most of it the
compiler shows you. Do it in this order:

1. Read [what the compiler does not show](#what-the-compiler-does-not-show):
   that code still compiles and does something else.
2. Raise the version of `rda`, and of every other `rda-` crate you use, in
   `Cargo.toml`. All of them need the same one.
3. Run `cargo check` and look up the errors [below](#what-the-compiler-shows).
4. Run your tests, then `rda commands diff` to see what changes at Discord.

A bot of commands, buttons and forms often needs nothing at all. The complete
list, also for the crates below `rda`, is in the
[changelog](../../CHANGELOG.md).

## What the compiler does not show

**Texts that changed places.** Only for code that makes raw request types: `new`
of the `ApplicationCommand…Option` types takes the name first, then the
description. `GithubRepository`, `GithubIssue`, `GithubDiscussion` and
`GithubCheckRun` begin with the ID, the name or the title. Look at every call:

```rust,ignore
// Before
ApplicationCommandStringOption::new("Why", "reason")
// Now
ApplicationCommandStringOption::new("reason", "Why")
```

**Handlers**

- An edited message no longer runs its prefix command a second time. A command
  that only shows something can ask for it with
  [`rerun_on_edit`](prefix-edits.md).
- `App::middleware` of a plugin covers the event handlers of that plugin alone.
  For the whole bot, use `ClientBuilder::middleware`.
- `ctx.http()` keeps the settings of the bot: messages sent with it pass the
  outgoing middleware and get the default mentions.
- In a task or a job, `ctx.cancelled()` also ends when that run should stop.
- An event handler has one minute of its own, and its errors are logged when
  there is no `on_event_error`.
- `wait_for` and `collect` no longer take the bot's own messages.
- `wait_for_modal` starts to wait when you call it, not at the `.await`.

**Running the bot**

- Workers and gateway proxies must have the same partition count, or they stop
  with an error. To change it, stop every proxy of the bot for a minute.
- A wrong password or URL of a broker ends the bot instead of being tried again
  for ever.
- A bot that saves its sessions and lets RDA choose the shard count reshards by
  itself.
- The `handler` label of the metrics has the whole command (`tag add`, not
  `tag`). Look at your dashboards and alerts.
- The `rda` tool returns `3` when a comparison found a difference, `1` when it
  failed and `2` for a wrong command line. Look at your CI jobs.
- The proxy has `--nats-prefix` (`RDA_PROXY_NATS_PREFIX`) in place of
  `--nats-stream` and `--nats-subject`; the Helm chart has
  `gatewayProxy.broker.natsPrefix`. The chart also needs `bot.image.tag` now.

## What the compiler shows

### `Cargo.toml`

| Before | Now |
| --- | --- |
| feature `broker` | `redis-broker` |
| `tls` of `rda-redis` and `rda-postgres` | `tls-aws-lc` (on by default) or `tls-ring` |

### Building the client

| Before | Now |
| --- | --- |
| `.shards(range)` | `.sharding(range)` |
| `.shard_multiple(16)`, `.auto_reshard(false)` | `.sharding(Sharding::new().multiple_of(16).without_resharding())` |
| `.session_start_reserve(n)`, `.allow_mass_identify()`, `.identify_queue(..)` | the same names on `Sharding`; the queue is given as it is, not in a closure |
| `.chunk_guilds(true)` | `.chunk_guilds()` |
| `.preflight(false)`, `.cache_refresh(false)` | `.without_preflight()`, `.without_cache_refresh()` |
| `.flow(a).flow(b)` | `.flows((a, b))` |
| `.on_event_error(\|error, event\| ..)` | `.on_event_error(async \|failed: EventErrorCtx\| ..)` |
| `PrefixConfig::mention(false)` | `without_mention()` |
| `PrefixConfig::case_insensitive(false)` | `case_sensitive()` |
| `Store::memory(clock)` | `Store::in_memory_with_clock(clock)` |

A switch that is on by default is turned off with `without_..()`, and one that
is off by default turned on with its name alone. For a condition, each has a
form with `_if`: `without_preflight_if(cfg!(test))`, `chunk_guilds_if(..)`.

### Commands, buttons and forms

| Before | Now |
| --- | --- |
| `f(ctx.http())` for your own `fn f(http: &Http)` | `f(ctx.http().client())`, or better `fn f(ctx: &impl Context)` |
| `channel.send(ctx.http(), ..)` | `channel.send(&ctx, ..)` |
| `ctx.reply_view(view).await?` as a message | `ctx.reply_view(view).await?.message()` |
| `AutocompleteCtx::option` | `partial` |
| `ErrorCtx::interaction()` | `core()` |
| `prompt::Answer` | `ConfirmAnswer` |
| `.ephemeral(private)` of a question or paginator | `.ephemeral_if(private)` |
| `only_invoker(false)` of a paginator | `for_everyone()` |
| `Modal::new(..)`, the builder | `Form::new(..)` |
| a `#[modal]` in `.components(..)` | `.modals(..)` |
| `.custom_emoji(id, "name", false)` | `.emoji((id, "name"))` |
| `Reply::attach_files` | `files` |

### Members, moderation and servers

| Before | Now |
| --- | --- |
| `target.bannable(&ctx, &cache)?` | `target.bannable(&ctx)?` |
| `member.display_avatar_url(guild)` | `member.display_avatar_url()` |
| `EditMember::nick` | `nickname` |
| `member.flag_set()` | `member.flags` |
| `role.color`, a number with 0 for none | an `Option<Color>` |
| `message.start_thread(&ctx, name)` | `message.create_thread(&ctx, name)` |
| `guild.me(&ctx)`, `guild.active_threads(&ctx)` | `fetch_me`, `fetch_active_threads` |
| `Prune::compute_prune_count(false)` | `without_count()` |

### Tasks and jobs

| Before | Now |
| --- | --- |
| `ctx.spawn(..)?` | `ctx.spawn(..)` |
| `message.delete_after(&ctx, ..)?` | without the `?` |
| `#[task(.., singleton)]` | `#[task(.., scope = singleton)]` |
| `jobs.dead(50)` | `jobs.list_dead(&JobFilter::new()).await?.items` |
| `jobs.retry_all_dead(Some("remind"), None)` | `jobs.retry_all_dead(&JobFilter::new().name("remind"))` |

### Types

- **IDs, colors, times, languages and flags have types of their own.** Remove
  the conversion you needed before, such as `.cast()` or `flag_set()`. To go
  back, use `.get()` of an ID or a color, `.to_wall()` of a time and `.bits()`
  of flags.
- **A `match` on the fields of an error or event needs `..`**:
  `ErrorKind::Cooldown { remaining, .. }`. To make such a value, call its
  function, such as `ArgErrorKind::invalid("a number")`.
- **Large parts of a message are in a `Box`.** Reading them stays the same;
  write `as_deref()` for an `Option<&Poll>`.
- **What Discord may leave out is an `Option`**, such as the owner of your
  application.

### Raw requests

The methods of `Http::api` and their request types have new names of one
pattern: `list_entitlements` for `get_entitlements`, `CreateMessageRequest` for
`MessageCreateRequest`. The [changelog](../../CHANGELOG.md) has a table of all
of them to search in. Bodies are given by value, and lists take plain items
instead of `Some(item)`.

## Something is missing here

[Open an issue](https://github.com/rda-rs/rda/issues) with the line that broke:
others will come across it too.

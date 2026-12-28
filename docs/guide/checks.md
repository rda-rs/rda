# Checks and cooldowns

A check is an `async fn(Ctx) -> Result` that runs before the command. If
it returns a user error, the user sees the message and the command does
not run:

```rust
const PARTY: ChannelId = ChannelId::new(123456789012345678).unwrap();

async fn in_party_channel(ctx: Ctx) -> Result {
    rda::ensure!(ctx.channel_id() == PARTY, "Only in {}.", PARTY.mention());
    Ok(())
}

/// Starts the party
#[command(check = in_party_channel)]
async fn party(ctx: Ctx) -> Result {
    ctx.reply("🎉").await?;
    Ok(())
}
```

For commands only you may use, there is
[`owners_only`](command-permissions.md#owner-only-commands).

`check` can be repeated; `check = all(a, b)` needs every check (and shows
the first rejection), `check = any(a, b)` needs one (and shows the last
rejection, so put the most helpful one last).

## Role checks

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

## Cooldowns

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

The key can be repeated, such as `cooldown = per_user(secs(10)), cooldown
= per_guild(mins(1)).uses(20)`: a use must be within every limit, and one
that a limit refuses counts in none of them.

Checks run first, then the options are read, then `concurrency` and the
cooldown: a refused use, or one with a typo, costs nothing.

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

The limit can depend on who asks. `limit_by` takes a function that picks
the limit of each use, and `owners_exempt()` leaves the bot's owners out:

```rust
use rda::interaction::cooldown::CooldownLimit;

const PREMIUM: RoleId = RoleId::new(1234).unwrap();

async fn premium_first(ctx: Ctx) -> Result<CooldownLimit> {
    let premium = ctx.member().is_ok_and(|member| member.roles().contains(&PREMIUM));
    Ok(if premium { CooldownLimit::every(secs(5)) } else { CooldownLimit::Usual })
}

/// Draws a picture
#[command(cooldown = per_user(secs(30)).limit_by(premium_first).owners_exempt())]
async fn draw(ctx: Ctx) -> Result {
    ctx.reply("Done!").await?;
    Ok(())
}
```

`CooldownLimit::Exempt` lets a use through without counting it.

When a use led to nothing, give it back with `ctx.reset_cooldowns()`: the
user may try again at once.

```rust
# async fn next_gift() -> Option<String> { None }
/// Claims today's gift
#[command(cooldown = per_user(hours(24)))]
async fn gift(ctx: Ctx) -> Result {
    let Some(found) = next_gift().await else {
        ctx.reset_cooldowns().await?;
        ctx.reply("No gifts left, try again later.").ephemeral().await?;
        return Ok(());
    };
    ctx.reply(found).await?;
    Ok(())
}
```

A `Cooldown` you keep yourself, as shared state, is checked with
`ctx.check_cooldown(&cooldown)`; `ctx.cooldown_left(&cooldown)` tells the
time left without counting a use, and `ctx.reset_cooldown(&cooldown)`
resets it. `ctx.check_cooldown_for(&cooldown, CooldownKey::Custom(role.get()))` counts
per role or anything else with a number.

## One at a time

`concurrency = per_guild(1)` limits how many uses run at the
same time; add `.queue()` to make extra uses wait instead of being
rejected. Each command, button and form counts for itself. When several change
the same thing, give their limits one name, and they take turns (a group and
its subcommand count once):

```rust
#[component("role:{role}", concurrency = per_member(1).queue().named("roles"))]
async fn toggle_role(ctx: ComponentCtx, role: RoleId) -> Result {
    // A member's next click waits until this one is done.
    ctx.reply(format!("Changed {}.", role.mention())).ephemeral().await?;
    Ok(())
}
```

## A rule for everything

A check belongs to a command. For a rule that must hold everywhere, such
as a list of blocked users, add an interaction middleware to the client.
It runs around every command, click, form and autocomplete request, also
the clicks a menu or a waiting command takes:

```rust
# /// Rolls a die
# #[command]
# async fn roll(ctx: Ctx) -> Result { Ok(()) }
use rda::middleware;

struct Blocked(Vec<UserId>);

Client::from_env()?
    .commands(roll)
    .state(Blocked(vec![]))
    .middleware(middleware::interaction(async |ctx: Ctx, next| {
        let State(blocked) = ctx.state::<Blocked>()?;
        rda::ensure!(!blocked.0.contains(&ctx.user_id()), "You can't use this bot.");
        next.run(ctx).await
    }))
```

Discord gives a bot three seconds for the first answer, and this code
runs before it: read from memory, not from a slow database.

## Hand a value to the command

A check or middleware often reads what the command needs too. Store it
for this one use with `insert_extension`, and take it as an
`Extension<T>` parameter:

```rust
use rda::interaction::ctx::Extension;

struct Account { coins: u64 }

# async fn load_account(_: UserId) -> Result<Account> { Ok(Account { coins: 1 }) }
async fn has_coins(ctx: Ctx) -> Result {
    let account = load_account(ctx.user_id()).await?;
    rda::ensure!(account.coins > 0, "You have no coins left.");
    ctx.insert_extension(account);
    Ok(())
}

/// Shows your coins
#[command(check = has_coins)]
async fn coins(ctx: Ctx, account: Extension<Account>) -> Result {
    ctx.reply(format!("You have {} coins.", account.coins)).await?;
    Ok(())
}
```

There is one value per type, and the next use starts without any. `State`
is for values the whole bot shares.

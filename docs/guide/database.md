# Use a database

Keeps points per member in PostgreSQL. The connection pool is shared
state: the client gets it once with `.state(pool)`, and every handler
that needs the database takes it as a `State<PgPool>` parameter, the
same way as any other shared value (see
[Shared state](commands.md#shared-state)).

This recipe uses [sqlx](https://crates.io/crates/sqlx) 0.9. Any database
client with a cloneable pool (sqlx with SQLite or MySQL, `deadpool-postgres`,
`diesel-async`, ...) fits the same pattern. For a few settings per server you
need no database: see [Per-guild settings](settings.md).

**Needs:** no intents. A PostgreSQL database whose URL is in
`DATABASE_URL`, sqlx, and RDA's `sqlx-09` feature, with which IDs go into
queries as they are:

```sh
cargo add sqlx@0.9 --features runtime-tokio,postgres,migrate
cargo add rda --features sqlx-09
```

## The tables

The bot creates its tables itself. Put each change into a file of its own in
the folder `migrations` beside `Cargo.toml`, named with a number, such as
`migrations/0001_points.sql`:

```sql
CREATE TABLE points (
    guild_id BIGINT NOT NULL,
    user_id  BIGINT NOT NULL,
    points   BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (guild_id, user_id)
);
```

`sqlx::migrate!()` puts these files into the program, and `.run(&pool)` runs
those the database has not seen yet, before the bot logs in. sqlx remembers
which ones ran. So for a new column, add a second file; never change one that
has run somewhere, or the bot refuses to start.

```rust,ignore
// build.rs: builds the bot again when a file is added.
fn main() {
    println!("cargo::rerun-if-changed=migrations");
}
```

While an update is rolled out, the old bot may still run on the new tables.
Add columns with a default first, and remove old ones in a later version.

## The bot

```rust,ignore
use rda::model::secret::Secret;
use rda::prelude::*;
use sqlx::PgPool;

/// Shows how many points you have
#[command(guild_only)]
async fn points(ctx: Ctx, State(db): State<PgPool>) -> Result {
    let guild = ctx.guild_id()?;
    let points: Option<i64> =
        sqlx::query_scalar("SELECT points FROM points WHERE guild_id = $1 AND user_id = $2")
            .bind(guild)
            .bind(ctx.user_id())
            .fetch_optional(&*db)
            .await?;
    ctx.reply(format!("You have {} points.", points.unwrap_or(0)))
        .ephemeral()
        .await?;
    Ok(())
}

/// Gives a member points
#[command(guild_only, default_permissions = MANAGE_GUILD, user_permissions = MANAGE_GUILD)]
async fn give(
    ctx: Ctx,
    State(db): State<PgPool>,
    #[option(desc = "Who gets the points")] member: UserId,
    #[option(desc = "How many (default 1)", min = 1, max = 1000, default = 1)] amount: i64,
) -> Result {
    let guild = ctx.guild_id()?;
    let total: i64 = sqlx::query_scalar(
        "INSERT INTO points (guild_id, user_id, points) VALUES ($1, $2, $3)
         ON CONFLICT (guild_id, user_id) DO UPDATE SET points = points.points + $3
         RETURNING points",
    )
    .bind(guild)
    .bind(member)
    .bind(amount)
    .fetch_one(&*db)
    .await?;
    ctx.reply(format!("{} now has {total} points.", member.mention()))
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    // `DATABASE_URL`, or the file that `DATABASE_URL_FILE` names.
    let url = Secret::from_env("DATABASE_URL")?;
    // Connects before the bot logs in, so a wrong URL stops the start.
    let pool = PgPool::connect(url.expose_secret())
        .await
        .context("cannot connect to the database")?;
    sqlx::migrate!()
        .run(&pool)
        .await
        .context("cannot update the tables")?;
    Client::from_env()?
        .state(pool)
        .commands((points, give))
        .run()
        .await
}
```

On a server, [store the URL like the token](put-online.md#another-secret),
and copy `migrations` and `build.rs` with the bot.

## With SQLite

A small bot needs no database server; a file is enough. Add sqlx with
`sqlite` instead of `postgres` and set
`DATABASE_URL=sqlite://bot.db?mode=rwc`, which creates the file. Take a
`SqlitePool` instead of a `PgPool`. The queries above work as they are. Only
a `Timestamp` cannot be bound: store `as_unix_millis()`.

## Notes

- With `sqlx-09` these types can be bound, and read from a column with
  `query_scalar`, `query_as` or `row.get(..)`:

  | In Rust | Column |
  |---|---|
  | `UserId`, `RoleId` and every other ID | `BIGINT` |
  | `Permissions` | `BIGINT` |
  | `Timestamp` | `TIMESTAMPTZ` (PostgreSQL only) |

  A list goes in as an array: `WHERE user_id = ANY($1)` with
  `.bind(vec_of_ids)`.
- With another client, `id.to_i64()` writes an ID, and
  `UserId::from_i64(number)` reads it back (`None` for 0, which is no ID;
  `UserId::try_from(number)?` gives an error instead). A `Timestamp` is
  `as_unix_millis()` and `from_unix_millis(..)`.
- `State(db): State<PgPool>` gives an `Arc<PgPool>`; pass `&*db` where
  sqlx asks for an executor. The pool hands out connections and is safe
  to use from many handlers at once; there is one pool for the whole
  bot, never one per command.
- A database error passes through `?` like any other: the user sees
  "Something went wrong" with a reference, and the error with the same
  reference goes to the log. Turn expected failures into user errors
  with `.or_user("..")` or `bail!` instead.
- A command that has not answered after 2.5 seconds is deferred
  automatically, so a slow query does not lose the interaction. An
  autocomplete completer cannot be deferred, so keep its queries fast
  or answer from memory.
- Keep the pool in `State<T>` rather than in a global: tests can give
  each test bot its own database, and two bots in one process do not
  share one by accident.
- For data RDA keeps for itself (jobs, persistent View states, sessions),
  use RDA's `Store` (`Store::redis`, `Store::postgres`, `Store::local`);
  your own tables stay yours.

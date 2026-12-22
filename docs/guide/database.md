# Use a database

Keeps points per member in PostgreSQL. The connection pool is shared
state: the client gets it once with `.state(pool)`, and every handler
that needs the database takes it as a `State<PgPool>` parameter, the
same way as any other shared value (see
[Shared state](commands.md#shared-state)).

This recipe uses [sqlx](https://crates.io/crates/sqlx), a crate of its
own that RDA does not depend on, so unlike the other recipes it is not
compiled with the project; check sqlx's documentation for the version
you use. Any database client with a cloneable pool (sqlx with SQLite or
MySQL, `deadpool-postgres`, `diesel-async`, ...) fits the same pattern.

**Needs:** no intents. A PostgreSQL database whose URL is in
`DATABASE_URL`, with this table:

```sql
CREATE TABLE points (
    guild_id BIGINT NOT NULL,
    user_id  BIGINT NOT NULL,
    points   BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (guild_id, user_id)
);
```

```toml
[dependencies]
rda = "0.1"
sqlx = { version = "0.8", features = ["runtime-tokio", "postgres"] }
```

```rust,ignore
use rda::prelude::*;
use sqlx::PgPool;

/// PostgreSQL has no unsigned 64-bit type. Discord IDs fit in an `i64`,
/// so they are stored as `BIGINT` with the same bits.
fn db_id(id: u64) -> i64 {
    id.cast_signed()
}

/// Shows how many points you have
#[command(guild_only)]
async fn points(ctx: Ctx, State(db): State<PgPool>) -> Result {
    let guild = ctx.guild_id()?;
    let points: Option<i64> =
        sqlx::query_scalar("SELECT points FROM points WHERE guild_id = $1 AND user_id = $2")
            .bind(db_id(guild.get()))
            .bind(db_id(ctx.user_id().get()))
            .fetch_optional(&*db)
            .await?;
    ctx.reply(format!("You have {} points.", points.unwrap_or(0)))
        .ephemeral()
        .await?;
    Ok(())
}

/// Gives a member points
#[command(guild_only, permissions = MANAGE_GUILD)]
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
    .bind(db_id(guild.get()))
    .bind(db_id(member.get()))
    .bind(amount)
    .fetch_one(&*db)
    .await?;
    ctx.reply(format!("{} now has {total} points.", member.mention()))
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    let url = std::env::var("DATABASE_URL")
        .context("set DATABASE_URL to the PostgreSQL connection URL")?;
    // Connects before the bot logs in, so a wrong URL stops the start.
    let pool = PgPool::connect(&url)
        .await
        .context("cannot connect to the database")?;
    Client::from_env()?
        .state(pool)
        .commands((points, give))
        .run()
        .await
}
```

Notes:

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

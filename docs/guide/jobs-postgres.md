# Add a job in your own transaction

You need this when your data and the bot's store are in the same
PostgreSQL database.

With a Postgres store, a job can be added in the same transaction as the
bot's own writes, so it exists exactly when they do: a receipt job for an
order that was saved, never one for an order that was rolled back. The
job becomes visible to the workers (and wakes them) when the transaction
commits. `transactional` resolves the job like awaiting the schedule
would, and the result runs in your transaction:

```rust,ignore
// Cargo.toml: rda = { version = "...", features = ["tokio-postgres-07"] }
let transaction = client.transaction().await?;
transaction.execute("INSERT INTO orders (id) VALUES ($1)", &[&order]).await?;
jobs.enqueue_as::<SendReceipt>(Receipt { order })
    .unique(format!("order:{order}"))
    .transactional(&postgres)?
    .execute(&transaction)
    .await?;
transaction.commit().await?;
```

`postgres` is the `PostgresStore` the jobs' store was built from
(`Store::from_postgres`). `execute` takes a `tokio_postgres` transaction
or client (feature `tokio-postgres-07`). With another client (sqlx,
diesel-async, ...), bind the job's `queue()`, `payload()`,
`run_at_millis()`, `unique_key()` and `priority_level()` to its
`statement()` and turn the returned `(created, id)` row into the result
with `outcome`.

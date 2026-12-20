//! The store's tables: embedded, numbered migrations applied at connect.
//!
//! Each migration runs once per schema, in order, in one transaction with
//! the version it brings, under an advisory lock so processes that start
//! together do not apply it twice. The schema records its version in
//! `<schema>.migrations`; a store refuses a schema whose version is newer
//! than the migrations it knows.

use rda_store::StoreError;
use tokio_postgres::Client;
use tokio_postgres::types::Type;

use crate::error;

/// The migrations, by version. `{s}` stands for the quoted schema name,
/// `{n}` for the bare one (a [valid](valid_name) name, safe in a string
/// literal).
const MIGRATIONS: &[(i32, &str)] = &[
    (1, include_str!("../migrations/0001_kv.sql")),
    (2, include_str!("../migrations/0002_leases.sql")),
    (3, include_str!("../migrations/0003_queues.sql")),
    (4, include_str!("../migrations/0004_queue_signals.sql")),
    (5, include_str!("../migrations/0005_identify.sql")),
    (6, include_str!("../migrations/0006_claim_order_range.sql")),
    (7, include_str!("../migrations/0007_ledger.sql")),
    (8, include_str!("../migrations/0008_job_trace.sql")),
];

/// The schema version this build of the crate creates and expects.
pub(crate) const VERSION: i32 = MIGRATIONS[MIGRATIONS.len() - 1].0;

/// Whether `name` is a schema name the store accepts: a lowercase ASCII
/// letter or `_`, then lowercase letters, digits or `_`, at most 63 bytes
/// (Postgres' identifier limit).
pub(crate) fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    matches!(bytes.next(), Some(b'a'..=b'z' | b'_'))
        && bytes.all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'_'))
        && name.len() <= 63
}

/// Brings the tables in `schema` (a [valid](valid_name), quoted name) to
/// [`VERSION`], or with `apply` false only checks that they are there.
pub(crate) async fn migrate(
    client: &mut Client,
    name: &str,
    schema: &str,
    apply: bool,
) -> Result<(), StoreError> {
    let transaction = client.transaction().await.map_err(error)?;
    // Migrations may wait for another process that holds the lock below
    // and may rewrite large tables: the store's statement timeout, meant
    // for its short statements, does not apply to them.
    transaction
        .batch_execute("SET LOCAL statement_timeout = 0")
        .await
        .map_err(error)?;
    let lock_key = format!("rda-postgres:{name}");
    transaction
        .query_typed(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 0))",
            &[(&lock_key, Type::TEXT)],
        )
        .await
        .map_err(error)?;
    let exists = transaction
        .query_typed_opt(
            "SELECT 1 FROM pg_catalog.pg_tables WHERE schemaname = $1 AND tablename = 'migrations'",
            &[(&name, Type::TEXT)],
        )
        .await
        .map_err(error)?
        .is_some();
    let current: i32 = if exists {
        transaction
            .query_typed_one(
                &format!("SELECT coalesce(max(version), 0) FROM {schema}.migrations"),
                &[],
            )
            .await
            .map_err(error)?
            .try_get(0)
            .map_err(error)?
    } else {
        0
    };
    if current > VERSION {
        return Err(StoreError::corrupt(format!(
            "postgres: the schema `{name}` has version {current}, written by a newer version of \
             rda-postgres than this one (which knows up to {VERSION}); update the bot"
        )));
    }
    if current == VERSION {
        return transaction.commit().await.map_err(error);
    }
    if !apply {
        return Err(StoreError::unavailable(format!(
            "postgres: the schema `{name}` has version {current} but this version of \
             rda-postgres needs {VERSION}; connect once with migrations enabled or apply them \
             with an account that may create tables"
        )));
    }
    if !exists {
        // Checked first: creating a schema needs a privilege on the
        // database that an account working in an existing schema may lack.
        let schema_exists = transaction
            .query_typed_opt(
                "SELECT 1 FROM pg_catalog.pg_namespace WHERE nspname = $1",
                &[(&name, Type::TEXT)],
            )
            .await
            .map_err(error)?
            .is_some();
        if !schema_exists {
            transaction
                .batch_execute(&format!("CREATE SCHEMA {schema}"))
                .await
                .map_err(error)?;
        }
        transaction
            .batch_execute(&format!(
                "CREATE TABLE {schema}.migrations (
                     version    integer     PRIMARY KEY,
                     applied_at timestamptz NOT NULL DEFAULT now()
                 );"
            ))
            .await
            .map_err(error)?;
    }
    for (version, sql) in MIGRATIONS.iter().filter(|(version, _)| *version > current) {
        transaction
            .batch_execute(&sql.replace("{s}", schema).replace("{n}", name))
            .await
            .map_err(error)?;
        transaction
            .query_typed(
                &format!("INSERT INTO {schema}.migrations (version) VALUES ($1)"),
                &[(version, Type::INT4)],
            )
            .await
            .map_err(error)?;
    }
    transaction.commit().await.map_err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_names_are_plain_identifiers() {
        for name in ["rda", "_x", "my_bot_2", &"a".repeat(63)] {
            assert!(valid_name(name), "{name}");
        }
        for name in [
            "",
            "2x",
            "Rda",
            "my-bot",
            "a.b",
            "a\"b",
            "ä",
            &"a".repeat(64),
        ] {
            assert!(!valid_name(name), "{name}");
        }
    }

    #[test]
    fn versions_increase() {
        assert!(MIGRATIONS.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(MIGRATIONS[0].0, 1);
    }
}

//! [`Kv`] on Postgres: one row per entry in `<schema>.kv`, versions from
//! the sequence `kv_version`.
//!
//! An expired row stays until it is overwritten, deleted or purged; every
//! statement treats it as absent.

use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_store::{Expect, Kv, KvEntry, StoreError};
use tokio_postgres::types::Type;

use crate::{PURGE_BATCH, PostgresStore, column, ttl_millis};

/// `$1` key, `$2` now or NULL. The live entry.
const GET: &str = "
SELECT value, version, expires_at FROM {s}.kv
WHERE key = $1 AND (expires_at IS NULL OR expires_at > coalesce($2, {s}.now_ms()))";

/// `$1` key, `$2` value, `$3` TTL in ms or NULL, `$4` now or NULL, `$5`
/// true to overwrite a live entry. Writes unless a live entry exists and
/// `$5` is false; returns the new version.
const PUT: &str = "
INSERT INTO {s}.kv AS e (key, value, version, expires_at)
VALUES ($1, $2, nextval('{s}.kv_version'), coalesce($4, {s}.now_ms()) + $3)
ON CONFLICT (key) DO UPDATE
SET value = excluded.value, version = excluded.version, expires_at = excluded.expires_at
WHERE $5 OR e.expires_at <= coalesce($4, {s}.now_ms())
RETURNING e.version";

/// `$1` key, `$2` value, `$3` TTL in ms or NULL, `$4` now or NULL, `$5`
/// the expected version. Overwrites the live entry with that version;
/// returns the new version.
const PUT_VERSION: &str = "
UPDATE {s}.kv
SET value = $2, version = nextval('{s}.kv_version'), expires_at = coalesce($4, {s}.now_ms()) + $3
WHERE key = $1 AND version = $5
  AND (expires_at IS NULL OR expires_at > coalesce($4, {s}.now_ms()))
RETURNING version";

/// `$1` key, `$2` now or NULL. Deletes the entry; returns whether it was
/// live.
const DELETE_ANY: &str = "
DELETE FROM {s}.kv WHERE key = $1
RETURNING expires_at IS NULL OR expires_at > coalesce($2, {s}.now_ms())";

/// `$1` key, `$2` now or NULL. Deletes an expired entry; returns whether a
/// live one exists (and stays).
const DELETE_ABSENT: &str = "
WITH expired AS (
    DELETE FROM {s}.kv WHERE key = $1 AND expires_at <= coalesce($2, {s}.now_ms())
)
SELECT EXISTS (
    SELECT 1 FROM {s}.kv
    WHERE key = $1 AND (expires_at IS NULL OR expires_at > coalesce($2, {s}.now_ms()))
)";

/// `$1` key, `$2` now or NULL, `$3` the expected version. Deletes the live
/// entry with that version.
const DELETE_VERSION: &str = "
DELETE FROM {s}.kv
WHERE key = $1 AND version = $3
  AND (expires_at IS NULL OR expires_at > coalesce($2, {s}.now_ms()))
RETURNING 1";

/// `$1` now or NULL, `$2` limit. Deletes up to that many expired entries,
/// leaving out those another purge is at.
const PURGE: &str = "
WITH purged AS (
    DELETE FROM {s}.kv WHERE key IN (
        SELECT key FROM {s}.kv WHERE expires_at <= coalesce($1, {s}.now_ms())
        ORDER BY expires_at LIMIT $2 FOR UPDATE SKIP LOCKED
    ) RETURNING 1
)
SELECT count(*) FROM purged";

fn conflict(what: &str, key: &str) -> StoreError {
    StoreError::conflict(format!(
        "the {what} of `{key}` did not find what it expected"
    ))
}

/// A version as a `bigint`, or `None` for one no entry can have.
fn version_param(version: u64) -> Option<i64> {
    i64::try_from(version).ok()
}

fn version(value: i64, what: &str) -> Result<u64, StoreError> {
    u64::try_from(value)
        .map_err(|_| StoreError::corrupt(format!("postgres: negative version in {what}")))
}

impl Kv for PostgresStore {
    fn now(&self) -> BoxFuture<'_, Result<Wall, StoreError>> {
        Box::pin(PostgresStore::now(self))
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<KvEntry>, StoreError>> {
        Box::pin(async move {
            let now = self.now_param();
            let Some(row) = self
                .query_opt(GET, &[(&key, Type::TEXT), (&now, Type::INT8)])
                .await?
            else {
                return Ok(None);
            };
            let expires_at: Option<i64> = column(Some(&row), 2, "kv get")?;
            Ok(Some(KvEntry::new(
                column(Some(&row), 0, "kv get")?,
                version(column(Some(&row), 1, "kv get")?, "kv get")?,
                expires_at.map(Wall::from_unix_millis),
            )))
        })
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        value: Vec<u8>,
        ttl: Option<Duration>,
        expect: Expect,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            let now = self.now_param();
            let ttl = ttl.map(ttl_millis);
            let params = [
                (
                    &key as &(dyn tokio_postgres::types::ToSql + Sync),
                    Type::TEXT,
                ),
                (&value, Type::BYTEA),
                (&ttl, Type::INT8),
                (&now, Type::INT8),
            ];
            let row = match expect {
                Expect::Any | Expect::Absent => {
                    let overwrite = expect == Expect::Any;
                    let mut params = params.to_vec();
                    params.push((&overwrite, Type::BOOL));
                    self.query_opt(PUT, &params).await?
                }
                Expect::Version(expected) => {
                    let Some(expected) = version_param(expected) else {
                        return Err(conflict("write", key));
                    };
                    let mut params = params.to_vec();
                    params.push((&expected, Type::INT8));
                    self.query_opt(PUT_VERSION, &params).await?
                }
            };
            match row {
                Some(row) => version(column(Some(&row), 0, "kv put")?, "kv put"),
                None => Err(conflict("write", key)),
            }
        })
    }

    fn delete<'a>(
        &'a self,
        key: &'a str,
        expect: Expect,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            let now = self.now_param();
            match expect {
                Expect::Any => {
                    let row = self
                        .query_opt(DELETE_ANY, &[(&key, Type::TEXT), (&now, Type::INT8)])
                        .await?;
                    match row {
                        Some(row) => column(Some(&row), 0, "kv delete"),
                        None => Ok(false),
                    }
                }
                Expect::Absent => {
                    let row = self
                        .query_opt(DELETE_ABSENT, &[(&key, Type::TEXT), (&now, Type::INT8)])
                        .await?;
                    if column(row.as_ref(), 0, "kv delete")? {
                        return Err(conflict("delete", key));
                    }
                    Ok(false)
                }
                Expect::Version(expected) => {
                    let Some(expected) = version_param(expected) else {
                        return Err(conflict("delete", key));
                    };
                    let row = self
                        .query_opt(
                            DELETE_VERSION,
                            &[
                                (&key, Type::TEXT),
                                (&now, Type::INT8),
                                (&expected, Type::INT8),
                            ],
                        )
                        .await?;
                    match row {
                        Some(_) => Ok(true),
                        None => Err(conflict("delete", key)),
                    }
                }
            }
        })
    }

    fn purge_expired(&self) -> BoxFuture<'_, Result<u64, StoreError>> {
        Box::pin(async move {
            let now = self.now_param();
            let mut total = 0;
            loop {
                let row = self
                    .query_opt(PURGE, &[(&now, Type::INT8), (&PURGE_BATCH, Type::INT8)])
                    .await?;
                let purged: i64 = column(row.as_ref(), 0, "kv purge")?;
                total += u64::try_from(purged).unwrap_or(0);
                if purged < PURGE_BATCH {
                    return Ok(total);
                }
            }
        })
    }
}

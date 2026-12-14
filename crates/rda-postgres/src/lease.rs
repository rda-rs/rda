//! [`LeaseStore`] on Postgres: one row per key in `<schema>.leases`,
//! kept after release and expiry so the fence never goes back.

use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_store::{Lease, LeaseStore, StoreError};
use tokio_postgres::types::Type;

use crate::{PostgresStore, column, millis};

/// `$1` key, `$2` owner, `$3` TTL in ms, `$4` now or NULL. Takes the key
/// when it is free or already `$2`'s (keeping the fence of a live lease,
/// else incrementing it); returns no row when another owner holds it.
const ACQUIRE: &str = "
INSERT INTO {s}.leases AS l (key, owner, fence, expires_at)
VALUES ($1, $2, 1, coalesce($4, {s}.now_ms()) + $3)
ON CONFLICT (key) DO UPDATE
SET fence = CASE
        WHEN l.owner = excluded.owner AND l.expires_at > coalesce($4, {s}.now_ms()) THEN l.fence
        ELSE l.fence + 1
    END,
    owner = excluded.owner,
    expires_at = excluded.expires_at
WHERE l.owner IS NULL OR l.owner = excluded.owner OR l.expires_at <= coalesce($4, {s}.now_ms())
RETURNING l.fence, l.expires_at";

/// `$1` key, `$2` owner, `$3` fence, `$4` TTL in ms, `$5` now or NULL.
/// Extends the live lease; returns its new expiry.
const RENEW: &str = "
UPDATE {s}.leases SET expires_at = coalesce($5, {s}.now_ms()) + $4
WHERE key = $1 AND owner = $2 AND fence = $3 AND expires_at > coalesce($5, {s}.now_ms())
RETURNING expires_at";

/// `$1` key, `$2` owner, `$3` fence. Frees the key if the lease is still
/// this one.
const RELEASE: &str = "
UPDATE {s}.leases SET owner = NULL WHERE key = $1 AND owner = $2 AND fence = $3";

/// `$1` key, `$2` now or NULL. The live lease.
const CURRENT: &str = "
SELECT owner, fence, expires_at FROM {s}.leases
WHERE key = $1 AND owner IS NOT NULL AND expires_at > coalesce($2, {s}.now_ms())";

fn fence(value: i64) -> Result<u64, StoreError> {
    u64::try_from(value).map_err(|_| StoreError::corrupt("postgres: negative lease fence"))
}

impl LeaseStore for PostgresStore {
    fn acquire<'a>(
        &'a self,
        key: &'a str,
        owner: &'a str,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
        Box::pin(async move {
            let now = self.now_param();
            let ttl = millis(ttl).max(1);
            let row = self
                .query_opt(
                    ACQUIRE,
                    &[
                        (&key, Type::TEXT),
                        (&owner, Type::TEXT),
                        (&ttl, Type::INT8),
                        (&now, Type::INT8),
                    ],
                )
                .await?;
            let Some(row) = row else { return Ok(None) };
            Ok(Some(Lease {
                key: key.into(),
                owner: owner.into(),
                fence: fence(column(Some(&row), 0, "lease acquire")?)?,
                expires_at: Wall::from_unix_millis(column(Some(&row), 1, "lease acquire")?),
            }))
        })
    }

    fn renew<'a>(
        &'a self,
        lease: &'a Lease,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Lease, StoreError>> {
        Box::pin(async move {
            let now = self.now_param();
            let ttl = millis(ttl).max(1);
            let lost = || {
                StoreError::conflict(format!(
                    "the lease on `{}` expired or has another owner",
                    lease.key
                ))
            };
            let fence = i64::try_from(lease.fence).map_err(|_| lost())?;
            let row = self
                .query_opt(
                    RENEW,
                    &[
                        (&&*lease.key, Type::TEXT),
                        (&&*lease.owner, Type::TEXT),
                        (&fence, Type::INT8),
                        (&ttl, Type::INT8),
                        (&now, Type::INT8),
                    ],
                )
                .await?
                .ok_or_else(lost)?;
            Ok(Lease {
                expires_at: Wall::from_unix_millis(column(Some(&row), 0, "lease renew")?),
                ..lease.clone()
            })
        })
    }

    fn release<'a>(&'a self, lease: &'a Lease) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let Ok(fence) = i64::try_from(lease.fence) else {
                return Ok(());
            };
            self.query(
                RELEASE,
                &[
                    (&&*lease.key, Type::TEXT),
                    (&&*lease.owner, Type::TEXT),
                    (&fence, Type::INT8),
                ],
            )
            .await?;
            Ok(())
        })
    }

    fn current<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<Lease>, StoreError>> {
        Box::pin(async move {
            let now = self.now_param();
            let row = self
                .query_opt(CURRENT, &[(&key, Type::TEXT), (&now, Type::INT8)])
                .await?;
            let Some(row) = row else { return Ok(None) };
            let owner: &str = column(Some(&row), 0, "lease current")?;
            Ok(Some(Lease {
                key: key.into(),
                owner: owner.into(),
                fence: fence(column(Some(&row), 1, "lease current")?)?,
                expires_at: Wall::from_unix_millis(column(Some(&row), 2, "lease current")?),
            }))
        })
    }
}

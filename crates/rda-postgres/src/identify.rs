//! [`IdentifyQueue`] on Postgres, for shards of one bot spread over
//! several processes.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_store::identify::{IDENTIFY_INTERVAL, IdentifyError, IdentifyQueue};
use tokio_postgres::types::Type;

use crate::{PostgresStore, column, millis};

/// How often a waiter that is not first in line asks again.
const POLL: Duration = Duration::from_millis(500);

/// A waiter that has not asked for this long has given up its place.
const STALE: Duration = Duration::from_secs(5);

/// An [`IdentifyQueue`] shared through Postgres: shards of one bot in
/// several processes identify at most once per bucket every five seconds
/// between them, in the order they asked, timed by the server's clock.
///
/// Every process must use the same `max_concurrency` (from Discord's
/// `GET /gateway/bot`) and a store with the same
/// [schema](crate::PostgresStoreBuilder::schema).
///
/// Each bucket is a row that a waiter locks for the length of one
/// statement; the waiters are rows ordered by ticket. A waiter asks the
/// server again every half second while others are ahead of it. Dropping
/// the future of [`acquire`](IdentifyQueue::acquire) gives up its place
/// after at most five seconds, when the server notices it stopped asking.
///
/// # Examples
///
/// ```no_run
/// # async fn demo(store: rda_postgres::PostgresStore, clock: std::sync::Arc<dyn rda_base::time::Clock>) -> Result<(), rda_store::identify::IdentifyError> {
/// use rda_postgres::PostgresIdentifyQueue;
/// use rda_store::identify::IdentifyQueue;
///
/// let queue = PostgresIdentifyQueue::new(store, clock, 1);
/// queue.acquire(0).await?; // shard 0 may IDENTIFY now
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct PostgresIdentifyQueue {
    store: PostgresStore,
    clock: Arc<dyn Clock>,
    buckets: u16,
}

impl PostgresIdentifyQueue {
    /// A queue for a bot with `max_concurrency` identify buckets (at least
    /// one), waiting on `clock`.
    pub fn new(store: PostgresStore, clock: Arc<dyn Clock>, max_concurrency: u16) -> Self {
        Self {
            store,
            clock,
            buckets: max_concurrency.max(1),
        }
    }

    /// One turn: the waiter's ticket and how long it has to wait (zero
    /// when it may identify now).
    async fn ask(
        &self,
        bucket: u32,
        ticket: Option<i64>,
    ) -> Result<(i64, Duration), IdentifyError> {
        let bucket = i32::try_from(bucket).unwrap_or(i32::MAX);
        let (interval, stale, poll) = (millis(IDENTIFY_INTERVAL), millis(STALE), millis(POLL));
        let now = self.store.now_param();
        let row = self
            .store
            .query_opt(
                "SELECT ticket, wait_ms FROM {s}.identify($1, $2, $3, $4, $5, $6)",
                &[
                    (&bucket, Type::INT4),
                    (&ticket, Type::INT8),
                    (&interval, Type::INT8),
                    (&stale, Type::INT8),
                    (&poll, Type::INT8),
                    (&now, Type::INT8),
                ],
            )
            .await
            .map_err(|error| IdentifyError::new(error.to_string()))?;
        let fail = |error: rda_store::StoreError| IdentifyError::new(error.to_string());
        let ticket: i64 = column(row.as_ref(), 0, "identify").map_err(fail)?;
        let wait: i64 = column(row.as_ref(), 1, "identify").map_err(fail)?;
        let wait = Duration::from_millis(u64::try_from(wait).unwrap_or(0));
        Ok((ticket, wait))
    }
}

impl IdentifyQueue for PostgresIdentifyQueue {
    fn acquire(&self, shard: u32) -> BoxFuture<'_, Result<(), IdentifyError>> {
        Box::pin(async move {
            // discord: discord-api-docs developers/events/gateway.mdx,
            // "Max Concurrency": rate_limit_key = shard_id % max_concurrency.
            let bucket = shard % u32::from(self.buckets);
            let mut ticket = None;
            loop {
                let (mine, wait) = self.ask(bucket, ticket).await?;
                if wait.is_zero() {
                    return Ok(());
                }
                ticket = Some(mine);
                self.clock.sleep(wait.min(POLL)).await;
            }
        })
    }
}

impl fmt::Debug for PostgresIdentifyQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PostgresIdentifyQueue")
            .field("store", &self.store)
            .field("buckets", &self.buckets)
            .finish_non_exhaustive()
    }
}

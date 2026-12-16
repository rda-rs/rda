//! Refusing replayed interaction requests across processes and Worker
//! isolates: [`ReplayStore`].

use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_model::id::InteractionId;
use rda_store::kv::Expect;
use rda_store::{StoreError, StoreErrorKind};

use crate::store::Store;

/// Where an [`HttpBot`](super::HttpBot) remembers the interaction IDs it
/// has received, so a replayed request is refused by every replica, not
/// only by the process (or Cloudflare Worker isolate) that saw the
/// original.
///
/// Every bot refuses replays it has seen itself. Discord's signature only
/// covers the timestamp and the body, so a captured request verifies again
/// for as long as its timestamp is within the signature window; a replay
/// sent to another replica within that window would run the interaction a
/// second time. With a replay store set
/// ([`HttpBotBuilder::replay_store`](super::HttpBotBuilder::replay_store)),
/// each interaction ID is also recorded there and a request whose ID is
/// already recorded gets an empty `200` and runs nothing.
///
/// Implemented for [`Store`]: any key-value backend (Redis, Postgres, a
/// local file, or the in-process memory store) through a compare-and-set
/// write with a time to live. On Cloudflare Workers, use
/// `rda::workers::D1ReplayStore` (feature `worker-09`).
///
/// # Errors and availability
///
/// When the store fails, or has not answered
/// [`REPLAY_STORE_TIMEOUT`](super::REPLAY_STORE_TIMEOUT) (500 ms) after
/// the request arrived, the request is handled anyway (after the local
/// check) and a warning is logged: refusing every interaction while a
/// shared store is down would take the whole bot down, waiting for a
/// stalled one would make every interaction miss Discord's three
/// seconds, and the signature window still bounds the risk. A call that
/// timed out is dropped, so its record may or may not have been written.
pub trait ReplayStore: MaybeSend + MaybeSync + 'static {
    /// Records interaction `id` for `window` and returns whether it was
    /// new: `false` when it was recorded before and that record has not
    /// expired.
    ///
    /// Must be atomic across every replica that uses the store: of several
    /// concurrent calls for one ID, exactly one returns `true`.
    ///
    /// # Errors
    ///
    /// The store's error; the bot then handles the request (see the
    /// [trait docs](Self#errors-and-availability)).
    fn first_time(
        &self,
        id: InteractionId,
        window: Duration,
    ) -> BoxFuture<'_, Result<bool, StoreError>>;
}

/// The key under which [`Store`] records an interaction ID.
fn key(id: InteractionId) -> String {
    format!("rda:interaction:{}", id.get())
}

impl ReplayStore for Store {
    fn first_time(
        &self,
        id: InteractionId,
        window: Duration,
    ) -> BoxFuture<'_, Result<bool, StoreError>> {
        Box::pin(async move {
            let written = self
                .kv()
                .put(&key(id), Vec::new(), Some(window), Expect::Absent)
                .await;
            match written {
                Ok(_) => Ok(true),
                Err(error) if error.kind() == StoreErrorKind::Conflict => Ok(false),
                Err(error) => Err(error),
            }
        })
    }
}

/// The SQL of the D1 replay store of `rda::workers`, here so its logic is
/// tested on every target.
#[cfg(any(test, all(feature = "worker-09", target_arch = "wasm32")))]
// Test builds without the Postgres store run no SQL, so only `is_new` is
// used there.
#[cfg_attr(test, allow(dead_code))]
pub(crate) mod d1 {
    /// Creates the table (and its expiry index) if it is missing.
    pub(crate) const SCHEMA: &str = "\
CREATE TABLE IF NOT EXISTS rda_interactions (\
id TEXT PRIMARY KEY NOT NULL, expires_at INTEGER NOT NULL) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS rda_interactions_expiry ON rda_interactions (expires_at);";

    /// Records an ID: `?1` the ID, `?2` its expiry and `?3` now (Unix
    /// milliseconds). Inserts a new row, or takes over a row whose expiry
    /// has passed; a live row is left alone, so the statement changes one
    /// row exactly when the ID is new. SQLite runs it atomically.
    pub(crate) const RECORD: &str = "\
INSERT INTO rda_interactions (id, expires_at) VALUES (?1, ?2) \
ON CONFLICT (id) DO UPDATE SET expires_at = excluded.expires_at \
WHERE rda_interactions.expires_at <= ?3";

    /// Deletes up to 100 expired rows: `?1` now. Run now and then, so the
    /// table holds about one signature window of IDs.
    pub(crate) const PURGE: &str = "\
DELETE FROM rda_interactions WHERE id IN \
(SELECT id FROM rda_interactions WHERE expires_at <= ?1 LIMIT 100)";

    /// Whether the record statement reported a new ID, from its count of
    /// changed rows.
    ///
    /// # Errors
    ///
    /// An unavailable [`StoreError`](rda_store::StoreError) when D1
    /// returned no count: whether the ID is new is unknown, and taking it
    /// as seen would drop every interaction. The bot then handles the
    /// request after its local check, as for any store failure.
    pub(crate) fn is_new(changes: Option<usize>) -> Result<bool, rda_store::StoreError> {
        match changes {
            Some(changes) => Ok(changes == 1),
            None => Err(rda_store::StoreError::unavailable(
                "D1 returned no count of changed rows for the replay record",
            )),
        }
    }

    /// Whether a D1 error means the table does not exist yet.
    pub(crate) fn is_missing_table(message: &str) -> bool {
        message.contains("no such table")
    }

    /// Whether this request also purges expired rows: about one in 16,
    /// chosen by the low bits of the interaction ID's timestamp (its
    /// increment bits are mostly zero on a quiet bot).
    pub(crate) fn purges(id: u64) -> bool {
        (id >> 22) & 0xf == 0
    }
}

#[cfg(test)]
mod tests;

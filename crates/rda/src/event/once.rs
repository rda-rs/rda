//! Doing something once per event, however often the event arrives.

use std::future::Future;
use std::time::Duration;

use rda_model::gateway::DedupKey;
use rda_store::Expect;

use super::EventCtx;
use crate::error::{Error, Result};
use crate::store::Store;

/// How long [`EventCtx::once`] remembers that something was done: 24
/// hours. An event comes again within minutes after a restart, or, behind a
/// broker, as soon as another worker takes over.
pub const ONCE_WINDOW: Duration = Duration::from_secs(24 * 60 * 60);

/// The store key for the work `name` on the event `event`.
fn store_key(name: &str, event: DedupKey) -> String {
    format!("rda:once:{event}:{name}")
}

impl EventCtx {
    /// The key of this event: the same each time the event arrives, also
    /// after a restart or in another worker, and different for every other
    /// event. `None` for an event the client made itself (such as
    /// [`Shutdown`](super::Shutdown) or
    /// [`ShardDisconnected`](super::ShardDisconnected)), which never
    /// arrives twice.
    ///
    /// Most handlers want [`once`](Self::once) instead. Use the key to do
    /// it in a database of your own: write its text into a unique column,
    /// in the same transaction as the change. Then not even a crash in the
    /// middle can apply the change twice or lose it.
    ///
    /// ```ignore
    /// .on(async |reaction: ReactionAdd, ctx: EventCtx, State(db): State<Db>| {
    ///     if let Some(key) = ctx.dedup_key() {
    ///         // INSERT INTO votes (event, ..) VALUES ($1, ..) ON CONFLICT DO NOTHING
    ///         db.count_vote(&key.to_string(), &reaction).await?;
    ///     }
    ///     Ok(())
    /// })
    /// ```
    pub fn dedup_key(&self) -> Option<DedupKey> {
        self.dedup
    }

    /// Runs `work` once for this event, even if the event arrives again
    /// after a restart or in another worker. Returns what `work` returned,
    /// or `None` when it was done before and did not run.
    ///
    /// `name` says what is done, so one event can have several steps; give
    /// each its own name, and keep the name when you change the code. The
    /// record is kept in the bot's store for [`ONCE_WINDOW`]. For it to
    /// survive a restart the store must too: a [`Store`] in memory only
    /// helps within one process.
    ///
    /// The record is written when `work` is done. So
    ///
    /// - if `work` fails, nothing is recorded, and it runs again should the
    ///   event arrive again (RDA does not repeat the event for that);
    /// - if the process dies after the work and before the record, the work
    ///   is repeated. That gap is a few milliseconds; where even this is
    ///   too much, use [`dedup_key`](Self::dedup_key) with a transaction;
    /// - if two workers handle the event at the same moment, both run the
    ///   work, because neither finds the record of the other. That happens
    ///   behind a broker, when a worker that lost touch is still at it while
    ///   the next one takes over; here too, a transaction helps;
    /// - if the store cannot take the record, a warning is logged and the
    ///   result returned, since the work *is* done.
    ///
    /// Each use reads and writes the store once, so keep it for work that
    /// must not be repeated (money, counters, messages) rather than every
    /// message of a busy server. An event the client made itself has no
    /// key: its work always runs, and needs no store.
    ///
    /// # Errors
    ///
    /// The error of `work`. An internal error when the client has no store
    /// (add one with [`ClientBuilder::store`](crate::client::ClientBuilder::store)),
    /// and the store's error when it cannot be read: `work` does not run
    /// then, because it may have been done.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// # async fn add_points(_: UserId, _: u32) -> Result<u32> { Ok(5) }
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder.on(async |message: MessageCreate, ctx: EventCtx| {
    ///     let author = message.author.id;
    ///     ctx.once("points", async || add_points(author, 5).await).await?;
    ///     Ok(())
    /// })
    /// # }
    /// ```
    pub async fn once<T, F, Fut>(&self, name: &str, work: F) -> Result<Option<T>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T>>,
    {
        let Some(event) = self.dedup else {
            return work().await.map(Some);
        };
        let store = self.state::<Store>().map_err(|_| {
            Error::internal(
                "`EventCtx::once` needs a store to remember what was done: give the client one \
                 with `ClientBuilder::store`",
            )
        })?;
        let key = store_key(name, event);
        if store.kv().get(&key).await?.is_some() {
            tracing::debug!(work = name, "the work for this event was done before");
            return Ok(None);
        }
        let value = work().await?;
        let recorded = store
            .kv()
            .put(&key, Vec::new(), Some(ONCE_WINDOW), Expect::Any)
            .await;
        if let Err(error) = recorded {
            tracing::warn!(
                work = name,
                %error,
                "the work for an event is done but could not be recorded; if the event arrives \
                 again, it is repeated"
            );
        }
        Ok(Some(value))
    }
}

#[cfg(test)]
mod tests {
    use rda_model::gateway::SessionHash;

    use super::*;

    #[test]
    fn the_key_of_a_piece_of_work_stays_the_same() {
        // With another key, an event that comes again after an update is
        // worked on a second time.
        let event = DedupKey::Seq {
            shard: 2,
            session: SessionHash::new(0xabc),
            seq: 41,
        };
        let known = "rda:once:2-0000000000000abc-41:points";
        assert_eq!(store_key("points", event), known);
    }
}

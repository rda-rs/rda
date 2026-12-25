//! Telling a repeated gateway event from a new one.
//!
//! Discord and RDA deliver an event *at least* once: after a restart that
//! resumed a session, and behind a broker after a worker stopped, an event
//! may arrive that a handler already saw. A [`DedupKey`] is the same for
//! every delivery of one event and different for every other event, so a
//! handler can record it together with its effect and skip the repeat.

use std::fmt;

/// A key that names one gateway event: the same each time the event is
/// delivered, before and after a restart and in every process, and
/// different for any other event.
///
/// Event handlers get it from `EventCtx::dedup_key` of the `rda` crate, and
/// most only need `EventCtx::once`, which keeps the keys in the bot's
/// store. Use the key itself to record an event in a database of your own,
/// for example as a unique column written in the same transaction as the
/// change the event caused: then even a crash between the two cannot repeat
/// or lose it.
///
/// The [`Display`](fmt::Display) form is short text without spaces that
/// stays the same in later versions, so it may be stored. Store it as an
/// opaque string rather than reading it apart. An event is delivered again
/// within minutes (a restart) or, behind a broker, within the broker's
/// retention, so stored keys can be deleted after a day or so.
///
/// The key names the *delivery on one session*, not what happened: two
/// reactions added, removed and added again are three events with three
/// keys, even where their contents are equal.
///
/// # Examples
///
/// ```
/// use rda_model::gateway::{DedupKey, SessionHash};
///
/// let key = DedupKey::Seq { shard: 3, session: SessionHash::new(0xfeed), seq: 42 };
/// assert_eq!(key.to_string(), "3-000000000000feed-42");
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum DedupKey {
    /// An event of a gateway session, by its place in the session. Discord
    /// numbers the events of a session, and sends an event it repeats after
    /// a resume with the same number.
    // discord: developers/events/gateway.mdx, "Resuming" (missed events are
    // replayed in order) and "Payload structure" (the sequence number `s`).
    Seq {
        /// The shard the session belongs to.
        shard: u32,
        /// Which session, without revealing its ID.
        session: SessionHash,
        /// The event's sequence number in the session.
        seq: u64,
    },
}

impl fmt::Display for DedupKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Seq {
                shard,
                session,
                seq,
            } => write!(f, "{shard}-{session}-{seq}"),
        }
    }
}

/// A gateway session, named by a hash of its ID.
///
/// Together with the bot's token a session ID lets anyone resume the
/// session, so it does not belong in logs or in keys of a store. The hash
/// tells sessions apart just as well and cannot be turned back. The same
/// session has the same hash in every process and version.
///
/// Its [`Display`](fmt::Display) form is 16 hexadecimal digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionHash(u64);

impl SessionHash {
    /// A hash with the value `hash`. The gateway client computes the hashes
    /// of real sessions; make one yourself only in tests, or to read back a
    /// stored [`get`](Self::get).
    pub const fn new(hash: u64) -> Self {
        Self(hash)
    }

    /// The hash as a number.
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for SessionHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}", self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_form_tells_events_apart_and_is_fixed() {
        let key = |shard, session, seq| {
            DedupKey::Seq {
                shard,
                session: SessionHash::new(session),
                seq,
            }
            .to_string()
        };
        // Stored by bots: this text must never change.
        assert_eq!(key(0, u64::MAX, 1), "0-ffffffffffffffff-1");
        assert_ne!(key(1, 1, 11), key(11, 1, 1));
        assert_ne!(key(1, 1, 1), key(1, 2, 1));
    }
}

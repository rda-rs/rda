//! [`Overlap`]: drops the dispatches that two generations of shards both
//! receive while they run side by side.
//!
//! When a bot is resharded without downtime, a new generation of shards
//! (with the new shard count) connects while the old one still runs, and
//! for a while every event reaches the bot twice: once through the old
//! shard of its guild and once through the new one. Give both generations'
//! shards the same [`Overlap`] as their [`FrameFilter`] and
//! [`open`](Overlap::open) it before the new generation connects: each
//! dispatch is then admitted once, from whichever generation delivers it
//! first, until the overlap is [closed](Overlap::close).
//!
//! Two frames are the same dispatch when their event name and `d` payload
//! are byte for byte equal: Discord serializes an event once and sends the
//! same payload to every session that receives it, while the sequence
//! numbers (`s`) differ between sessions. `READY` and `RESUMED` describe a
//! session and are always admitted.

use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::rt::{MaybeSend, MaybeSync};
use rda_base::time::{Clock, Mono};

use super::peek::peek;

/// How long [`Overlap`] remembers a dispatch by default.
pub const DEFAULT_OVERLAP_WINDOW: Duration = Duration::from_secs(30);

/// Decides whether a shard passes a dispatch frame on; see
/// [`ShardOptions::filter`](super::task::ShardOptions::filter).
///
/// [`admit`](Self::admit) runs on the shard's IO task for every dispatch
/// (opcode 0) frame, `INTERACTION_CREATE` included, after the session
/// counted it and before it goes to the event or interaction channel. It
/// must be quick and must never block. A refused frame is dropped as
/// handled: its sequence number completes.
pub trait FrameFilter: std::fmt::Debug + MaybeSend + MaybeSync + 'static {
    /// Whether `shard` passes `frame` (the whole decompressed frame) on.
    fn admit(&self, shard: u32, frame: &[u8]) -> bool;
}

/// A window of recently admitted dispatches, shared by two generations of
/// shards; see the [module docs](self). Cheap to clone: clones share the
/// window.
#[derive(Clone)]
pub struct Overlap {
    inner: Arc<Inner>,
}

struct Inner {
    clock: Arc<dyn Clock>,
    window: Duration,
    /// Whether the overlap is open; read on every frame without the lock.
    open: AtomicBool,
    /// Whether cache positions are off; see [`Overlap::unordered`].
    unordered: Arc<AtomicBool>,
    seen: Mutex<Seen>,
}

#[derive(Default)]
struct Seen {
    /// When each remembered dispatch was admitted, by key.
    keys: HashMap<u64, Mono>,
    /// The keys in admission order, to forget them after the window.
    order: VecDeque<(Mono, u64)>,
}

impl Overlap {
    /// A closed overlap that remembers dispatches for `window` once open
    /// (at least one second; [`DEFAULT_OVERLAP_WINDOW`] is a good choice).
    /// The window must cover how far one generation's connection may lag
    /// behind the other's.
    pub fn new(clock: Arc<dyn Clock>, window: Duration) -> Self {
        Self {
            inner: Arc::new(Inner {
                clock,
                window: window.max(Duration::from_secs(1)),
                open: AtomicBool::new(false),
                unordered: Arc::new(AtomicBool::new(false)),
                seen: Mutex::default(),
            }),
        }
    }

    /// Starts deduplicating: from now on each dispatch is admitted once
    /// within the window. Also turns cache positions off (see
    /// [`unordered`](Self::unordered)).
    pub fn open(&self) {
        self.inner.unordered.store(true, Ordering::Release);
        self.inner.open.store(true, Ordering::Release);
    }

    /// Stops deduplicating, forgets every remembered dispatch and turns
    /// cache positions back on. Close it once the old generation is gone
    /// and the window has passed since, so the new generation's late
    /// copies of what the old one delivered are still dropped.
    pub fn close(&self) {
        self.inner.open.store(false, Ordering::Release);
        let mut seen = lock(&self.inner.seen);
        seen.keys = HashMap::new();
        seen.order = VecDeque::new();
        drop(seen);
        self.inner.unordered.store(false, Ordering::Release);
    }

    /// Whether the overlap is open.
    pub fn is_open(&self) -> bool {
        self.inner.open.load(Ordering::Acquire)
    }

    /// How many dispatches the overlap remembers right now.
    pub fn remembered(&self) -> usize {
        lock(&self.inner.seen).keys.len()
    }

    /// The flag that is set while the overlap is open: give it to the
    /// processing stages of both generations with
    /// [`Stages::unordered_while`](crate::pipeline::process::Stages::unordered_while).
    ///
    /// The two generations' sessions number their events independently,
    /// so while both run, their cache positions cannot be compared: an
    /// event admitted from the old generation would look older than
    /// anything the new one applied, and be skipped by the cache. While
    /// the flag is set, events apply to the cache in the order they are
    /// admitted instead.
    pub fn unordered(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.inner.unordered)
    }
}

impl FrameFilter for Overlap {
    fn admit(&self, _shard: u32, frame: &[u8]) -> bool {
        if !self.inner.open.load(Ordering::Acquire) {
            return true;
        }
        let Some(key) = key(frame) else {
            return true;
        };
        let now = self.inner.clock.mono();
        let mut seen = lock(&self.inner.seen);
        // Forget what left the window.
        while let Some(&(at, old)) = seen.order.front() {
            if now.saturating_duration_since(at) < self.inner.window {
                break;
            }
            seen.order.pop_front();
            if seen.keys.get(&old) == Some(&at) {
                seen.keys.remove(&old);
            }
        }
        if seen.keys.contains_key(&key) {
            return false;
        }
        seen.keys.insert(key, now);
        seen.order.push_back((now, key));
        true
    }
}

impl std::fmt::Debug for Overlap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Overlap")
            .field("window", &self.inner.window)
            .field("open", &self.is_open())
            .field("remembered", &self.remembered())
            .finish_non_exhaustive()
    }
}

/// The key of a dispatch frame: a hash of its event name and payload;
/// `None` for a frame that is never deduplicated.
fn key(frame: &[u8]) -> Option<u64> {
    let envelope = peek(frame).ok()?;
    let name = envelope.event_name(frame)?;
    // discord: discord-api-docs developers/events/gateway.mdx: READY and
    // RESUMED belong to one session.
    if name == b"READY" || name == b"RESUMED" {
        return None;
    }
    let data = envelope.data(frame).unwrap_or_default();
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    data.hash(&mut hasher);
    Some(hasher.finish())
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use rda_base::time::Wall;
    use rda_rt::test::TestClock;

    use super::*;

    fn clock() -> TestClock {
        TestClock::new(Wall::from_unix_millis(0))
    }

    fn frame(t: &str, s: u64, d: &str) -> Vec<u8> {
        format!(r#"{{"op":0,"t":"{t}","s":{s},"d":{d}}}"#).into_bytes()
    }

    #[tokio::test(start_paused = true)]
    async fn each_dispatch_is_admitted_once_while_open() {
        let clock = clock();
        let overlap = Overlap::new(Arc::new(clock.clone()), Duration::from_secs(30));
        let message = |s| frame("MESSAGE_CREATE", s, r#"{"id":"1","content":"hi"}"#);
        assert!(overlap.admit(0, &message(5)) && overlap.admit(0, &message(5)));
        overlap.open();
        assert!(overlap.unordered().load(Ordering::Acquire));
        assert!(
            overlap.admit(3, &message(900)),
            "first from the old generation"
        );
        assert!(!overlap.admit(1, &message(7)), "the new generation's copy");
        let other = frame("MESSAGE_CREATE", 8, r#"{"id":"2","content":"hi"}"#);
        assert!(overlap.admit(1, &other));
        let ready = frame("READY", 1, r#"{"session_id":"a"}"#);
        assert!(overlap.admit(1, &ready) && overlap.admit(1, &ready));
        assert_eq!(overlap.remembered(), 2);

        clock.advance(Duration::from_secs(31)).await;
        assert!(overlap.admit(2, &message(9)), "forgotten after the window");
        overlap.close();
        assert_eq!(overlap.remembered(), 0);
        assert!(!overlap.unordered().load(Ordering::Acquire));
        assert!(overlap.admit(2, &message(9)) && overlap.admit(2, &message(9)));
    }

    #[tokio::test(start_paused = true)]
    async fn frames_without_a_readable_envelope_pass() {
        let overlap = Overlap::new(Arc::new(clock()), Duration::ZERO);
        overlap.open();
        assert!(overlap.admit(0, b"not json") && overlap.admit(0, b"not json"));
    }
}

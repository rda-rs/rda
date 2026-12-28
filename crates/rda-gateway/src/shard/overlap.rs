//! [`Overlap`]: drops the dispatches that two generations of shards both
//! receive while they run side by side.
//!
//! Not part of the public API: the other crates of RDA use it, and it may
//! change in any release.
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
//!
//! An event can also really happen twice with the same payload: a reaction
//! that is added, removed and added again has no time or ID that differs.
//! So each generation gets its own filter
//! ([`Overlap::generation`]), and the second time a payload comes *from the
//! same generation* it is another dispatch, matched with the second one of
//! the other generation. One case is left where a real event is dropped: when
//! only the old generation received the first event, just before the new
//! shard connected, and the same payload comes again within the window, the
//! new generation's first copy is taken for a repeat. The [`Overlap`] itself is a filter too, which
//! cannot tell the generations apart and admits a payload once per window.

use std::collections::{HashMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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

    /// `shard` lost its connection, or stopped. Runs on the shard's IO task
    /// like [`admit`](Self::admit), so the two arrive in the order things
    /// happened: the `READY` or `RESUMED` of a later connection comes after
    /// this call. Does nothing by default.
    fn disconnected(&self, shard: u32) {
        let _ = shard;
    }
}

/// The filter of one generation of shards sharing an [`Overlap`]; made with
/// [`Overlap::generation`]. Give clones of it to all shards of the
/// generation.
#[derive(Clone, Debug)]
pub struct OverlapGeneration {
    overlap: Overlap,
    /// Tells the generations of an overlap apart.
    number: u64,
}

impl FrameFilter for OverlapGeneration {
    fn admit(&self, _shard: u32, frame: &[u8]) -> bool {
        self.overlap.admit_from(Some(self.number), frame)
    }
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
    /// The number of the next generation.
    generations: AtomicU64,
}

#[derive(Default)]
struct Seen {
    /// The remembered dispatches, by key.
    keys: HashMap<u64, Remembered>,
    /// The keys in the order they were seen, to forget them after the
    /// window.
    order: VecDeque<(Mono, u64)>,
}

/// A payload seen within the window.
struct Remembered {
    /// When it was last seen.
    at: Mono,
    /// How many dispatches with it were admitted.
    admitted: u32,
    /// How many each generation delivered; two generations at most in
    /// practice.
    delivered: Vec<(u64, u32)>,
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
                generations: AtomicU64::new(0),
            }),
        }
    }

    /// The filter of a new generation of shards. Every generation that
    /// shares the overlap needs its own, for all of its shards, so that an
    /// event that happens twice is told from the other generation's copy of
    /// the first one; see the [module docs](self).
    pub fn generation(&self) -> OverlapGeneration {
        OverlapGeneration {
            overlap: self.clone(),
            number: self.inner.generations.fetch_add(1, Ordering::Relaxed),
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
        self.admit_from(None, frame)
    }
}

impl Overlap {
    /// Whether `frame`, delivered by `generation` (`None` when that is not
    /// known), is a dispatch that no other generation delivered yet.
    fn admit_from(&self, generation: Option<u64>, frame: &[u8]) -> bool {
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
            if seen.keys.get(&old).is_some_and(|entry| entry.at == at) {
                seen.keys.remove(&old);
            }
        }
        seen.order.push_back((now, key));
        let entry = seen.keys.entry(key).or_insert(Remembered {
            at: now,
            admitted: 0,
            delivered: Vec::new(),
        });
        entry.at = now;
        // The n-th time from this generation is the n-th from the other.
        let time = match generation {
            None => 1,
            Some(generation) => {
                let known = entry.delivered.iter().position(|(of, _)| *of == generation);
                let place = known.unwrap_or_else(|| {
                    entry.delivered.push((generation, 0));
                    entry.delivered.len() - 1
                });
                entry.delivered[place].1 += 1;
                entry.delivered[place].1
            }
        };
        if time <= entry.admitted {
            return false;
        }
        entry.admitted = time;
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
    async fn an_event_that_happens_twice_is_admitted_twice() {
        let overlap = Overlap::new(Arc::new(clock()), Duration::from_secs(30));
        let (old, new) = (overlap.generation(), overlap.generation());
        overlap.open();
        let add = |s| frame("MESSAGE_REACTION_ADD", s, r#"{"message_id":"1"}"#);
        let remove = |s| frame("MESSAGE_REACTION_REMOVE", s, r#"{"message_id":"1"}"#);
        assert!(old.admit(0, &add(1)) && !new.admit(2, &add(1)));
        assert!(new.admit(2, &remove(2)) && !old.admit(0, &remove(2)));
        // Added again: another dispatch, whichever copy comes first.
        assert!(new.admit(2, &add(3)) && !old.admit(0, &add(3)));
        assert!(old.admit(0, &add(4)) && !new.admit(2, &add(4)));
    }

    #[tokio::test(start_paused = true)]
    async fn frames_without_a_readable_envelope_pass() {
        let overlap = Overlap::new(Arc::new(clock()), Duration::ZERO);
        overlap.open();
        assert!(overlap.admit(0, b"not json") && overlap.admit(0, b"not json"));
    }
}

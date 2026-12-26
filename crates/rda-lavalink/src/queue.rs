//! A simple track queue for one guild.
//!
//! Lavalink plays one track at a time; what comes next is up to the bot.
//! [`Queue`] holds the upcoming tracks and decides, when a track ends, which
//! one to play next, honouring a [`Repeat`] mode and Lavalink's
//! [`may_start_next`](TrackEndReason::may_start_next) rule. It is plain
//! data: keep one per guild (for example in a map in your state) and call
//! [`Queue::advance`] from your `TrackEnd` event handler.
//!
//! A [`Player`](crate::Player) has a queue of its own that does this for
//! you ([`Player::enqueue`](crate::Player::enqueue)). Use [`Queue`] when the
//! bot decides by itself what comes next.
//!
//! # Examples
//!
//! ```
//! use rda_lavalink::model::{Track, TrackEndReason};
//! use rda_lavalink::queue::{Queue, Repeat};
//!
//! # fn track(title: &str) -> Track {
//! #     serde_json::from_value(serde_json::json!({
//! #         "encoded": title, "info": {"identifier": title, "title": title}
//! #     })).unwrap()
//! # }
//! let mut queue = Queue::new();
//! queue.push(track("first"));
//! queue.push(track("second"));
//!
//! // Nothing plays yet: start the first track.
//! let playing = queue.advance(None, &TrackEndReason::Finished).unwrap();
//! assert_eq!(playing.info.title, "first");
//!
//! // On `TrackEnd { reason: Finished, .. }`:
//! let next = queue.advance(Some(&playing), &TrackEndReason::Finished).unwrap();
//! assert_eq!(next.info.title, "second");
//!
//! queue.set_repeat(Repeat::Track);
//! let again = queue.advance(Some(&next), &TrackEndReason::Finished).unwrap();
//! assert_eq!(again.info.title, "second");
//! ```

use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};

use crate::model::message::TrackEndReason;
use crate::model::track::Track;

/// What happens when a track finishes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Repeat {
    /// Play the queue once.
    #[default]
    Off,
    /// Play the same track again.
    Track,
    /// Put the finished track at the end of the queue.
    Queue,
}

/// The upcoming tracks of one guild; see the [module](self).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Queue {
    tracks: VecDeque<Track>,
    repeat: Repeat,
}

impl Queue {
    /// An empty queue without repeat.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a track at the end.
    pub fn push(&mut self, track: Track) {
        self.tracks.push_back(track);
    }

    /// Adds tracks at the end, in order (such as a playlist).
    pub fn extend(&mut self, tracks: impl IntoIterator<Item = Track>) {
        self.tracks.extend(tracks);
    }

    /// Adds a track to play next.
    pub fn push_front(&mut self, track: Track) {
        self.tracks.push_front(track);
    }

    /// Takes the next track, ignoring the repeat mode (for a "skip"
    /// command: play what it returns).
    pub fn pop(&mut self) -> Option<Track> {
        self.tracks.pop_front()
    }

    /// Removes the track at `index` (0 is the next one).
    pub fn remove(&mut self, index: usize) -> Option<Track> {
        self.tracks.remove(index)
    }

    /// Puts `track` at `index` (0 is the next one), or at the end when there
    /// are not that many.
    pub fn insert(&mut self, index: usize, track: Track) {
        self.tracks.insert(index.min(self.tracks.len()), track);
    }

    /// Moves the track at `from` so that it is at `to` afterwards (0 is the
    /// next one), or at the end when there are not that many. Returns the
    /// track, or `None` when there is none at `from`.
    pub fn move_to(&mut self, from: usize, to: usize) -> Option<Track> {
        let track = self.tracks.remove(from)?;
        self.insert(to, track.clone());
        Some(track)
    }

    /// Puts the upcoming tracks in a random order.
    pub fn shuffle(&mut self) {
        // Seeded by the operating system: a random sort key per place.
        let random = RandomState::new();
        let mut place = 0_u64;
        self.tracks.make_contiguous().sort_by_cached_key(|_| {
            place += 1;
            random.hash_one(place)
        });
    }

    /// Removes every upcoming track.
    pub fn clear(&mut self) {
        self.tracks.clear();
    }

    /// The number of upcoming tracks.
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// Whether no track is waiting.
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// The upcoming tracks, next first.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = &Track> {
        self.tracks.iter()
    }

    /// The repeat mode.
    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    /// Sets the repeat mode.
    pub fn set_repeat(&mut self, repeat: Repeat) {
        self.repeat = repeat;
    }

    /// The track to play after `ended` ended for `reason`; `None` when
    /// nothing should start. Pass `None` for `ended` to start the queue
    /// when nothing plays.
    ///
    /// After a stop or a replacement (`may_start_next` is false) nothing
    /// starts: the code that stopped the track decides. A track that
    /// failed to load is not repeated. Otherwise [`Repeat::Track`] returns
    /// the same track, [`Repeat::Queue`] puts it at the end before taking
    /// the next one, and [`Repeat::Off`] takes the next one.
    pub fn advance(&mut self, ended: Option<&Track>, reason: &TrackEndReason) -> Option<Track> {
        let Some(ended) = ended else {
            return self.tracks.pop_front();
        };
        if !reason.may_start_next() {
            return None;
        }
        let finished = *reason == TrackEndReason::Finished;
        match self.repeat {
            Repeat::Track if finished => return Some(ended.clone()),
            Repeat::Queue if finished => self.tracks.push_back(ended.clone()),
            _ => {}
        }
        self.tracks.pop_front()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::fixtures::track_json;

    fn track(title: &str) -> Track {
        serde_json::from_value(track_json(title)).unwrap()
    }

    fn titles(queue: &Queue) -> Vec<String> {
        queue.iter().map(|track| track.info.title.clone()).collect()
    }

    #[test]
    fn tracks_are_inserted_moved_and_shuffled() {
        let mut queue = Queue::new();
        queue.extend([track("a"), track("b"), track("c")]);
        queue.insert(1, track("x"));
        queue.insert(99, track("last"));
        assert_eq!(titles(&queue), ["a", "x", "b", "c", "last"]);
        assert_eq!(queue.move_to(4, 0).unwrap().info.title, "last");
        assert_eq!(queue.move_to(1, 99).unwrap().info.title, "a");
        assert_eq!(titles(&queue), ["last", "x", "b", "c", "a"]);
        assert!(queue.move_to(5, 0).is_none());

        queue.clear();
        queue.extend((10..60).map(|n| track(&n.to_string())));
        let before = titles(&queue);
        queue.shuffle();
        let mut after = titles(&queue);
        assert_ne!(after, before);
        after.sort();
        assert_eq!(after, before);
    }

    #[test]
    fn plays_in_order_and_stops_after_a_stop() {
        let mut queue = Queue::new();
        queue.extend([track("a"), track("b")]);
        queue.push_front(track("first"));
        assert_eq!(titles(&queue), ["first", "a", "b"]);
        let first = queue.advance(None, &TrackEndReason::Finished).unwrap();
        assert!(
            queue
                .advance(Some(&first), &TrackEndReason::Stopped)
                .is_none()
        );
        assert!(
            queue
                .advance(Some(&first), &TrackEndReason::Replaced)
                .is_none()
        );
        let a = queue
            .advance(Some(&first), &TrackEndReason::LoadFailed)
            .unwrap();
        assert_eq!(a.info.title, "a");
        assert_eq!(queue.remove(0).unwrap().info.title, "b");
        assert!(queue.is_empty());
        assert!(queue.advance(Some(&a), &TrackEndReason::Finished).is_none());
    }

    #[test]
    fn repeats_the_track_or_the_queue() {
        let mut queue = Queue::new();
        queue.extend([track("a"), track("b")]);
        queue.set_repeat(Repeat::Queue);
        let a = queue.pop().unwrap();
        let b = queue.advance(Some(&a), &TrackEndReason::Finished).unwrap();
        assert_eq!(b.info.title, "b");
        assert_eq!(titles(&queue), ["a"]);
        let again = queue.advance(Some(&b), &TrackEndReason::Finished).unwrap();
        assert_eq!(again.info.title, "a");

        queue.set_repeat(Repeat::Track);
        assert_eq!(queue.repeat(), Repeat::Track);
        let same = queue
            .advance(Some(&again), &TrackEndReason::Finished)
            .unwrap();
        assert_eq!(same.info.title, "a");
        // A failed track is not repeated.
        let next = queue
            .advance(Some(&same), &TrackEndReason::LoadFailed)
            .unwrap();
        assert_eq!(next.info.title, "b");
        queue.clear();
        assert_eq!(queue.len(), 0);
    }
}

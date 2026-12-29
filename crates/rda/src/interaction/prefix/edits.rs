//! Edit tracking: running a prefix command again when its message is
//! edited, and editing the earlier answer instead of sending a new one.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::time::Mono;
use rda_model::id::{ChannelId, MessageId};

use crate::interaction::view::Views;
use crate::sync::Event;

/// How long and how many invocations edit tracking remembers; see
/// [`PrefixConfig::edit_tracking`](super::PrefixConfig::edit_tracking).
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use rda::interaction::prefix::EditTracking;
///
/// let tracking = EditTracking::new(Duration::from_secs(120))
///     .capacity(256)
///     .track_deletion();
/// assert_eq!(tracking.window(), Duration::from_secs(120));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct EditTracking {
    window: Duration,
    capacity: usize,
    track_deletion: bool,
}

impl Default for EditTracking {
    /// Five minutes, 1000 invocations, answers kept when the invocation
    /// is deleted.
    fn default() -> Self {
        Self::new(Duration::from_secs(5 * 60))
    }
}

impl EditTracking {
    /// Re-runs commands whose message is edited within `window` of being
    /// sent; at most 1000 invocations are remembered.
    pub fn new(window: Duration) -> Self {
        Self {
            window,
            capacity: 1000,
            track_deletion: false,
        }
    }

    /// Remembers at most `capacity` invocations (at least one); when more
    /// arrive within the window, the oldest are forgotten first, and
    /// editing them no longer re-runs anything.
    pub fn capacity(mut self, capacity: usize) -> Self {
        self.capacity = capacity.max(1);
        self
    }

    /// Deletes the bot's answer when the invoking message is deleted within
    /// the window: by its user, by a moderator, or by a bot that clears the
    /// channel in bulk. The answers to messages deleted in bulk go in one
    /// request when the bot has Manage Messages, else one by one.
    pub fn track_deletion(self) -> Self {
        self.track_deletion_if(true)
    }

    /// Deletes the bot's answer with the invocation if `condition` is
    /// true, and keeps it if it is false, undoing an earlier
    /// [`track_deletion`](Self::track_deletion).
    pub fn track_deletion_if(mut self, condition: bool) -> Self {
        self.track_deletion = condition;
        self
    }

    /// How long after sending a message an edit re-runs its command.
    pub fn window(&self) -> Duration {
        self.window
    }

    /// How many invocations are remembered at most.
    pub fn max_tracked(&self) -> usize {
        self.capacity
    }

    /// Whether answers are deleted with their invocation.
    pub fn deletes_answers(&self) -> bool {
        self.track_deletion
    }
}

/// One remembered invocation: the text it had, and the bot's answer.
#[derive(Debug)]
pub(crate) struct Tracked {
    content: Mutex<String>,
    answer: Mutex<Option<(ChannelId, MessageId)>>,
    /// How many runs began.
    runs: AtomicU32,
    /// Notified when another run begins.
    began: Event,
    /// The Views opened by the runs so far, whose message the next run's
    /// answer replaces.
    views: Mutex<Vec<(Views, u64)>>,
    /// The commands that ran for it: the name and the subcommand path.
    ran: Mutex<Vec<(String, Vec<String>)>>,
}

/// One run of a remembered invocation. It is over when the command runs
/// again: what it still waits for on its answer must not take the clicks on
/// the next run's, nor edit that answer.
#[derive(Clone, Debug)]
pub(crate) struct Run {
    tracked: Arc<Tracked>,
    number: u32,
}

impl Run {
    /// Its number, from 0.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn number(&self) -> u32 {
        self.number
    }

    /// Whether a later run began.
    pub(crate) fn is_over(&self) -> bool {
        self.tracked.runs.load(Ordering::Acquire) > self.number + 1
    }

    /// Completes when a later run begins.
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) async fn over(&self) {
        while !self.is_over() {
            let began = self.tracked.began.listen();
            if self.is_over() {
                return;
            }
            began.await;
        }
    }

    /// Closes View `id` of `views` when a later run begins.
    pub(crate) fn owns_view(&self, views: Views, id: u64) {
        let mut open = lock(&self.tracked.views);
        if self.is_over() {
            views.close(id);
        } else {
            open.push((views, id));
        }
    }
}

impl Tracked {
    /// The first message the bot sent for the invocation, if any.
    pub(crate) fn answer(&self) -> Option<(ChannelId, MessageId)> {
        *lock(&self.answer)
    }

    /// Begins a run, which ends the one before.
    pub(crate) fn begin(self: &Arc<Self>) -> Run {
        let mut views = lock(&self.views);
        let number = self.runs.fetch_add(1, Ordering::AcqRel);
        for (views, id) in views.drain(..) {
            views.close(id);
        }
        drop(views);
        self.began.notify(usize::MAX);
        Run {
            tracked: Arc::clone(self),
            number,
        }
    }

    /// Records `answer` as the message to edit on the next run.
    pub(crate) fn set_answer(&self, answer: Option<(ChannelId, MessageId)>) {
        *lock(&self.answer) = answer;
    }

    /// Records that `command` (its subcommand at `path`) ran.
    pub(crate) fn ran(&self, command: &str, path: &[String]) {
        if !self.has_run(command, path) {
            lock(&self.ran).push((command.to_owned(), path.to_vec()));
        }
    }

    /// Whether `command` (its subcommand at `path`) ran for an earlier text
    /// of the message.
    pub(crate) fn has_run(&self, command: &str, path: &[String]) -> bool {
        lock(&self.ran)
            .iter()
            .any(|(name, subcommands)| name == command && subcommands == path)
    }
}

/// What an edit of a message means.
#[derive(Debug)]
pub(crate) enum Edited {
    /// Run the command again, reusing this invocation's answer.
    Rerun(Arc<Tracked>),
    /// Nothing to do: not tracked, too old, or the text did not change.
    Ignore,
}

/// The remembered invocations, bounded by the window and the capacity.
#[derive(Debug)]
pub(crate) struct Tracker {
    config: EditTracking,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    entries: HashMap<MessageId, (Mono, Arc<Tracked>)>,
    /// The entries' message IDs, oldest first.
    order: VecDeque<MessageId>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Tracker {
    pub(crate) fn new(config: EditTracking) -> Self {
        Self {
            config,
            state: Mutex::default(),
        }
    }

    /// Remembers the invocation `message` with `content`, sent at `now`;
    /// an invocation remembered already is returned as it is.
    pub(crate) fn track(&self, message: MessageId, content: &str, now: Mono) -> Arc<Tracked> {
        let mut state = lock(&self.state);
        self.expire(&mut state, now);
        if let Some((_, tracked)) = state.entries.get(&message) {
            return Arc::clone(tracked);
        }
        while state.order.len() >= self.config.capacity {
            let Some(oldest) = state.order.pop_front() else {
                break;
            };
            state.entries.remove(&oldest);
        }
        let tracked = Arc::new(Tracked {
            content: Mutex::new(content.to_owned()),
            answer: Mutex::new(None),
            runs: AtomicU32::new(0),
            began: Event::new(),
            views: Mutex::default(),
            ran: Mutex::default(),
        });
        state.entries.insert(message, (now, Arc::clone(&tracked)));
        state.order.push_back(message);
        tracked
    }

    /// What the edit of `message` to `content` at `now` means. Only a
    /// remembered invocation within the window whose text changed runs
    /// again: an edit that only adds a link preview or changes a flag
    /// keeps the text, and an update without text (no Message Content
    /// intent) says nothing about it.
    pub(crate) fn edited(&self, message: MessageId, content: &str, now: Mono) -> Edited {
        let mut state = lock(&self.state);
        self.expire(&mut state, now);
        let Some((_, tracked)) = state.entries.get(&message) else {
            return Edited::Ignore;
        };
        if content.is_empty() {
            return Edited::Ignore;
        }
        let mut old = lock(&tracked.content);
        if *old == content {
            return Edited::Ignore;
        }
        content.clone_into(&mut old);
        drop(old);
        Edited::Rerun(Arc::clone(tracked))
    }

    /// Forgets the deleted invocation `message`; its answer, to delete,
    /// when answers are deleted with their invocation.
    pub(crate) fn deleted(&self, message: MessageId, now: Mono) -> Option<(ChannelId, MessageId)> {
        let mut state = lock(&self.state);
        self.expire(&mut state, now);
        let (_, tracked) = state.entries.remove(&message)?;
        state.order.retain(|id| *id != message);
        if self.config.track_deletion {
            tracked.answer()
        } else {
            None
        }
    }

    /// Forgets the invocations older than the window.
    fn expire(&self, state: &mut State, now: Mono) {
        while let Some(oldest) = state.order.front().copied() {
            let expired = state
                .entries
                .get(&oldest)
                .is_none_or(|(at, _)| now.saturating_duration_since(*at) > self.config.window);
            if !expired {
                break;
            }
            state.order.pop_front();
            state.entries.remove(&oldest);
        }
    }

    /// How many invocations are remembered.
    #[cfg(test)]
    fn len(&self) -> usize {
        lock(&self.state).entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(id: u64) -> MessageId {
        MessageId::new(id).unwrap()
    }

    fn at(seconds: u64) -> Mono {
        Mono::from_nanos(seconds * 1_000_000_000)
    }

    #[test]
    fn the_settings_can_be_read_back() {
        let tracking = EditTracking::default();
        assert_eq!(tracking.window(), Duration::from_secs(300));
        assert_eq!(tracking.max_tracked(), 1000);
        assert!(!tracking.deletes_answers());
        let tracking = tracking.capacity(0).track_deletion();
        assert_eq!(tracking.max_tracked(), 1, "at least one");
        assert!(tracking.deletes_answers());
        assert!(!tracking.track_deletion_if(false).deletes_answers());
    }

    #[test]
    fn only_changed_text_within_the_window_reruns() {
        let tracker = Tracker::new(EditTracking::new(Duration::from_secs(60)));
        tracker.track(id(1), "!roll 6", at(0));
        assert!(matches!(
            tracker.edited(id(1), "!roll 6", at(5)),
            Edited::Ignore
        ));
        assert!(matches!(tracker.edited(id(1), "", at(5)), Edited::Ignore));
        assert!(matches!(
            tracker.edited(id(2), "!roll 8", at(5)),
            Edited::Ignore
        ));
        assert!(matches!(
            tracker.edited(id(1), "!roll 8", at(10)),
            Edited::Rerun(_)
        ));
        assert!(matches!(
            tracker.edited(id(1), "!roll 8", at(11)),
            Edited::Ignore
        ));
        assert!(matches!(
            tracker.edited(id(1), "!roll 9", at(61)),
            Edited::Ignore
        ));
        assert_eq!(tracker.len(), 0, "expired invocations are forgotten");
    }

    #[test]
    fn the_capacity_drops_the_oldest() {
        let tracker = Tracker::new(EditTracking::new(Duration::from_secs(60)).capacity(2));
        for message in 1..=3 {
            tracker.track(id(message), "!ping", at(message));
        }
        assert_eq!(tracker.len(), 2);
        assert!(matches!(
            tracker.edited(id(1), "!pong", at(4)),
            Edited::Ignore
        ));
        assert!(matches!(
            tracker.edited(id(3), "!pong", at(4)),
            Edited::Rerun(_)
        ));
    }

    #[test]
    fn deletion_returns_the_answer_only_when_tracked() {
        let answer = (ChannelId::new(5).unwrap(), id(9));
        let keep = Tracker::new(EditTracking::default());
        keep.track(id(1), "!ping", at(0)).set_answer(Some(answer));
        assert_eq!(keep.deleted(id(1), at(1)), None);
        let delete = Tracker::new(EditTracking::default().track_deletion());
        delete.track(id(1), "!ping", at(0)).set_answer(Some(answer));
        assert_eq!(delete.deleted(id(1), at(1)), Some(answer));
        assert_eq!(delete.deleted(id(1), at(1)), None, "forgotten afterwards");
    }
}

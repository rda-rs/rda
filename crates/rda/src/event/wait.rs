//! Waiting for events: streams, single events and collected ones.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_gateway::dispatch::{Envelope, Payload};
use rda_http::client::Http;
use rda_model::gateway::{DispatchEvent, EventKind, Intents};

use super::sealed::EventImpl;
use super::{
    Event, GuildAuditLogEntryCreate, audit, event_in, event_name, intent_names, undelivered,
};
use crate::error::{Error, Result};
use crate::interaction::ctx::States;
use crate::middleware::{Chain, point};

/// A stream of one event type, from
/// [`Client::events`](crate::client::Client::events): a loop instead of a
/// handler.
///
/// ```ignore
/// let mut messages = client.events::<MessageCreate>();
/// while let Some(message) = messages.next().await {
///     // ..
/// }
/// ```
///
/// It sees events in the order of their keys like handlers do, holds up
/// to [`STREAM_CAPACITY`] events, and drops new ones while full (counted
/// in [`dropped`](Self::dropped)). Dropping the stream unsubscribes it. It
/// does not add intents: the event's intents must be in the client's
/// (from [`intents`](crate::client::ClientBuilder::intents) or a handler).
///
/// [`STREAM_CAPACITY`]: super::STREAM_CAPACITY
pub struct EventStream<E> {
    pub(super) receiver: tokio::sync::mpsc::Receiver<E>,
    pub(super) dropped: Arc<AtomicU64>,
}

impl<E> EventStream<E> {
    /// The next event; `None` once the client has stopped.
    pub async fn next(&mut self) -> Option<E> {
        self.receiver.recv().await
    }

    /// How many events were dropped because the stream was full.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl<E> fmt::Debug for EventStream<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventStream")
            .field("dropped", &self.dropped())
            .finish_non_exhaustive()
    }
}

/// The default time [`wait_for`](super::EventCtx::wait_for) waits: five minutes.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(5 * 60);

/// The most waits open at once; more fail with
/// [`ErrorKind::CapacityExceeded`](crate::error::ErrorKind::CapacityExceeded).
pub const MAX_WAITERS: usize = 10_000;

/// One event on offer to the waits.
pub(super) struct Offer<'a> {
    envelope: &'a Envelope,
    /// Whether it is a message of the bot itself that the client leaves out.
    own: bool,
    http: &'a Http,
    outgoing: &'a Chain<point::Outgoing>,
}

impl Offer<'_> {
    /// The event as an `E`, unless it is none or `E` leaves out messages of
    /// the bot itself.
    fn event<E: Event>(&self) -> Option<E> {
        if self.own && !E::OWN_MESSAGES {
            return None;
        }
        event_in(self.envelope, self.http, self.outgoing)
    }
}

/// Gets each event it may take, or `None` when it is only asked whether
/// anybody still waits. Returns whether to keep it.
type Waiter = Box<dyn FnMut(Option<&Offer<'_>>) -> bool + Send>;

/// A wait, behind a lock of its own so that its filter runs without the
/// lock of the whole list (a filter may then start another wait).
type SharedWaiter = Arc<std::sync::Mutex<Waiter>>;

/// The open waits, by the events they can take.
#[derive(Default)]
pub(super) struct WaitList {
    /// Waits for parsed dispatches of one kind.
    by_kind: HashMap<EventKind, Vec<SharedWaiter>>,
    /// Waits for every parsed dispatch.
    any: Vec<SharedWaiter>,
    /// Waits for what is not a parsed dispatch.
    other: Vec<SharedWaiter>,
    /// Events offered since the last [`prune`](Self::prune).
    offered: u32,
}

impl WaitList {
    pub(super) fn len(&self) -> usize {
        self.by_kind.values().map(Vec::len).sum::<usize>() + self.any.len() + self.other.len()
    }

    /// The waits that may take `payload`.
    pub(super) fn for_payload(&self, payload: &Payload) -> Vec<SharedWaiter> {
        let Payload::Event(dispatch) = payload else {
            return self.other.clone();
        };
        let of_kind = self.by_kind.get(&dispatch.kind()).into_iter().flatten();
        of_kind.chain(&self.any).cloned().collect()
    }

    /// Adds a wait for `E`.
    fn push<E: Event>(&mut self, waiter: SharedWaiter) {
        match E::KINDS {
            _ if !E::DISPATCH => self.other.push(waiter),
            [] => self.any.push(waiter),
            kinds => {
                debug_assert_eq!(kinds.len(), 1, "a wait is in one list");
                for kind in kinds {
                    self.by_kind
                        .entry(*kind)
                        .or_default()
                        .push(Arc::clone(&waiter));
                }
            }
        }
    }

    /// Keeps the waits `keep` accepts.
    fn retain(&mut self, mut keep: impl FnMut(&SharedWaiter) -> bool) {
        self.by_kind.retain(|_, waiters| {
            waiters.retain(&mut keep);
            !waiters.is_empty()
        });
        self.any.retain(&mut keep);
        self.other.retain(&mut keep);
    }

    /// Removes the waits nobody waits for any more, such as those that
    /// timed out: only an event of their own kind would remove them
    /// otherwise. Returns them, to be dropped without the list's lock.
    #[must_use]
    fn prune(&mut self) -> Vec<SharedWaiter> {
        self.offered = 0;
        let mut gone = Vec::new();
        self.retain(|waiter| {
            let keep = match waiter.try_lock() {
                Ok(mut waiter) => (*waiter)(None),
                // Its filter runs now, maybe the very one that starts a wait.
                Err(std::sync::TryLockError::WouldBlock) => true,
                Err(std::sync::TryLockError::Poisoned(poisoned)) => (*poisoned.into_inner())(None),
            };
            if !keep {
                gone.push(Arc::clone(waiter));
            }
            keep
        });
        gone
    }
}

/// How many events are offered before the waits nobody waits for any more
/// are looked for.
pub(super) const PRUNE_EVERY: u32 = 256;

/// Which envelope of a shard was offered to the waits but handed back by
/// the executor: the pipeline offers the same envelope again, and the
/// waits must not see it twice.
#[derive(Clone, Copy, PartialEq, Eq)]
struct HandedBack {
    shard: u32,
    seq: Option<u64>,
    received_at: rda_base::time::Mono,
}

impl HandedBack {
    fn of(envelope: &Envelope) -> Self {
        Self {
            shard: envelope.shard,
            seq: envelope.seq,
            received_at: envelope.received_at,
        }
    }
}

/// The open waits of a client, fed before the executor's lanes so a
/// handler waiting for the next message of its own channel does not wait
/// for itself.
pub(crate) struct EventWaiters {
    pub(super) waiters: std::sync::Mutex<WaitList>,
    /// Per shard, the envelope the executor handed back after the waits
    /// saw it (at most one per shard: the pipeline retries it before it
    /// offers the next).
    handed_back: std::sync::Mutex<Vec<HandedBack>>,
    pub(super) clock: Arc<dyn Clock>,
    /// Audit log entries kept for [`EventCtx::audit_for`].
    pub(super) recent_audit: audit::RecentEntries,
    /// The client's intents, once it is built: which events can arrive.
    intents: std::sync::OnceLock<Intents>,
    /// Waits refused because too many were open.
    rejected: std::sync::atomic::AtomicU64,
}

impl EventWaiters {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            waiters: std::sync::Mutex::default(),
            handed_back: std::sync::Mutex::default(),
            clock,
            recent_audit: audit::RecentEntries::default(),
            intents: std::sync::OnceLock::new(),
            rejected: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// How many waits are open, and how many were refused so far.
    pub(crate) fn counts(&self) -> (usize, u64) {
        let (open, gone) = {
            let mut waiters = self
                .waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let gone = waiters.prune();
            (waiters.len(), gone)
        };
        drop(gone);
        (
            open,
            self.rejected.load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Records the client's intents, which decide the events that can
    /// arrive. Only the first call counts: a client's intents are fixed
    /// when it is built.
    pub(crate) fn set_intents(&self, intents: Intents) {
        let _ = self.intents.set(intents);
    }

    /// Whether the client receives audit log events (its intents include
    /// `GUILD_MODERATION`).
    pub(super) fn receives_audit_log(&self) -> bool {
        self.intents
            .get()
            .is_some_and(|intents| intents.contains(Intents::GUILD_MODERATION))
    }

    /// An error when the client's intents deliver no dispatch `E` is made
    /// from, so a wait for it could only time out. Fine before the intents
    /// are known (a client still being built, or a test).
    fn check_delivered<E: Event>(&self, what: &str) -> Result<()> {
        let Some(&intents) = self.intents.get() else {
            return Ok(());
        };
        match undelivered::<E>(intents) {
            None => Ok(()),
            Some(needed) => Err(Error::internal(format!(
                "`{what}` for `{event}` events can never finish: they need the intent {names}, \
                 which the client does not ask for; add it with `ClientBuilder::intents(..)` or \
                 `ClientBuilder::listen::<{event}>()`",
                event = event_name::<E>(),
                names = intent_names(needed),
            ))),
        }
    }

    /// Offers the event of `envelope` to every wait that can take it; a wait
    /// that takes it, or whose waiter is gone, is removed. Audit log entries
    /// are also kept for a while, for [`EventCtx::audit_for`].
    /// `own` marks a message of the bot itself that the client leaves out.
    pub(crate) fn feed(
        &self,
        envelope: &Envelope,
        own: bool,
        http: &Http,
        outgoing: &Chain<point::Outgoing>,
    ) {
        if let Some(entry) = GuildAuditLogEntryCreate::from_envelope(envelope) {
            self.recent_audit.push(entry, self.clock.mono());
        }
        // Copied out, so that filters run without the list's lock.
        let mut gone = Vec::new();
        let candidates = {
            let mut waiters = self
                .waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            waiters.offered += 1;
            if waiters.offered >= PRUNE_EVERY {
                gone = waiters.prune();
            }
            waiters.for_payload(&envelope.payload)
        };
        drop(gone);
        let offer = Offer {
            envelope,
            own,
            http,
            outgoing,
        };
        let mut finished = Vec::new();
        for waiter in candidates {
            let keep = {
                let mut waiter = waiter
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                // A panicking filter must not end the shard's processing
                // task, which feeds every wait and handler.
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (*waiter)(Some(&offer))))
            };
            match keep {
                Ok(true) => {}
                Ok(false) => finished.push(waiter),
                Err(_) => {
                    tracing::warn!("an event wait's filter panicked; the wait was ended");
                    finished.push(waiter);
                }
            }
        }
        if !finished.is_empty() {
            let finished: HashSet<_> = finished.iter().map(Arc::as_ptr).collect();
            self.waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .retain(|waiter| !finished.contains(&Arc::as_ptr(waiter)));
        }
    }

    /// [`feed`](Self::feed), unless the waits saw `envelope` already: it
    /// is the one the executor handed back last on its shard.
    pub(super) fn feed_once(
        &self,
        envelope: &Envelope,
        own: bool,
        http: &Http,
        outgoing: &Chain<point::Outgoing>,
    ) {
        let mark = HandedBack::of(envelope);
        let seen = {
            let mut handed_back = self
                .handed_back
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match handed_back.iter().position(|back| back.shard == mark.shard) {
                // Whatever the shard offers next settles its mark.
                Some(index) => handed_back.swap_remove(index) == mark,
                None => false,
            }
        };
        if !seen {
            self.feed(envelope, own, http, outgoing);
        }
    }

    /// Remembers that the executor handed `envelope` back after the waits
    /// saw it.
    pub(super) fn handed_back(&self, envelope: &Envelope) {
        let mark = HandedBack::of(envelope);
        let mut handed_back = self
            .handed_back
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        handed_back.retain(|back| back.shard != mark.shard);
        handed_back.push(mark);
    }

    pub(super) fn register<E, F>(&self, filter: F) -> Result<tokio::sync::oneshot::Receiver<E>>
    where
        E: Event,
        F: Fn(&E) -> bool + Send + 'static,
    {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let mut sender = Some(sender);
        let waiter: Waiter = Box::new(move |offer: Option<&Offer<'_>>| {
            let Some(open) = &sender else { return false };
            if open.is_closed() {
                return false;
            }
            match offer.and_then(Offer::event::<E>) {
                Some(event) if filter(&event) => {
                    if let Some(sender) = sender.take() {
                        let _ = sender.send(event);
                    }
                    false
                }
                _ => true,
            }
        });
        self.push::<E>(waiter)?;
        Ok(receiver)
    }

    /// Registers a wait that takes every matching event until its receiver
    /// is dropped.
    pub(crate) fn register_many<E, F>(
        &self,
        filter: F,
    ) -> Result<tokio::sync::mpsc::UnboundedReceiver<E>>
    where
        E: Event,
        F: Fn(&E) -> bool + Send + 'static,
    {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let waiter: Waiter = Box::new(move |offer: Option<&Offer<'_>>| {
            if sender.is_closed() {
                return false;
            }
            if let Some(event) = offer.and_then(Offer::event::<E>)
                && filter(&event)
            {
                let _ = sender.send(event);
            }
            true
        });
        self.push::<E>(waiter)?;
        Ok(receiver)
    }

    /// Registers a wait for [`Collect`]: it takes every matching event
    /// until its receiver is dropped, holding at most
    /// [`COLLECT_CAPACITY`] events the collector has not taken yet. A
    /// matching event that finds the buffer full ends the wait and sets
    /// `overflowed`.
    fn register_bounded<E, F>(
        &self,
        filter: F,
        overflowed: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<tokio::sync::mpsc::Receiver<E>>
    where
        E: Event,
        F: Fn(&E) -> bool + Send + 'static,
    {
        let (sender, receiver) = tokio::sync::mpsc::channel(COLLECT_CAPACITY);
        let waiter: Waiter = Box::new(move |offer: Option<&Offer<'_>>| {
            if sender.is_closed() {
                return false;
            }
            let Some(event) = offer.and_then(Offer::event::<E>) else {
                return true;
            };
            if !filter(&event) {
                return true;
            }
            match sender.try_send(event) {
                Ok(()) => true,
                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                    overflowed.store(true, Ordering::Relaxed);
                    false
                }
                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => false,
            }
        });
        self.push::<E>(waiter)?;
        Ok(receiver)
    }

    fn push<E: Event>(&self, waiter: Waiter) -> Result<()> {
        let mut gone = Vec::new();
        let added = {
            let mut waiters = self
                .waiters
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if waiters.len() >= MAX_WAITERS {
                gone = waiters.prune();
            }
            let room = waiters.len() < MAX_WAITERS;
            if room {
                waiters.push::<E>(Arc::new(std::sync::Mutex::new(waiter)));
            }
            room
        };
        drop(gone);
        if added {
            return Ok(());
        }
        self.rejected
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Err(Error::capacity_exceeded(format!(
            "{MAX_WAITERS} waits for events are open already; give waits a timeout"
        )))
    }
}

/// The most events a [`Collect`] holds that its collector has not taken
/// yet; see [`CollectStream::overflowed`].
pub const COLLECT_CAPACITY: usize = 256;

/// A collection's registration: its events, its clock and when it
/// started.
struct Collecting<E> {
    receiver: tokio::sync::mpsc::Receiver<E>,
    clock: Arc<dyn Clock>,
    started: rda_base::time::Mono,
    overflowed: Arc<std::sync::atomic::AtomicBool>,
}

/// Starts collecting every `E` that `filter` accepts; see
/// [`EventCtx::collect`].
pub(crate) fn collect<E, F>(states: &States, filter: F) -> Collect<E>
where
    E: Event,
    F: Fn(&E) -> bool + Send + 'static,
{
    let registered = states.get::<EventWaiters>().and_then(|waiters| {
        waiters.check_delivered::<E>("collect")?;
        let overflowed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let receiver = waiters.register_bounded(filter, Arc::clone(&overflowed))?;
        Ok(Collecting {
            receiver,
            clock: Arc::clone(&waiters.clock),
            started: waiters.clock.mono(),
            overflowed,
        })
    });
    Collect {
        registered,
        timeout: DEFAULT_WAIT,
        idle: None,
        max: None,
    }
}

/// A collection of events: see [`EventCtx::collect`]. It ends at the first
/// of: [`max`](Self::max) events, the [`timeout`](Self::timeout) (default
/// [`DEFAULT_WAIT`]), no new event for the [`idle`](Self::idle) time, or
/// more than [`COLLECT_CAPACITY`] events waiting to be taken (see
/// [`CollectStream::overflowed`]).
///
/// The collection is registered when it is created, and its timeout
/// counts from then, not from the `.await` or [`stream`](Self::stream).
///
/// [`EventCtx::collect`]: super::EventCtx::collect
#[must_use = "a collection does nothing until it is awaited"]
pub struct Collect<E> {
    registered: Result<Collecting<E>>,
    timeout: Duration,
    idle: Option<Duration>,
    max: Option<usize>,
}

impl<E> Collect<E> {
    /// Stops after `max` events.
    pub fn max(mut self, max: u32) -> Self {
        self.max = Some(usize::try_from(max).unwrap_or(usize::MAX));
        self
    }

    /// Stops when the whole collection has taken `timeout`, counted from
    /// the call that started it.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Stops when no matching event came for `idle`, counted from the call
    /// that started the collection and again from each event taken from it
    /// ([`CollectStream::next`] tells what that means for a slow handler).
    pub fn idle(mut self, idle: Duration) -> Self {
        self.idle = Some(idle);
        self
    }

    /// A collection that fails with `error` when it is awaited or streamed.
    pub(crate) fn failed(error: Error) -> Self {
        Self {
            registered: Err(error),
            timeout: DEFAULT_WAIT,
            idle: None,
            max: None,
        }
    }
}

impl<E> fmt::Debug for Collect<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Collect")
            .field("timeout", &self.timeout)
            .field("idle", &self.idle)
            .field("max", &self.max)
            .finish_non_exhaustive()
    }
}

impl<E: Send + 'static> Collect<E> {
    /// The events one at a time, as they arrive, instead of all at the
    /// end. The same limits apply; [`next`](CollectStream::next) gives
    /// `None` once one is reached.
    ///
    /// # Errors
    ///
    /// Outside a gateway client, when too many waits are open, or when the
    /// client does not ask for the intents the event needs.
    pub fn stream(self) -> Result<CollectStream<E>> {
        let Collecting {
            receiver,
            clock,
            started,
            overflowed,
        } = self.registered?;
        let left = started
            .saturating_add(self.timeout)
            .saturating_duration_since(clock.mono());
        let deadline = Box::pin(clock.sleep(crate::waiting::capped(left)));
        let mut stream = CollectStream {
            receiver: Some(receiver),
            clock,
            deadline,
            idle: self.idle,
            idle_end: self.idle.map(|idle| started.saturating_add(idle)),
            left: self.max.unwrap_or(usize::MAX),
            overflowed,
        };
        if stream.left == 0 {
            stream.finish();
        }
        Ok(stream)
    }
}

impl<E: Send + 'static> std::future::IntoFuture for Collect<E> {
    type Output = Result<Vec<E>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// The events collected, in the order they arrived; possibly none.
    ///
    /// # Errors
    ///
    /// Outside a gateway client, when too many waits are open, or when the
    /// client does not ask for the intents the event needs.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut stream = self.stream()?;
            let mut events = Vec::new();
            while let Some(event) = stream.next().await {
                events.push(event);
            }
            Ok(events)
        })
    }
}

/// Collected events one at a time, from [`Collect::stream`]. Dropping it
/// ends the collection.
///
/// It holds up to [`COLLECT_CAPACITY`] events that [`next`](Self::next)
/// has not given out yet. A matching event that finds it full ends the
/// collection (rather than piling up events without bound): `next` gives
/// the events already held, then `None`, and
/// [`overflowed`](Self::overflowed) tells this end apart.
pub struct CollectStream<E> {
    /// `None` once the collection ended; dropping the receiver removes
    /// the wait at the next event.
    receiver: Option<tokio::sync::mpsc::Receiver<E>>,
    clock: Arc<dyn Clock>,
    deadline: BoxFuture<'static, ()>,
    idle: Option<Duration>,
    /// When the idle time is over, unless an event comes before.
    idle_end: Option<rda_base::time::Mono>,
    left: usize,
    overflowed: Arc<std::sync::atomic::AtomicBool>,
}

impl<E> CollectStream<E> {
    /// The next matching event, or `None` once the collection reached its
    /// maximum, its timeout or an idle gap, or overflowed; later calls
    /// give `None` too.
    ///
    /// The [`idle`](Collect::idle) time starts again when this gives an
    /// event, not when it is called, so it also runs out in a `select!`
    /// that calls `next` again and again. What the handler does between two
    /// calls counts. An event that came meanwhile is given all the same,
    /// even when the time is over by then.
    pub async fn next(&mut self) -> Option<E> {
        let clock = &self.clock;
        let idle_end = self.idle_end;
        let receiver = self.receiver.as_mut()?;
        let idle = async {
            match idle_end {
                Some(end) => clock.sleep_until(end).await,
                None => std::future::pending().await,
            }
        };
        let deadline = &mut self.deadline;
        let event = crate::waiting::waiting(async {
            tokio::select! {
                // An event already held wins over a timer that fired at
                // the same time.
                biased;
                event = receiver.recv() => event,
                () = deadline => None,
                () = idle => None,
            }
        })
        .await;
        match event {
            Some(_) => {
                let now = self.clock.mono();
                self.idle_end = self.idle.map(|idle| now.saturating_add(idle));
                self.left -= 1;
                if self.left == 0 {
                    self.finish();
                }
            }
            None => self.finish(),
        }
        event
    }

    /// Whether the collection ended because more than
    /// [`COLLECT_CAPACITY`] events were waiting to be taken: the
    /// collector did not keep up, and events after that were not
    /// collected.
    pub fn overflowed(&self) -> bool {
        self.overflowed.load(Ordering::Relaxed)
    }

    /// Ends the collection: drops the receiver, so the wait is removed
    /// and buffers nothing more.
    fn finish(&mut self) {
        self.receiver = None;
    }
}

impl<E> fmt::Debug for CollectStream<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CollectStream")
            .field("left", &self.left)
            .field("ended", &self.receiver.is_none())
            .field("overflowed", &self.overflowed())
            .finish_non_exhaustive()
    }
}

/// Starts waiting for the first `E` that `filter` accepts. Registered at
/// once, so an event arriving before the `.await` is not missed.
pub(crate) fn wait_for<E, F>(states: &States, filter: F) -> WaitFor<E>
where
    E: Event,
    F: Fn(&E) -> bool + Send + 'static,
{
    let registered = states.get::<EventWaiters>().and_then(|waiters| {
        waiters.check_delivered::<E>("wait_for")?;
        Ok((waiters.register(filter)?, Arc::clone(&waiters.clock)))
    });
    WaitFor {
        registered,
        timeout: DEFAULT_WAIT,
    }
}

/// A wait for one event: see [`EventCtx::wait_for`].
///
/// [`EventCtx::wait_for`]: super::EventCtx::wait_for
#[must_use = "a wait does nothing until it is awaited"]
pub struct WaitFor<E> {
    pub(super) registered: Result<(tokio::sync::oneshot::Receiver<E>, Arc<dyn Clock>)>,
    timeout: Duration,
}

impl<E> WaitFor<E> {
    /// How long to wait; default [`DEFAULT_WAIT`]. In the handler of an
    /// interaction the wait ends shortly before the handler's own time limit
    /// (14 minutes by default); a task started with `ctx.spawn` can wait longer.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// A wait that fails with `error` when awaited.
    pub(crate) fn failed(error: Error) -> Self {
        Self {
            registered: Err(error),
            timeout: DEFAULT_WAIT,
        }
    }
}

impl<E> fmt::Debug for WaitFor<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitFor")
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl<E: Send + 'static> std::future::IntoFuture for WaitFor<E> {
    type Output = Result<Option<E>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// The event, or `None` when the timeout passes first (not an error).
    ///
    /// # Errors
    ///
    /// Outside a gateway client, when too many waits are open, or when the
    /// client does not ask for the intents the event needs.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let (receiver, clock) = self.registered?;
            let timeout = crate::waiting::capped(self.timeout);
            crate::waiting::waiting(async {
                tokio::select! {
                    // After a busy moment both may be ready.
                    biased;
                    event = receiver => Ok(event.ok()),
                    () = clock.sleep(timeout) => Ok(None),
                }
            })
            .await
        })
    }
}

/// Ends the waits for clicks on the messages `payload` says are deleted.
pub(super) fn end_waits_on_deleted(
    payload: &Payload,
    components: &rda_gateway::waiter::Registry<crate::interaction::IncomingInteraction>,
) {
    use rda_gateway::waiter::{EndReason, WaitKey};
    let end = |message| components.end_waiters(&WaitKey::Message(message), EndReason::Deleted);
    match payload {
        Payload::Event(DispatchEvent::MessageDelete(deleted)) => {
            end(deleted.id);
        }
        Payload::Event(DispatchEvent::MessageDeleteBulk(deleted)) => {
            for message in &deleted.ids {
                end(*message);
            }
        }
        _ => {}
    }
}

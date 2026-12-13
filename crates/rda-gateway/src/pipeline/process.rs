//! The processing task of one shard: parses the frames the shard task
//! received, runs them through its [`Stages`] (with the `cache` feature:
//! applying them to the cache) and hands them to the [`Dispatch`]
//! implementation, in order.
//!
//! The task never waits on the dispatcher. When it overflows, the task first
//! asks it to abandon its most backed-up key; if there is still no room it
//! keeps the event and retries shortly, without taking more frames from the
//! shard. The frames then pile up against the byte budget, and the shard
//! task applies backpressure (closing its connection with a resume) until
//! the dispatcher catches up.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rda_base::time::Clock;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_rt::tokio::Cancellation;
use tokio::sync::mpsc;

use crate::dispatch::{
    Dispatch, Envelope, EventParseError, Lifecycle, Overflow, Payload, RawDispatch,
};
use crate::pipeline::quarantine::{QuarantineLog, QuarantineRecord};
use crate::pipeline::watermark::SeqToken;
use crate::shard::peek::peek;
use crate::shard::task::ShardEvent;

/// How long to wait before offering an overflowed event again.
const RETRY_AFTER_OVERFLOW: Duration = Duration::from_millis(10);

/// How often an idle processing task looks for queued cache commands.
const COMMAND_TICK: Duration = Duration::from_millis(250);

/// A test hook run on each payload before the stages.
#[cfg(test)]
type Probe = dyn Fn(&Payload) + Send + Sync;

/// What the processing task does with each event before handing it to the
/// dispatcher.
///
/// Each stage runs exactly once per event, in the order the shard received
/// them, so a handler always sees the state its event produced: with a
/// cache, the cache already contains the channel a `CHANNEL_CREATE` handler
/// is told about.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct Stages {
    #[cfg(feature = "cache")]
    cache: Option<Arc<rda_cache::Cache>>,
    quarantine: Arc<QuarantineLog>,
    /// Test hook: runs before the other stages.
    #[cfg(test)]
    probe: Option<Arc<Probe>>,
}

impl std::fmt::Debug for Stages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = f.debug_struct("Stages");
        #[cfg(feature = "cache")]
        debug.field("cache", &self.cache.is_some());
        debug.field("quarantine", &self.quarantine);
        debug.finish()
    }
}

impl Stages {
    /// No stages: events go straight to the dispatcher.
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies every event to `cache` before dispatching it.
    ///
    /// The processing task is then the cache's only writer for the guilds
    /// of its shard. When the cache answers an event with a
    /// [`CacheEvent`](rda_cache::CacheEvent) (a channel became hidden or
    /// visible), that is dispatched as [`Payload::Cache`] instead of the
    /// event, with the event's sequence number and budget charge.
    ///
    /// The task also executes the shard's queued
    /// [cache commands](rda_cache::Cache::submit) between events, and every
    /// 250 ms while no events arrive. If applying an event panics (a bug), the event's guild
    /// is marked [`Suspect`](rda_cache::GuildCacheState::Suspect) because
    /// its data may be torn, and the event is processed once more; a second
    /// panic [quarantines](crate::pipeline::quarantine) it.
    #[cfg(feature = "cache")]
    #[must_use]
    pub fn cache(mut self, cache: Arc<rda_cache::Cache>) -> Self {
        self.cache = Some(cache);
        self
    }

    /// Records [quarantined](crate::pipeline::quarantine) events in `log`
    /// instead of a log of this `Stages` alone. Give every shard's stages the
    /// same log to see all poison events in one place.
    #[must_use]
    pub fn quarantine_log(mut self, log: Arc<QuarantineLog>) -> Self {
        self.quarantine = log;
        self
    }

    /// The log [quarantined](crate::pipeline::quarantine) events are
    /// recorded in.
    pub fn quarantined(&self) -> &Arc<QuarantineLog> {
        &self.quarantine
    }

    /// Runs the queued cache commands of `shard`; returns how many ran.
    fn run_commands(&self, shard: u32) -> usize {
        #[cfg(feature = "cache")]
        if let Some(cache) = &self.cache {
            return cache.run_commands(shard);
        }
        let _ = shard;
        0
    }

    /// Runs `payload`, whose sequence token is `seq`, through the stages;
    /// returns what to dispatch and, for an update, the value it replaced.
    fn run(&self, payload: Payload, seq: Option<&SeqToken>) -> (Payload, Old) {
        #[cfg(test)]
        if let Some(probe) = &self.probe {
            probe(&payload);
        }
        #[cfg(feature = "cache")]
        if let (Some(cache), Payload::Event(event)) = (&self.cache, &payload) {
            let at = seq.map(|token| rda_cache::EventPosition::new(token.epoch(), token.seq()));
            // Read first: applying replaces it.
            let old = cache.old_value(event, at);
            // A guild's applied position makes a repeated event a no-op.
            let apply = || match at {
                Some(at) => cache.apply_at(event, at),
                None => cache.apply(event),
            };
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(apply)) {
                Ok(Some(replacement)) => return (Payload::Cache(replacement), old),
                Ok(None) => return (payload, old),
                Err(panic) => {
                    // The guild's data may be torn whatever happens next.
                    if let Some(guild) = event.guild_id() {
                        cache.mark_suspect(guild);
                    }
                    std::panic::resume_unwind(panic);
                }
            }
        }
        let _ = seq;
        (payload, Old::default())
    }
}

/// The value an update replaced: carried only with the cache.
#[cfg(feature = "cache")]
type Old = Option<rda_cache::OldValue>;
#[cfg(not(feature = "cache"))]
type Old = ();

/// Runs the processing task of shard `shard` until `events` closes or
/// `cancel` fires.
pub async fn run(
    shard: u32,
    mut events: mpsc::Receiver<ShardEvent>,
    dispatch: Arc<dyn Dispatch>,
    stages: Stages,
    clock: Arc<dyn Clock>,
    cancel: Cancellation,
) {
    let mut pending: Option<Envelope> = None;
    loop {
        if let Some(envelope) = pending.take() {
            if let Err(Overflow(envelope)) = offer(&*dispatch, envelope) {
                pending = Some(envelope);
                tokio::select! {
                    biased;
                    () = cancel.cancelled() => return,
                    () = clock.sleep(RETRY_AFTER_OVERFLOW) => {}
                }
            }
            continue;
        }
        // Cache commands run between events, a bounded number at a time.
        if stages.run_commands(shard) > 0 {
            tokio::task::yield_now().await;
        }
        let event = tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            event = events.recv() => event,
            () = clock.sleep(COMMAND_TICK) => continue,
        };
        let Some(event) = event else {
            return;
        };
        pending = Some(envelope(shard, &stages, &*clock, event));
    }
}

/// Offers `envelope`, abandoning the heaviest key once on overflow.
fn offer(dispatch: &dyn Dispatch, envelope: Envelope) -> Result<(), Overflow> {
    match dispatch.try_dispatch(envelope) {
        Err(Overflow(envelope)) if dispatch.abandon_heaviest_key() > 0 => {
            dispatch.try_dispatch(envelope)
        }
        result => result,
    }
}

/// Turns a shard event into an envelope, parsing dispatches and running
/// them through `stages`.
fn envelope(shard: u32, stages: &Stages, clock: &dyn Clock, event: ShardEvent) -> Envelope {
    match event {
        ShardEvent::Dispatch {
            frame,
            charge,
            seq,
            received_at,
        } => {
            #[cfg_attr(not(feature = "cache"), allow(unused_variables))]
            let (payload, old) = process(shard, stages, frame, seq.as_ref());
            Envelope {
                shard,
                seq: seq.as_ref().map(|token| token.seq()),
                received_at,
                payload,
                seq_token: seq,
                charge: Some(charge),
                #[cfg(feature = "cache")]
                old,
            }
        }
        ShardEvent::Disconnected {
            code,
            will_reconnect,
        } => Envelope {
            shard,
            seq: None,
            received_at: clock.mono(),
            payload: Payload::Lifecycle(Lifecycle::Disconnected {
                code,
                will_reconnect,
            }),
            seq_token: None,
            charge: None,
            #[cfg(feature = "cache")]
            old: None,
        },
    }
}

/// Parses `frame` and runs it through `stages` behind a panic boundary,
/// trying once more after a panic; after a second panic the event is
/// quarantined and a [`Lifecycle::Quarantined`] notice is returned instead.
fn process(shard: u32, stages: &Stages, frame: Bytes, seq: Option<&SeqToken>) -> (Payload, Old) {
    // The stages hold no state a panic could leave half-written except the
    // cache, which marks the guild Suspect before the panic leaves it.
    let attempt = || stages.run(parse(frame.clone()), seq);
    for _ in 0..2 {
        if let Ok(processed) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(attempt)) {
            return processed;
        }
    }
    let kind = peek(&frame).ok().and_then(|envelope| {
        let name = envelope.event_name(&frame)?;
        EventKind::from_name(std::str::from_utf8(name).ok()?)
    });
    let record = QuarantineRecord {
        shard,
        position: seq.map(|token| (token.epoch(), token.seq())),
        kind,
    };
    stages.quarantine.push(record);
    (
        Payload::Lifecycle(Lifecycle::Quarantined(record)),
        Old::default(),
    )
}

/// Parses a dispatch frame: a known event into its type, an unknown one
/// raw, and a known one that does not parse as a parse error.
pub fn parse(frame: Bytes) -> Payload {
    let envelope = match peek(&frame) {
        Ok(envelope) => envelope,
        // The shard task peeked this frame already; this cannot fail.
        Err(_) => {
            return Payload::Unknown(Box::new(RawDispatch {
                t: String::new(),
                d: frame,
            }));
        }
    };
    let name = envelope
        .event_name(&frame)
        .and_then(|name| std::str::from_utf8(name).ok())
        .unwrap_or_default();
    let data = envelope
        .data
        .clone()
        .map_or_else(Bytes::new, |range| frame.slice(range));
    let Some(kind) = EventKind::from_name(name) else {
        return Payload::Unknown(Box::new(RawDispatch {
            t: name.to_owned(),
            d: data,
        }));
    };
    // The JSON backend may parse in place, so it gets its own copy.
    let mut buffer = data.to_vec();
    match DispatchEvent::from_json(kind, &mut buffer) {
        Ok(event) => Payload::Event(event),
        Err(error) => Payload::ParseError(Box::new(EventParseError {
            kind,
            raw: frame,
            error,
        })),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rda_base::time::Mono;
    use rda_rt::tokio::RealClock;

    use super::*;
    use crate::pipeline::budget::ByteBudget;
    use crate::pipeline::watermark::Watermark;

    #[test]
    fn frames_parse_into_events_raw_dispatches_or_parse_errors() {
        let known = parse(Bytes::from_static(
            br#"{"op":0,"s":3,"t":"GUILD_DELETE","d":{"id":"81384788765712384"}}"#,
        ));
        assert!(
            matches!(known, Payload::Event(DispatchEvent::GuildDelete(_))),
            "{known:?}"
        );
        let unknown = parse(Bytes::from_static(
            br#"{"op":0,"s":4,"t":"BRAND_NEW","d":{"x":1}}"#,
        ));
        assert!(
            matches!(&unknown, Payload::Unknown(raw) if raw.t == "BRAND_NEW" && raw.d == br#"{"x":1}"#.as_slice())
        );
        let broken = parse(Bytes::from_static(
            br#"{"op":0,"s":5,"t":"GUILD_DELETE","d":{"id":true}}"#,
        ));
        assert!(matches!(
            broken,
            Payload::ParseError(error) if error.kind == EventKind::GuildDelete
        ));
    }

    #[test]
    fn an_event_that_panics_twice_is_quarantined_and_once_is_retried() {
        let mut watermark = Watermark::new(64);
        let frame = Bytes::from_static(br#"{"op":0,"s":7,"t":"GUILD_DELETE","d":{"id":"1"}}"#);
        let attempts = Arc::new(AtomicUsize::new(0));
        let stages = |fail_times: usize| {
            let attempts = Arc::clone(&attempts);
            Stages {
                probe: Some(Arc::new(move |_: &Payload| {
                    if attempts.fetch_add(1, Ordering::SeqCst) < fail_times {
                        panic!("poison");
                    }
                })),
                ..Stages::new()
            }
        };

        let token = watermark.issue(7, Mono::ZERO);
        let flaky = stages(1);
        let (payload, _) = process(0, &flaky, frame.clone(), token.as_ref());
        assert!(matches!(
            payload,
            Payload::Event(DispatchEvent::GuildDelete(_))
        ));
        assert_eq!(flaky.quarantined().total(), 0);

        attempts.store(0, Ordering::SeqCst);
        let poison = stages(usize::MAX);
        let (payload, _) = process(3, &poison, frame, token.as_ref());
        assert_eq!(attempts.load(Ordering::SeqCst), 2, "tried twice, not more");
        let epoch = token.as_ref().unwrap().epoch();
        let expected = QuarantineRecord {
            shard: 3,
            position: Some((epoch, 7)),
            kind: Some(EventKind::GuildDelete),
        };
        assert!(matches!(
            payload,
            Payload::Lifecycle(Lifecycle::Quarantined(record)) if record == expected
        ));
        assert_eq!(poison.quarantined().records(), [expected]);
    }

    /// Takes at most `room` events at a time, recording sequence numbers.
    struct Limited {
        room: AtomicUsize,
        taken: Mutex<Vec<Option<u64>>>,
        abandon_calls: AtomicUsize,
    }

    impl Dispatch for Limited {
        fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
            if self.room.load(Ordering::SeqCst) == 0 {
                return Err(Overflow(envelope));
            }
            self.room.fetch_sub(1, Ordering::SeqCst);
            self.taken.lock().unwrap().push(envelope.seq);
            Ok(())
        }

        fn abandon_heaviest_key(&self) -> usize {
            self.abandon_calls.fetch_add(1, Ordering::SeqCst);
            0
        }
    }

    #[tokio::test]
    async fn events_are_dispatched_in_order_and_retried_after_an_overflow() {
        let budget = ByteBudget::new(1024 * 1024)
            .unwrap()
            .shard(1024 * 1024, 0)
            .unwrap();
        let mut watermark = Watermark::new(64);
        let (sender, receiver) = mpsc::channel(8);
        for seq in 1..=3 {
            let frame = format!(r#"{{"op":0,"s":{seq},"t":"GUILD_DELETE","d":{{"id":"1"}}}}"#);
            sender
                .send(ShardEvent::Dispatch {
                    charge: budget.try_charge(frame.len()).unwrap(),
                    seq: watermark.issue(seq, Mono::ZERO),
                    frame: Bytes::from(frame),
                    received_at: Mono::ZERO,
                })
                .await
                .unwrap();
        }
        let dispatch = Arc::new(Limited {
            room: AtomicUsize::new(2),
            taken: Mutex::default(),
            abandon_calls: AtomicUsize::new(0),
        });
        let cancel = Cancellation::new();
        let task = tokio::spawn(run(
            0,
            receiver,
            dispatch.clone(),
            Stages::new(),
            Arc::new(RealClock::new()),
            cancel.clone(),
        ));
        while dispatch.taken.lock().unwrap().len() < 2
            || dispatch.abandon_calls.load(Ordering::SeqCst) == 0
        {
            tokio::task::yield_now().await;
        }
        assert_eq!(*dispatch.taken.lock().unwrap(), [Some(1), Some(2)]);
        // The dispatcher frees room: the held event goes through.
        dispatch.room.store(1, Ordering::SeqCst);
        while dispatch.taken.lock().unwrap().len() < 3 {
            tokio::task::yield_now().await;
        }
        assert_eq!(*dispatch.taken.lock().unwrap(), [Some(1), Some(2), Some(3)]);
        // Dropped envelopes completed their sequence numbers and charges.
        assert_eq!(watermark.advance(Mono::ZERO), 3);
        assert_eq!(budget.usage_kib().0, 0);
        drop(sender);
        task.await.unwrap();
    }

    /// Records whether the cache knew the guild when each event arrived.
    #[cfg(feature = "cache")]
    struct SeesCache {
        cache: Arc<rda_cache::Cache>,
        /// Per event: whether the guild was cached, and whether the
        /// payload was a cache event.
        seen: Mutex<Vec<(bool, bool)>>,
    }

    #[cfg(feature = "cache")]
    impl Dispatch for SeesCache {
        fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
            let hidden = matches!(
                &envelope.payload,
                Payload::Cache(rda_cache::CacheEvent::ChannelHidden { .. })
            );
            let known = self
                .cache
                .guild(rda_model::id::GuildId::new(1).unwrap())
                .is_some();
            self.seen.lock().unwrap().push((known, hidden));
            Ok(())
        }

        fn abandon_heaviest_key(&self) -> usize {
            0
        }
    }

    #[cfg(feature = "cache")]
    #[test]
    fn updates_carry_the_value_they_replaced() {
        let stages = Stages::new().cache(Arc::new(rda_cache::Cache::new()));
        let frame = |kind: &str, data: &str| {
            Bytes::from(format!(r#"{{"op":0,"s":1,"t":"{kind}","d":{data}}}"#))
        };
        let channel = |name: &str| {
            format!(
                r#"{{"id":"2","guild_id":"1","type":0,"name":"{name}","position":0,"flags":0}}"#
            )
        };
        for (kind, data) in [
            (
                "GUILD_CREATE",
                r#"{"id":"1","unavailable":true}"#.to_owned(),
            ),
            ("CHANNEL_CREATE", channel("first")),
        ] {
            let (_, old) = stages.run(parse(frame(kind, &data)), None);
            assert!(old.is_none(), "{kind} replaces nothing");
        }
        let (payload, old) = stages.run(parse(frame("CHANNEL_UPDATE", &channel("second"))), None);
        assert!(matches!(
            payload,
            Payload::Event(DispatchEvent::ChannelUpdate(_))
        ));
        let Some(rda_cache::OldValue::Channel(old)) = old else {
            panic!("expected the old channel, got {old:?}");
        };
        assert_eq!(&*old.name, "first");
    }

    #[cfg(feature = "cache")]
    #[tokio::test]
    async fn the_cache_is_updated_before_the_event_is_dispatched() {
        let budget = ByteBudget::new(1024 * 1024)
            .unwrap()
            .shard(1024 * 1024, 0)
            .unwrap();
        let (sender, receiver) = mpsc::channel(8);
        for (seq, (kind, data)) in [
            ("GUILD_CREATE", r#"{"id":"1","unavailable":true}"#),
            (
                "CHANNEL_UPDATE",
                r#"{"id":"2","guild_id":"1","type":0,"name":"","position":0,"flags":131072}"#,
            ),
            ("GUILD_DELETE", r#"{"id":"1"}"#),
        ]
        .into_iter()
        .enumerate()
        {
            let frame = format!(r#"{{"op":0,"s":{seq},"t":"{kind}","d":{data}}}"#);
            sender
                .send(ShardEvent::Dispatch {
                    charge: budget.try_charge(frame.len()).unwrap(),
                    seq: None,
                    frame: Bytes::from(frame),
                    received_at: Mono::ZERO,
                })
                .await
                .unwrap();
        }
        drop(sender);
        let cache = Arc::new(rda_cache::Cache::new());
        let dispatch = Arc::new(SeesCache {
            cache: cache.clone(),
            seen: Mutex::default(),
        });
        run(
            0,
            receiver,
            dispatch.clone(),
            Stages::new().cache(cache.clone()),
            Arc::new(RealClock::new()),
            Cancellation::new(),
        )
        .await;
        // Created before the first handler ran, removed before the last;
        // the hidden channel's update arrives as a cache event.
        assert_eq!(
            *dispatch.seen.lock().unwrap(),
            [(true, false), (true, true), (false, false)]
        );
    }

    #[cfg(feature = "cache")]
    #[tokio::test(start_paused = true)]
    async fn an_idle_task_runs_cache_commands() {
        let cache = Arc::new(rda_cache::Cache::new());
        let mut ready = br#"{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[],"user":{"id":"1","username":"b","discriminator":"0","global_name":null,"avatar":null},"application":{"id":"1","flags":0}}"#.to_vec();
        cache.apply(&DispatchEvent::from_json(EventKind::Ready, &mut ready).unwrap());
        let mut create = br#"{"id":"5","unavailable":true}"#.to_vec();
        cache.apply(&DispatchEvent::from_json(EventKind::GuildCreate, &mut create).unwrap());
        let mut channel =
            br#"{"id":"6","guild_id":"5","type":0,"name":"c","position":0,"flags":0}"#.to_vec();
        let DispatchEvent::ChannelCreate(channel) =
            DispatchEvent::from_json(EventKind::ChannelCreate, &mut channel).unwrap()
        else {
            unreachable!()
        };
        let rda_model::channel::Channel::Guild(channel) = *channel else {
            unreachable!()
        };
        cache
            .submit(rda_cache::CacheCommand::FillIfAbsent(
                rda_cache::CacheEntity::Channel(Box::new(channel)),
            ))
            .unwrap();

        let (_sender, receiver) = mpsc::channel(1);
        let dispatch = Arc::new(Limited {
            room: AtomicUsize::new(0),
            taken: Mutex::default(),
            abandon_calls: AtomicUsize::new(0),
        });
        let cancel = Cancellation::new();
        let task = tokio::spawn(run(
            0,
            receiver,
            dispatch,
            Stages::new().cache(cache.clone()),
            Arc::new(rda_rt::test::TestClock::new(
                rda_base::time::Wall::from_unix_millis(0),
            )),
            cancel.clone(),
        ));
        let guild = cache
            .guild(rda_model::id::GuildId::new(5).unwrap())
            .unwrap();
        let channel_id = rda_model::id::ChannelId::new(6).unwrap();
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert!(guild.structure().channel(channel_id).is_some());
        cancel.cancel();
        task.await.unwrap();
    }
}

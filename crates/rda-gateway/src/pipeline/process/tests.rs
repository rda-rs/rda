use std::num::NonZeroUsize;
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
        Payload::ParseError(error) if error.kind == EventKind::GuildDelete && error.seq == Some(5)
    ));
    let unnumbered = parse(Bytes::from_static(
        br#"{"op":0,"s":null,"t":"GUILD_DELETE","d":{"id":true}}"#,
    ));
    assert!(matches!(
        unnumbered,
        Payload::ParseError(error) if error.seq.is_none()
    ));
}

#[test]
fn lost_guild_creates_count_per_guild_until_one_arrives_whole() {
    use crate::shard::task::OversizedMessage;
    use rda_base::metrics::Registry;

    let registry = Arc::new(Registry::new());
    let stages = Stages::new().metrics(Arc::clone(&registry) as _);
    let guild = rda_model::id::GuildId::new(197_038_439_483_310_086).unwrap();
    let counted = || {
        registry.value(
            rda_base::metrics::GATEWAY_GUILD_OVERSIZED_REPEATED_TOTAL,
            &["3"],
        )
    };
    let oversized = |event| {
        let notice = OversizedMessage {
            event: Some(event),
            guild_id: Some(guild),
            bytes: 40_000_000,
        };
        let _ = envelope(
            3,
            &stages,
            &RealClock::new(),
            ShardEvent::Oversized(notice),
            None,
        );
    };
    let frame = |kind: &str, data: &str| {
        parse(Bytes::from(format!(
            r#"{{"op":0,"s":1,"t":"{kind}","d":{data}}}"#
        )))
    };
    let whole = frame(
        "GUILD_CREATE",
        include_str!("../../../../rda-model/tests/fixtures/guild_create.json"),
    );
    assert!(matches!(whole, Payload::Event(_)));

    // Only a GUILD_CREATE counts; a lost one that does not parse does.
    oversized(EventKind::GuildUpdate);
    assert_eq!(stages.lost_guilds.len(), 0);
    oversized(EventKind::GuildCreate);
    stages.track_guild_create(
        3,
        &frame("GUILD_CREATE", r#"{"id":"197038439483310086","roles":1}"#),
    );
    assert_eq!(counted(), None);
    oversized(EventKind::GuildCreate);
    assert_eq!(counted(), Some(1.0));
    oversized(EventKind::GuildCreate);
    assert_eq!(counted(), Some(1.0), "counted once per run of losses");

    // One that arrives whole starts over and drops the entry.
    stages.track_guild_create(3, &whole);
    assert_eq!(stages.lost_guilds.len(), 0);
    for _ in 0..3 {
        oversized(EventKind::GuildCreate);
    }
    assert_eq!(counted(), Some(2.0));

    // An outage keeps the count; the bot leaving drops it.
    stages.track_guild_create(
        3,
        &frame(
            "GUILD_DELETE",
            r#"{"id":"197038439483310086","unavailable":true}"#,
        ),
    );
    assert_eq!(stages.lost_guilds.len(), 1);
    stages.track_guild_create(3, &frame("GUILD_DELETE", r#"{"id":"197038439483310086"}"#));
    assert_eq!(stages.lost_guilds.len(), 0);
}

#[test]
fn shared_lost_guild_creates_follow_the_guild_across_shards() {
    use crate::shard::task::OversizedMessage;
    use rda_base::metrics::Registry;

    let registry = Arc::new(Registry::new());
    let counts = Arc::new(LostGuildCreates::new());
    // Two shards, as before and after a reshard moved the guild.
    let shard = || {
        Stages::new()
            .metrics(Arc::clone(&registry) as _)
            .lost_guild_creates(Arc::clone(&counts))
    };
    let (before, after) = (shard(), shard());
    let guild = rda_model::id::GuildId::new(197_038_439_483_310_086).unwrap();
    let oversized = |number: u32, stages: &Stages| {
        let notice = OversizedMessage {
            event: Some(EventKind::GuildCreate),
            guild_id: Some(guild),
            bytes: 40_000_000,
        };
        let _ = envelope(
            number,
            stages,
            &RealClock::new(),
            ShardEvent::Oversized(notice),
            None,
        );
    };
    oversized(1, &before);
    oversized(1, &before);
    oversized(5, &after);
    assert_eq!(counts.len(), 1);
    assert_eq!(
        registry.value(
            rda_base::metrics::GATEWAY_GUILD_OVERSIZED_REPEATED_TOTAL,
            &["5"],
        ),
        Some(1.0),
        "the third loss is the third, whichever shard saw it"
    );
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
    let (payload, _) = process(0, &flaky, frame.clone(), token.as_ref(), None);
    assert!(matches!(
        payload,
        Payload::Event(DispatchEvent::GuildDelete(_))
    ));
    assert_eq!(flaky.quarantined().total(), 0);

    attempts.store(0, Ordering::SeqCst);
    let poison = stages(usize::MAX);
    let (payload, _) = process(3, &poison, frame.clone(), token.as_ref(), None);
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

#[test]
fn a_parsed_event_is_charged_with_its_struct() {
    use rda_model::gateway::MessageCreate;

    let budget = ByteBudget::new(1024 * 1024)
        .unwrap()
        .shard(1024 * 1024, 0)
        .unwrap();
    let message = include_str!("../../../../rda-model/tests/fixtures/message.json");
    let frame = format!(r#"{{"op":0,"s":1,"t":"MESSAGE_CREATE","d":{message}}}"#);
    let size = frame.len() + size_of::<MessageCreate>();
    let parsed = envelope(
        0,
        &Stages::new(),
        &RealClock::new(),
        ShardEvent::Dispatch {
            charge: budget.try_charge(frame.len()).unwrap(),
            seq: None,
            frame: Bytes::from(frame),
            received_at: Mono::ZERO,
            trace: None,
        },
        None,
    );
    assert!(matches!(
        parsed.payload,
        Payload::Event(DispatchEvent::MessageCreate(_))
    ));
    let kib = u32::try_from(size.div_ceil(1024)).unwrap();
    assert_eq!(parsed.charge.as_ref().unwrap().kib(), kib);
    assert_eq!(budget.usage_kib().0, kib);
    drop(parsed);
    assert_eq!(budget.usage_kib().0, 0);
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
                trace: None,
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

/// A `GUILD_DELETE` frame with sequence number `seq`; padded past the
/// parse pool threshold if `large`, with an unparsable ID if `broken`.
fn guild_delete(seq: u64, large: bool, broken: bool) -> String {
    let id = if broken { "true" } else { r#""1""# };
    let padding = if large {
        "x".repeat(LARGE_PAYLOAD_BYTES)
    } else {
        String::new()
    };
    format!(r#"{{"op":0,"s":{seq},"t":"GUILD_DELETE","d":{{"id":{id},"padding":"{padding}"}}}}"#)
}

/// Records each dispatched event: its sequence number and payload kind.
#[derive(Default)]
struct Recorder {
    seen: Mutex<Vec<(Option<u64>, &'static str)>>,
}

impl Recorder {
    async fn wait_for(&self, count: usize) -> Vec<(Option<u64>, &'static str)> {
        while self.seen.lock().unwrap().len() < count {
            RealClock::new().sleep(Duration::from_millis(1)).await;
        }
        self.seen.lock().unwrap().clone()
    }
}

impl Dispatch for Recorder {
    fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
        let kind = match envelope.payload {
            Payload::Event(DispatchEvent::GuildDelete(_)) => "event",
            Payload::ParseError(_) => "parse error",
            _ => "other",
        };
        self.seen.lock().unwrap().push((envelope.seq, kind));
        Ok(())
    }

    fn abandon_heaviest_key(&self) -> usize {
        0
    }
}

/// Runs a processing task with `pool` over `frames` until they are all
/// dispatched; `pause` runs once the frames are queued.
async fn run_frames(
    pool: ParsePool,
    frames: Vec<String>,
    pause: impl AsyncFnOnce(&Recorder),
) -> Vec<(Option<u64>, &'static str)> {
    let budget = ByteBudget::new(16 * 1024 * 1024)
        .unwrap()
        .shard(16 * 1024 * 1024, 0)
        .unwrap();
    let mut watermark = Watermark::new(64);
    let (sender, receiver) = mpsc::channel(8);
    let count = frames.len();
    let dispatch = Arc::new(Recorder::default());
    let task = tokio::spawn(run(
        0,
        receiver,
        dispatch.clone(),
        Stages::new().parse_pool(pool),
        Arc::new(RealClock::new()),
        Cancellation::new(),
    ));
    for (seq, frame) in (1..).zip(frames) {
        sender
            .send(ShardEvent::Dispatch {
                charge: budget.try_charge(frame.len()).unwrap(),
                seq: watermark.issue(seq, Mono::ZERO),
                frame: Bytes::from(frame),
                received_at: Mono::ZERO,
                trace: None,
            })
            .await
            .unwrap();
    }
    pause(&dispatch).await;
    let seen = dispatch.wait_for(count).await;
    drop(sender);
    task.await.unwrap();
    assert_eq!(watermark.advance(Mono::ZERO), count as u64);
    assert_eq!(budget.usage_kib().0, 0, "every charge was released");
    seen
}

#[tokio::test]
async fn large_frames_go_to_the_pool_and_events_stay_in_order() {
    let pool = ParsePool::with_threads(NonZeroUsize::MIN, Arc::new(RealClock::new())).unwrap();
    // Hold the pool's only thread, so the large frames wait.
    let (release, gate) = std::sync::mpsc::channel::<()>();
    pool.run(move || {
        let _ = gate.recv();
    });
    let frames = vec![
        guild_delete(1, true, false),
        guild_delete(2, false, false),
        // Waits for the pool's permit, which the first frame holds.
        guild_delete(3, true, false),
        guild_delete(4, false, false),
    ];
    let seen = run_frames(pool.clone(), frames, async |dispatch: &Recorder| {
        RealClock::new().sleep(Duration::from_millis(50)).await;
        // The small frames were not dispatched ahead of the large one.
        assert!(dispatch.seen.lock().unwrap().is_empty());
        release.send(()).unwrap();
    })
    .await;
    let expected: Vec<_> = (1..=4).map(|seq| (Some(seq), "event")).collect();
    assert_eq!(seen, expected);
    let stats = pool.stats();
    assert_eq!((stats.parsed, stats.panics, stats.waits), (2, 0, 2));
    assert!(stats.wait_max >= Duration::from_millis(40), "{stats:?}");
    assert!(stats.wait_total >= stats.wait_max);
}

#[tokio::test]
async fn a_large_frame_that_does_not_parse_is_a_parse_error_in_order() {
    let pool = ParsePool::with_threads(NonZeroUsize::MIN, Arc::new(RealClock::new())).unwrap();
    let frames = vec![guild_delete(1, true, true), guild_delete(2, false, false)];
    let seen = run_frames(pool.clone(), frames, async |_: &Recorder| {}).await;
    assert_eq!(seen, [(Some(1), "parse error"), (Some(2), "event")]);
    assert_eq!(pool.stats().parsed, 1);
}

#[tokio::test]
async fn after_shutdown_large_frames_are_parsed_on_the_task() {
    let pool =
        ParsePool::with_threads(NonZeroUsize::new(2).unwrap(), Arc::new(RealClock::new())).unwrap();
    assert_eq!(pool.stats().threads, 2);
    pool.shutdown().await;
    assert_eq!(pool.stats().threads, 0, "every thread exited");
    pool.shutdown().await;
    let frames = vec![guild_delete(1, true, false), guild_delete(2, false, false)];
    let seen = run_frames(pool.clone(), frames, async |_: &Recorder| {}).await;
    assert_eq!(seen, [(Some(1), "event"), (Some(2), "event")]);
    assert_eq!(pool.stats().parsed, 0);
}

#[test]
fn a_parse_that_panicked_on_the_pool_counts_as_the_first_attempt() {
    let mut watermark = Watermark::new(64);
    let token = watermark.issue(9, Mono::ZERO);
    let frame = Bytes::from(guild_delete(9, false, false));
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&attempts);
    let poison = Stages {
        probe: Some(Arc::new(move |_: &Payload| {
            counter.fetch_add(1, Ordering::SeqCst);
            panic!("poison");
        })),
        ..Stages::new()
    };
    let (payload, _) = process(1, &poison, frame.clone(), token.as_ref(), Some(None));
    assert_eq!(attempts.load(Ordering::SeqCst), 1, "one retry on the task");
    assert!(matches!(
        payload,
        Payload::Lifecycle(Lifecycle::Quarantined(_))
    ));
    assert_eq!(poison.quarantined().total(), 1);

    // Without the panic, the retry on the task parses the frame.
    let (payload, _) = process(1, &Stages::new(), frame, token.as_ref(), Some(None));
    assert!(matches!(
        payload,
        Payload::Event(DispatchEvent::GuildDelete(_))
    ));
}

#[test]
fn what_parsing_tolerated_is_counted_in_the_stages_sink() {
    use rda_base::metrics::{self, Registry};

    let registry = Arc::new(Registry::new());
    let stages = Stages::new().metrics(Arc::clone(&registry) as _);
    let mut guild: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../rda-model/tests/fixtures/guild_create.json"
    ))
    .unwrap();
    guild["channels"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({"id": false, "type": 0}));
    guild["members"][0].as_object_mut().unwrap().remove("deaf");
    let frame = Bytes::from(format!(
        r#"{{"op":0,"s":1,"t":"GUILD_CREATE","d":{guild}}}"#
    ));

    // Parsed on the task, and on the pool.
    let (payload, _) = process(1, &stages, frame.clone(), None, None);
    let Payload::Event(DispatchEvent::GuildCreate(created)) = payload else {
        panic!("expected GUILD_CREATE, got {payload:?}");
    };
    let rda_model::gateway::GuildCreate::Available(created) = *created else {
        panic!("expected an available guild");
    };
    assert_eq!(created.channels.len(), 2, "the bad channel is left out");
    let mut report = DecodeReport::new();
    let pooled = parse_reported(frame, &mut report);
    let _ = process(1, &stages, Bytes::new(), None, Some(Some((pooled, report))));

    let dropped = registry.value(
        metrics::MODEL_ELEMENTS_DEGRADED_TOTAL,
        &["Channel", "dropped"],
    );
    let missing = registry.value(metrics::MODEL_MISSING_FIELD_TOTAL, &["GuildMember", "deaf"]);
    assert_eq!((dropped, missing), (Some(2.0), Some(2.0)));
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
        format!(r#"{{"id":"2","guild_id":"1","type":0,"name":"{name}","position":0,"flags":0}}"#)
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
#[test]
fn a_dropped_guild_create_marks_its_guild_for_a_refetch() {
    use crate::shard::task::OversizedMessage;

    let cache = Arc::new(rda_cache::Cache::new());
    let stages = Stages::new().cache(Arc::clone(&cache));
    let guild = rda_model::id::GuildId::new(4).unwrap();
    let dropped = |event, guild_id| OversizedMessage {
        event,
        guild_id,
        bytes: 9000,
    };
    for notice in [
        dropped(None, None),
        dropped(Some(EventKind::GuildUpdate), Some(guild)),
    ] {
        let envelope = envelope(
            0,
            &stages,
            &RealClock::new(),
            ShardEvent::Oversized(notice),
            None,
        );
        assert!(matches!(
            envelope.payload,
            Payload::Lifecycle(Lifecycle::Oversized(seen)) if seen == notice
        ));
    }
    assert_eq!(cache.guild_count(), 0, "only a GUILD_CREATE is fetched");
    let notice = dropped(Some(EventKind::GuildCreate), Some(guild));
    let _ = envelope(
        0,
        &stages,
        &RealClock::new(),
        ShardEvent::Oversized(notice),
        None,
    );
    assert_eq!(
        cache.guild(guild).map(|cached| cached.state()),
        Some(rda_cache::GuildCacheState::Suspect)
    );
}

#[cfg(feature = "cache")]
#[test]
fn events_that_do_not_parse_mark_their_guild_for_a_refresh() {
    use rda_cache::GuildCacheState;

    let cache = Arc::new(rda_cache::Cache::new());
    let stages = Stages::new().cache(Arc::clone(&cache));
    let frame = |kind: &str, data: &str| {
        Bytes::from(format!(r#"{{"op":0,"s":1,"t":"{kind}","d":{data}}}"#))
    };
    let state = |id: u64| {
        cache
            .guild(rda_model::id::GuildId::new(id).unwrap())
            .map(|guild| guild.state())
    };
    let _ = stages.run(
        parse(frame("GUILD_CREATE", r#"{"id":"1","unavailable":true}"#)),
        None,
    );
    assert_eq!(state(1), Some(GuildCacheState::Unavailable));
    // Events that say nothing about the guild's own data leave it alone.
    for (kind, data) in [
        ("MESSAGE_CREATE", r#"{"id":"2","guild_id":"1","content":7}"#),
        ("TYPING_START", r#"{"guild_id":"1","timestamp":"now"}"#),
        ("PRESENCE_UPDATE", r#"{"guild_id":"1","user":7}"#),
    ] {
        let (payload, _) = stages.run(parse(frame(kind, data)), None);
        assert!(matches!(payload, Payload::ParseError(_)), "{kind}");
    }
    assert_eq!(state(1), Some(GuildCacheState::Unavailable));
    assert_eq!(cache.suspect_marks(), 0);
    // A channel with a type of the wrong kind: the event is lost, so
    // the guild's channels may be out of date.
    let (payload, _) = stages.run(
        parse(frame(
            "CHANNEL_UPDATE",
            r#"{"id":"2","guild_id":"1","type":"text"}"#,
        )),
        None,
    );
    assert!(matches!(&payload, Payload::ParseError(failed)
        if failed.guild_id() == rda_model::id::GuildId::new(1)));
    assert_eq!(state(1), Some(GuildCacheState::Suspect));
    assert_eq!(cache.suspect_marks(), 1);
    // A guild the cache does not know gains nothing from a lost update.
    let _ = stages.run(
        parse(frame("CHANNEL_UPDATE", r#"{"id":"2","guild_id":"3"}"#)),
        None,
    );
    assert_eq!(state(3), None);
    // A lost GUILD_CREATE adds the guild, so it is fetched over REST.
    let _ = stages.run(
        parse(frame("GUILD_CREATE", r#"{"id":"4","roles":"none"}"#)),
        None,
    );
    assert_eq!(state(4), Some(GuildCacheState::Suspect));
    assert_eq!(cache.suspect_marks(), 2);
}

/// Shards that wait to replace others, of which guild 1 has one that
/// serves.
#[cfg(feature = "cache")]
struct Replacement(Mutex<StandbyState>);

#[cfg(feature = "cache")]
impl Standby for Replacement {
    fn state(&self) -> StandbyState {
        *self.0.lock().unwrap()
    }

    fn is_served(&self, guild: rda_model::id::GuildId) -> bool {
        guild.get() == 1
    }
}

#[cfg(feature = "cache")]
#[test]
fn waiting_shards_leave_the_guilds_of_the_serving_ones_alone() {
    use rda_cache::{EventPosition, GuildCacheState};

    let cache = Arc::new(rda_cache::Cache::new());
    let serving = Stages::new().cache(Arc::clone(&cache));
    let standby = Arc::new(Replacement(Mutex::new(StandbyState::Waiting)));
    let waiting = serving.clone().standby(Arc::clone(&standby) as _);
    let guild = |id: u64| rda_model::id::GuildId::new(id).unwrap();
    // The positions of a new generation are above every earlier one.
    let run = |stages: &Stages, (epoch, seq): (u64, u64), kind: &str, data: String| {
        let frame = Bytes::from(format!(r#"{{"op":0,"s":1,"t":"{kind}","d":{data}}}"#));
        let token = SeqToken::external(1, 1, || {}).ordered_at(epoch, seq);
        let payload = parse(frame);
        assert!(matches!(payload, Payload::Event(_)), "{kind}: {payload:?}");
        let _ = stages.run(payload, Some(&token));
    };
    let create = |id: u64, name: &str| {
        include_str!("../../../../rda-model/tests/fixtures/guild_create.json")
            .replacen("197038439483310086", &id.to_string(), 1)
            .replacen("Discord Testers", name, 1)
    };
    let name = |id: u64| {
        cache.guild(guild(id)).and_then(|cached| {
            cached
                .structure()
                .guild()
                .map(|guild| guild.name.to_string())
        })
    };

    run(&serving, (1, 1), "GUILD_CREATE", create(1, "Served"));
    run(&waiting, (100, 1), "GUILD_CREATE", create(1, "Replaced"));
    run(&waiting, (100, 2), "GUILD_CREATE", create(2, "Added"));
    assert_eq!(name(1).as_deref(), Some("Served"));
    assert_eq!(name(2).as_deref(), Some("Added"));
    // Other events count, but leave no position behind: the serving
    // shard's next event is none the cache has seen.
    let role = |id: u64| {
        format!(
            r#"{{"guild_id":"1","role":{{"id":"{id}","name":"r","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":1,"permissions":"0","managed":false,"mentionable":false,"flags":0}}}}"#
        )
    };
    let has_role = |id: u64| {
        let id = rda_model::id::RoleId::new(id).unwrap();
        cache
            .guild(guild(1))
            .unwrap()
            .structure()
            .role(id)
            .is_some()
    };
    run(&waiting, (100, 3), "GUILD_ROLE_CREATE", role(11));
    assert!(has_role(11));
    assert_eq!(
        cache.guild(guild(1)).unwrap().applied(),
        Some(EventPosition::new(1, 1))
    );
    run(&serving, (1, 2), "GUILD_ROLE_CREATE", role(12));
    assert!(has_role(12));

    // Given up: what is still on its way changes nothing.
    *standby.0.lock().unwrap() = StandbyState::Discarded;
    run(&waiting, (100, 4), "GUILD_ROLE_CREATE", role(13));
    run(&waiting, (100, 5), "GUILD_CREATE", create(3, "Late"));
    assert!(!has_role(13));
    assert_eq!(name(3), None);

    // Taken over: applied like any shard's events, with positions.
    *standby.0.lock().unwrap() = StandbyState::Serving;
    run(&waiting, (100, 6), "GUILD_CREATE", create(1, "Replaced"));
    assert_eq!(name(1).as_deref(), Some("Replaced"));
    let replaced = cache.guild(guild(1)).unwrap();
    assert_eq!(replaced.applied(), Some(EventPosition::new(100, 6)));
    assert_eq!(replaced.state(), GuildCacheState::Ready);
}

#[cfg(feature = "cache")]
#[test]
fn external_tokens_order_the_cache_only_with_a_position_and_skip_ready() {
    let cache = Arc::new(rda_cache::Cache::new());
    let stages = Stages::new().cache(Arc::clone(&cache));
    let frame = |kind: &str, data: &str| {
        Bytes::from(format!(r#"{{"op":0,"s":1,"t":"{kind}","d":{data}}}"#))
    };
    let external = |position: Option<(u64, u64)>| {
        let token = SeqToken::external(1, 1, || {});
        match position {
            Some((major, minor)) => token.ordered_at(major, minor),
            None => token,
        }
    };
    let guild = rda_model::id::GuildId::new(1).unwrap();
    let create = frame("GUILD_CREATE", r#"{"id":"1","unavailable":true}"#);
    let _ = stages.run(parse(create), Some(&external(Some((10, 0)))));
    let applied = cache.guild(guild).unwrap().applied();
    assert_eq!(applied, Some(rda_cache::EventPosition::new(10, 0)));
    // An earlier stream position is a repeat; no position, no check.
    let delete = frame("GUILD_DELETE", r#"{"id":"1"}"#);
    let _ = stages.run(parse(delete.clone()), Some(&external(Some((9, 5)))));
    assert!(cache.guild(guild).is_some(), "repeat skipped");
    let _ = stages.run(parse(delete), Some(&external(None)));
    assert!(cache.guild(guild).is_none());
    // A READY from elsewhere adds no guilds; the control lists do.
    let ready = frame(
        "READY",
        r#"{"v":10,"user":{"id":"42","username":"b","discriminator":"0","avatar":null,"global_name":null},"guilds":[{"id":"7","unavailable":true}],"session_id":"s","resume_gateway_url":"wss://x","shard":[0,1],"application":{"id":"42","flags":0}}"#,
    );
    let (payload, _) = stages.run(parse(ready), Some(&external(Some((11, 0)))));
    assert!(matches!(payload, Payload::Event(DispatchEvent::Ready(_))));
    assert_eq!(cache.guild_count(), 0);
}

#[cfg(all(feature = "cache", feature = "unstable-event-source"))]
#[tokio::test]
async fn control_envelopes_update_the_cache_and_are_not_dispatched() {
    use crate::source::control::ShardGuilds;
    let budget = ByteBudget::new(1024 * 1024)
        .unwrap()
        .shard(1024 * 1024, 0)
        .unwrap();
    let (sender, receiver) = mpsc::channel(8);
    let create = Bytes::from_static(
        br#"{"op":0,"s":1,"t":"GUILD_CREATE","d":{"id":"1","unavailable":true}}"#,
    );
    let ready = br#"{"op":0,"s":1,"t":"READY","d":{"user":{"id":"42"},"guilds":[],"shard":[0,1]}}"#;
    let control = ShardGuilds::from_ready(ready, 0, 1, 1).unwrap()[0].frame();
    for frame in [create, control] {
        sender
            .send(ShardEvent::Dispatch {
                charge: budget.try_charge(frame.len()).unwrap(),
                seq: Some(SeqToken::external(1, 1, || {})),
                frame,
                received_at: Mono::ZERO,
                trace: None,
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
    assert_eq!(dispatch.seen.lock().unwrap().len(), 1, "only GUILD_CREATE");
    assert_eq!(cache.guild_count(), 0, "the empty list removed the guild");
    assert_eq!(cache.current_user_id().map(|id| id.get()), Some(42));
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
                trace: None,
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

/// Keeps every dispatched envelope.
#[cfg(feature = "cache")]
#[derive(Default)]
struct Keeps {
    envelopes: Mutex<Vec<Envelope>>,
}

#[cfg(feature = "cache")]
impl Dispatch for Keeps {
    fn try_dispatch(&self, envelope: Envelope) -> Result<(), Overflow> {
        self.envelopes.lock().unwrap().push(envelope);
        Ok(())
    }

    fn abandon_heaviest_key(&self) -> usize {
        0
    }
}

#[cfg(feature = "cache")]
#[tokio::test(start_paused = true)]
async fn a_guild_a_command_removed_is_announced_as_a_guild_delete() {
    let cache = Arc::new(rda_cache::Cache::new());
    let mut ready = br#"{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[],"user":{"id":"1","username":"b","discriminator":"0","global_name":null,"avatar":null},"application":{"id":"1","flags":0}}"#.to_vec();
    cache.apply(&DispatchEvent::from_json(EventKind::Ready, &mut ready).unwrap());
    let mut create =
        include_bytes!("../../../../rda-model/tests/fixtures/guild_create.json").to_vec();
    cache.apply(&DispatchEvent::from_json(EventKind::GuildCreate, &mut create).unwrap());
    let guild = rda_model::id::GuildId::new(197_038_439_483_310_086).unwrap();
    let base_version = cache.guild(guild).unwrap().version();
    // A REST request showed the bot is no longer in the guild.
    cache
        .submit(rda_cache::CacheCommand::remove_guild(guild, base_version))
        .unwrap();

    let (_sender, receiver) = mpsc::channel(1);
    let dispatch = Arc::new(Keeps::default());
    let cancel = Cancellation::new();
    let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
    let task = tokio::spawn(run(
        0,
        receiver,
        dispatch.clone(),
        Stages::new().cache(cache.clone()),
        Arc::new(clock.clone()),
        cancel.clone(),
    ));
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(cache.guild(guild).is_none());
    {
        let envelopes = dispatch.envelopes.lock().unwrap();
        let [envelope] = &envelopes[..] else {
            panic!("one announcement expected: {envelopes:?}");
        };
        assert_eq!((envelope.shard, envelope.seq), (0, None));
        let Payload::Event(DispatchEvent::GuildDelete(deleted)) = &envelope.payload else {
            panic!("not a GUILD_DELETE: {:?}", envelope.payload);
        };
        assert_eq!((deleted.id, deleted.unavailable), (guild, None));
        assert!(
            matches!(&envelope.old, Some(rda_cache::OldValue::Guild(old)) if old.name == "Discord Testers")
        );
    }
    // A removal that is skipped (the bot was added back since the
    // request) announces nothing.
    let mut create =
        include_bytes!("../../../../rda-model/tests/fixtures/guild_create.json").to_vec();
    cache.apply(&DispatchEvent::from_json(EventKind::GuildCreate, &mut create).unwrap());
    cache
        .submit(rda_cache::CacheCommand::remove_guild(guild, base_version))
        .unwrap();
    clock.advance(COMMAND_TICK).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(cache.guild(guild).is_some());
    assert_eq!(dispatch.envelopes.lock().unwrap().len(), 1);
    cancel.cancel();
    task.await.unwrap();
}

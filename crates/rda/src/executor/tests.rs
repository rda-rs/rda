use std::sync::Mutex;

use bytes::Bytes;
use rda_base::time::Mono;
use rda_gateway::pipeline::budget::{ByteBudget, ShardBudget};
use rda_gateway::pipeline::process::parse;
use rda_rt::tokio::RealClock;
use tokio::sync::{Notify, oneshot};

use super::*;

/// A CHANNEL_PINS_UPDATE envelope: its key is the channel.
fn pins(channel: u64, seq: u64) -> Envelope {
    let frame = format!(
        r#"{{"op":0,"s":{seq},"t":"CHANNEL_PINS_UPDATE","d":{{"channel_id":"{channel}","last_pin_timestamp":null}}}}"#
    );
    let mut envelope = Envelope::new(0, Mono::from_nanos(0), parse(Bytes::from(frame)));
    envelope.seq = Some(seq);
    envelope
}

fn executor(handler: impl EventHandler, config: ExecutorConfig) -> (Executor, TaskTracker) {
    let tracker = TaskTracker::new();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    (
        Executor::new(handler, clock, tracker.clone(), config),
        tracker,
    )
}

/// Lets spawned tasks run until nothing is left to do.
async fn settle() {
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(start_paused = true)]
async fn one_key_runs_in_order_while_other_keys_run_in_parallel() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let gate = Arc::new(Notify::new());
    let handler = {
        let (log, gate) = (Arc::clone(&log), Arc::clone(&gate));
        move |envelope: Envelope| {
            let (log, gate) = (Arc::clone(&log), Arc::clone(&gate));
            async move {
                let seq = envelope.seq.unwrap();
                if seq == 1 {
                    // The first event of channel 10 waits.
                    gate.notified().await;
                }
                log.lock().unwrap().push(seq);
            }
        }
    };
    let (executor, _tracker) = executor(handler, ExecutorConfig::default());
    for (channel, seq) in [(10, 1), (10, 2), (20, 3), (10, 4), (20, 5)] {
        executor.try_dispatch(pins(channel, seq)).unwrap();
    }
    settle().await;
    assert_eq!(
        *log.lock().unwrap(),
        [3, 5],
        "channel 20 is not held up by channel 10"
    );
    assert_eq!(executor.stats().queued, 2);
    gate.notify_one();
    settle().await;
    assert_eq!(
        *log.lock().unwrap(),
        [3, 5, 1, 2, 4],
        "channel 10 in Discord's order"
    );
    assert_eq!(executor.stats().active_keys, 0, "idle keys retire");
}

/// Offers 100 events of one MiB, spread over `channels` channels (of guild 1,
/// or direct messages without `guild`), charged to `budget`; `false` when the
/// shard had no room for one.
async fn flood(executor: &Executor, budget: &ShardBudget, guild: bool, channels: u64) -> bool {
    for seq in 0..100 {
        let Ok(charge) = budget.try_charge(1024 * 1024) else {
            return false;
        };
        let mut event = if guild {
            pins_in_guild(10 + seq % channels, seq)
        } else {
            pins(10 + seq % channels, seq)
        };
        event.charge = Some(charge);
        executor.try_dispatch(event).unwrap();
        settle().await;
    }
    true
}

fn default_budget() -> ShardBudget {
    let cap = 64 * 1024 * 1024;
    ByteBudget::new(cap).unwrap().shard(cap, 1024).unwrap()
}

fn pins_in_guild(channel: u64, seq: u64) -> Envelope {
    let frame = format!(
        r#"{{"op":0,"s":{seq},"t":"CHANNEL_PINS_UPDATE","d":{{"channel_id":"{channel}","guild_id":"1","last_pin_timestamp":null}}}}"#
    );
    Envelope::new(0, Mono::from_nanos(0), parse(Bytes::from(frame)))
}

#[tokio::test(start_paused = true)]
async fn a_few_stuck_channels_do_not_fill_the_shard() {
    let handler = |envelope: Envelope| async move {
        std::future::pending::<()>().await;
        drop(envelope);
    };
    let (executor, _tracker) = executor(handler, ExecutorConfig::default());
    let budget = default_budget();
    assert!(flood(&executor, &budget, false, 10).await);
    let stats = executor.stats();
    assert!(stats.abandoned > 0 && stats.queued > 0, "{stats:?}");
}

#[tokio::test(start_paused = true)]
async fn events_behind_a_stuck_barrier_do_not_fill_the_shard() {
    let handler = |envelope: Envelope| async move {
        std::future::pending::<()>().await;
        drop(envelope);
    };
    let (executor, _tracker) = executor(handler, ExecutorConfig::default());
    let gone = r#"{"op":0,"s":1,"t":"GUILD_DELETE","d":{"id":"1","unavailable":false}}"#;
    let gone = parse(Bytes::from_static(gone.as_bytes()));
    executor
        .try_dispatch(Envelope::new(0, Mono::from_nanos(0), gone))
        .unwrap();
    let budget = default_budget();
    assert!(flood(&executor, &budget, true, 100).await);
    assert!(executor.stats().abandoned > 0);
}

#[tokio::test(start_paused = true)]
async fn handlers_run_in_the_trace_their_event_carried() {
    use rda_base::trace::{self, TraceContext};

    let seen = Arc::new(Mutex::new(Vec::new()));
    let handler = {
        let seen = Arc::clone(&seen);
        move |_: Envelope| {
            let seen = Arc::clone(&seen);
            async move {
                tokio::task::yield_now().await;
                seen.lock().unwrap().push(trace::current());
            }
        }
    };
    let (executor, _tracker) = executor(handler, ExecutorConfig::default());
    let parent =
        TraceContext::from_traceparent("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01")
            .unwrap();
    executor
        .try_dispatch(pins(10, 1).with_trace(Some(parent)))
        .unwrap();
    executor.try_dispatch(pins(20, 2)).unwrap();
    settle().await;
    let seen = seen.lock().unwrap();
    let traces: Vec<TraceContext> = seen.iter().map(|trace| trace.unwrap()).collect();
    let continued = traces
        .iter()
        .find(|trace| trace.trace_id() == parent.trace_id())
        .expect("the carried trace is continued");
    assert_ne!(
        continued.span_id(),
        parent.span_id(),
        "in a span of its own"
    );
    assert!(
        traces
            .iter()
            .any(|trace| trace.trace_id() != parent.trace_id()),
        "an event without a trace starts one"
    );
}

#[tokio::test(start_paused = true)]
async fn queue_depths_and_stuck_keys_are_reported() {
    use rda_base::metrics::Registry;

    let handler = |envelope: Envelope| async move {
        if envelope.seq == Some(1) {
            // Holds channel 10 past the slow-handler mark.
            RealClock::new().sleep(Duration::from_secs(4)).await;
        }
    };
    let registry = Arc::new(Registry::new());
    let config = ExecutorConfig {
        metrics: Some(Arc::clone(&registry) as _),
        ..ExecutorConfig::default()
    };
    let (executor, _tracker) = executor(handler, config);
    let stuck = || registry.value(metrics::EXECUTOR_KEY_STUCK_TOTAL, &[]);
    // Channel 10 gets three events before its drain task runs, so they
    // wait 1, 2 and 3 deep; channel 20's one event waits alone.
    for (channel, seq) in [(10, 1), (10, 2), (10, 3), (20, 4)] {
        executor.try_dispatch(pins(channel, seq)).unwrap();
    }
    assert_eq!(
        registry.value(metrics::EXECUTOR_KEY_QUEUE_DEPTH, &[]),
        Some(4.0),
        "one observation per queued event"
    );
    assert!(
        registry
            .render()
            .contains("rda_executor_key_queue_depth_sum 7\n"),
        "{}",
        registry.render()
    );
    assert_eq!(stuck(), None);
    RealClock::new().sleep(Duration::from_secs(5)).await;
    assert_eq!(stuck(), Some(1.0), "the handler of event 1 held its key");
    assert_eq!(executor.stats().slow_handlers, 1);
}

#[tokio::test(start_paused = true)]
async fn the_global_limit_counts_running_handlers_only() {
    let running = Arc::new(AtomicU64::new(0));
    let most = Arc::new(AtomicU64::new(0));
    let handler = {
        let (running, most) = (Arc::clone(&running), Arc::clone(&most));
        move |_: Envelope| {
            let (running, most) = (Arc::clone(&running), Arc::clone(&most));
            async move {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                RealClock::new().sleep(Duration::from_millis(10)).await;
                running.fetch_sub(1, Ordering::SeqCst);
            }
        }
    };
    let config = ExecutorConfig {
        max_concurrent_handlers: NonZeroUsize::new(2).unwrap(),
        ..ExecutorConfig::default()
    };
    let (executor, _tracker) = executor(handler, config);
    for seq in 0..10 {
        executor.try_dispatch(pins(100 + seq, seq)).unwrap();
    }
    RealClock::new().sleep(Duration::from_secs(1)).await;
    assert_eq!(most.load(Ordering::SeqCst), 2);
    assert_eq!(executor.stats().active_keys, 0);
}

#[tokio::test(start_paused = true)]
async fn one_guild_leaves_places_for_the_others() {
    let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
    let handler = move |envelope: Envelope| {
        let _ = started.send(envelope.seq.unwrap());
        async move {
            RealClock::new().sleep(Duration::from_secs(10)).await;
            drop(envelope);
        }
    };
    let config = ExecutorConfig {
        max_concurrent_handlers: NonZeroUsize::new(8).unwrap(),
        ..ExecutorConfig::default()
    };
    let (executor, _tracker) = executor(handler, config);
    let pins_in = |guild: u64, channel: u64, seq: u64| {
        frame(
            seq,
            "CHANNEL_PINS_UPDATE",
            &format!(
                r#"{{"channel_id":"{channel}","guild_id":"{guild}","last_pin_timestamp":null}}"#
            ),
        )
    };
    // A raid: one hundred channels of guild 1, each with a slow handler.
    for seq in 1..=100 {
        executor.try_dispatch(pins_in(1, 1000 + seq, seq)).unwrap();
        settle().await;
    }
    // Four places while they are plenty, then the guild's quarter.
    let mut running = 0;
    while starts.try_recv().is_ok() {
        running += 1;
    }
    assert_eq!(running, 6);
    executor.try_dispatch(pins_in(2, 5000, 500)).unwrap();
    settle().await;
    assert_eq!(starts.try_recv(), Ok(500), "guild 2 does not wait");
    // Every event of the raid runs in the end, and nothing is left behind.
    RealClock::new().sleep(Duration::from_secs(600)).await;
    while starts.try_recv().is_ok() {
        running += 1;
    }
    assert_eq!(running, 100);
    assert_eq!(executor.stats().active_keys, 0);
    assert!(lock(&executor.inner.places.guilds).is_empty());
}

#[tokio::test(start_paused = true)]
async fn panics_and_timeouts_lose_only_their_event() {
    let done = Arc::new(Mutex::new(Vec::new()));
    let handler = {
        let done = Arc::clone(&done);
        move |envelope: Envelope| {
            let done = Arc::clone(&done);
            async move {
                match envelope.seq.unwrap() {
                    1 => panic!("handler bug"),
                    2 => std::future::pending().await,
                    seq => done.lock().unwrap().push(seq),
                }
            }
        }
    };
    let config = ExecutorConfig {
        handler_timeout: Duration::from_secs(5),
        ..ExecutorConfig::default()
    };
    let (executor, _tracker) = executor(handler, config);
    for seq in 1..=3 {
        executor.try_dispatch(pins(10, seq)).unwrap();
    }
    RealClock::new().sleep(Duration::from_secs(6)).await;
    assert_eq!(*done.lock().unwrap(), [3]);
    let stats = executor.stats();
    assert_eq!((stats.panics, stats.timeouts, stats.active_keys), (1, 1, 0));
    assert_eq!(
        stats.slow_handlers, 1,
        "the stuck handler held its key past 3 s"
    );
}

#[tokio::test(start_paused = true)]
async fn handlers_holding_their_key_too_long_are_counted_once_and_still_finish() {
    let done = Arc::new(AtomicU64::new(0));
    let handler = {
        let done = Arc::clone(&done);
        move |envelope: Envelope| {
            let done = Arc::clone(&done);
            async move {
                let seconds = if envelope.seq == Some(1) { 10 } else { 1 };
                RealClock::new().sleep(Duration::from_secs(seconds)).await;
                done.fetch_add(1, Ordering::Relaxed);
            }
        }
    };
    let (executor, _tracker) = executor(handler, ExecutorConfig::default());
    executor.try_dispatch(pins(10, 1)).unwrap();
    executor.try_dispatch(pins(20, 2)).unwrap();
    RealClock::new().sleep(Duration::from_secs(11)).await;
    assert_eq!(done.load(Ordering::Relaxed), 2);
    let stats = executor.stats();
    assert_eq!((stats.slow_handlers, stats.timeouts), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn the_ladder_can_abandon_the_heaviest_key_and_shutdown_drops_the_rest() {
    let (release, wait) = oneshot::channel::<()>();
    let wait = Arc::new(tokio::sync::Mutex::new(Some(wait)));
    let ran = Arc::new(AtomicU64::new(0));
    let handler = {
        let (wait, ran) = (Arc::clone(&wait), Arc::clone(&ran));
        move |_: Envelope| {
            let (wait, ran) = (Arc::clone(&wait), Arc::clone(&ran));
            async move {
                ran.fetch_add(1, Ordering::SeqCst);
                if let Some(wait) = wait.lock().await.take() {
                    let _ = wait.await;
                }
            }
        }
    };
    let (executor, tracker) = executor(handler, ExecutorConfig::default());
    for seq in 1..=4 {
        executor.try_dispatch(pins(10, seq)).unwrap();
    }
    settle().await;
    // Weights are zero without budget charges, so nothing is "heaviest".
    assert_eq!(executor.abandon_heaviest_key(), 0);
    assert_eq!(executor.stats().queued, 3);

    tracker.cancellation().cancel();
    drop(release);
    settle().await;
    let stats = executor.stats();
    assert_eq!(
        (stats.active_keys, stats.queued),
        (0, 0),
        "shutdown empties the lanes"
    );
    assert_eq!(stats.left_at_shutdown, 3, "and says how many were left");
    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "queued events do not run after shutdown"
    );
}

fn frame(seq: u64, t: &str, d: &str) -> Envelope {
    let frame = format!(r#"{{"op":0,"s":{seq},"t":"{t}","d":{d}}}"#);
    let mut envelope = Envelope::new(0, Mono::from_nanos(0), parse(Bytes::from(frame)));
    envelope.seq = Some(seq);
    envelope
}

fn role_delete(seq: u64) -> Envelope {
    frame(
        seq,
        "GUILD_ROLE_DELETE",
        r#"{"guild_id":"5","role_id":"1"}"#,
    )
}

fn guild_delete(seq: u64) -> Envelope {
    frame(seq, "GUILD_DELETE", r#"{"id":"5","unavailable":false}"#)
}

/// A handler that logs sequence numbers; `hold` lists the ones that wait for
/// `gate` (and `forever` the ones that never finish).
fn logging(
    log: &Arc<Mutex<Vec<u64>>>,
    gate: &Arc<Notify>,
    hold: &'static [u64],
    forever: &'static [u64],
) -> impl EventHandler {
    let (log, gate) = (Arc::clone(log), Arc::clone(gate));
    move |envelope: Envelope| {
        let (log, gate) = (Arc::clone(&log), Arc::clone(&gate));
        async move {
            let seq = envelope.seq.unwrap();
            if forever.contains(&seq) {
                std::future::pending::<()>().await;
            }
            if hold.contains(&seq) {
                gate.notified().await;
            }
            log.lock().unwrap().push(seq);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_guild_delete_waits_for_the_guilds_earlier_events_and_holds_later_ones() {
    let (log, gate) = (Arc::default(), Arc::new(Notify::new()));
    let (executor, _tracker) = executor(logging(&log, &gate, &[1], &[]), ExecutorConfig::default());
    executor.try_dispatch(role_delete(1)).unwrap();
    executor.try_dispatch(guild_delete(2)).unwrap();
    executor.try_dispatch(role_delete(3)).unwrap();
    executor.try_dispatch(pins(10, 4)).unwrap();
    executor
        .try_dispatch(frame(
            5,
            "CHANNEL_PINS_UPDATE",
            r#"{"guild_id":"5","channel_id":"11","last_pin_timestamp":null}"#,
        ))
        .unwrap();
    settle().await;
    assert_eq!(
        *log.lock().unwrap(),
        [4],
        "only the DM channel event ran; the delete waits, the guild channel event is held"
    );
    gate.notify_one();
    settle().await;
    assert_eq!(*log.lock().unwrap(), [4, 1, 2, 3, 5]);
    assert_eq!(executor.stats().active_keys, 0);
}

#[tokio::test(start_paused = true)]
async fn a_barrier_runs_anyway_when_an_earlier_event_is_stuck() {
    let (log, gate) = (Arc::default(), Arc::new(Notify::new()));
    let (executor, _tracker) = executor(logging(&log, &gate, &[], &[1]), ExecutorConfig::default());
    executor.try_dispatch(role_delete(1)).unwrap();
    executor.try_dispatch(guild_delete(2)).unwrap();
    executor.try_dispatch(role_delete(3)).unwrap();
    RealClock::new().sleep(Duration::from_secs(9)).await;
    assert!(log.lock().unwrap().is_empty());
    RealClock::new().sleep(Duration::from_secs(2)).await;
    // Event 3 shares the stuck event's lane, so it still waits behind it.
    assert_eq!(*log.lock().unwrap(), [2]);
    assert_eq!(executor.stats().barrier_timeouts, 1);
}

#[tokio::test(start_paused = true)]
async fn the_low_priority_lane_drops_its_oldest_events_when_full() {
    let budget = ByteBudget::new(64 * 1024 * 1024).unwrap();
    let shard = budget.shard(64 * 1024 * 1024, 1024 * 1024).unwrap();
    let typing = |seq| {
        let mut envelope = frame(
            seq,
            "TYPING_START",
            r#"{"channel_id":"1","user_id":"2","timestamp":1}"#,
        );
        envelope.charge = Some(shard.try_charge(400 * 1024).unwrap());
        envelope
    };
    let (log, gate) = (Arc::default(), Arc::new(Notify::new()));
    let registry = Arc::new(metrics::Registry::new());
    let config = ExecutorConfig {
        metrics: Some(Arc::clone(&registry) as _),
        ..ExecutorConfig::default()
    };
    let (executor, _tracker) = executor(logging(&log, &gate, &[1], &[]), config);
    executor.try_dispatch(typing(1)).unwrap();
    settle().await;
    for seq in 2..=5 {
        executor.try_dispatch(typing(seq)).unwrap();
    }
    // 1 MiB holds two 400 KiB events behind the running one.
    assert_eq!(executor.stats().dropped_low_priority, 2);
    assert_eq!(
        registry.value(metrics::EVENTS_DROPPED_TOTAL, &["low_priority"]),
        Some(2.0)
    );
    gate.notify_one();
    settle().await;
    assert_eq!(*log.lock().unwrap(), [1, 4, 5]);
}

#[cfg(feature = "cache")]
#[tokio::test(start_paused = true)]
async fn cache_events_run_on_their_channels_lane() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let gate = Arc::new(Notify::new());
    let handler = {
        let (log, gate) = (Arc::clone(&log), Arc::clone(&gate));
        move |envelope: Envelope| {
            let (log, gate) = (Arc::clone(&log), Arc::clone(&gate));
            async move {
                if envelope.seq == Some(1) {
                    gate.notified().await;
                }
                log.lock().unwrap().push(envelope.seq.unwrap());
            }
        }
    };
    let (executor, _tracker) = executor(handler, ExecutorConfig::default());
    executor.try_dispatch(pins(10, 1)).unwrap();
    let hidden = rda_cache::CacheEvent::ChannelHidden {
        guild_id: GuildId::new(1).unwrap(),
        id: rda_model::id::ChannelId::new(10).unwrap(),
        last_known: None,
    };
    let mut envelope = Envelope::new(0, Mono::from_nanos(0), Payload::Cache(hidden));
    envelope.seq = Some(2);
    executor.try_dispatch(envelope).unwrap();
    executor.try_dispatch(pins(20, 3)).unwrap();
    settle().await;
    assert_eq!(*log.lock().unwrap(), [3], "waits behind channel 10's event");
    gate.notify_one();
    settle().await;
    assert_eq!(*log.lock().unwrap(), [3, 1, 2]);
}

#[test]
fn a_panic_that_ends_the_runtime_is_not_taken_for_one_of_a_lane() {
    // A second thread, so that a stack overflow would be of a small stack.
    let ended = std::thread::Builder::new()
        .stack_size(1024 * 1024)
        .spawn(|| {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async {
                let handler = |_: Envelope| std::future::pending::<()>();
                let (executor, _tracker) = executor(handler, ExecutorConfig::default());
                for seq in 1..=3 {
                    executor.try_dispatch(pins(10, seq)).unwrap();
                }
                settle().await;
                panic!("something else");
            });
        })
        .unwrap()
        .join();
    let panic = ended.expect_err("the panic comes through");
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"something else"));
}

#[tokio::test(start_paused = true)]
async fn a_restarted_lane_is_counted() {
    use rda_base::metrics::Registry;

    let ran = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&ran);
    let handler = move |envelope: Envelope| {
        // Panics before there is a future to run: in the lane's own task.
        assert_ne!(envelope.seq, Some(1), "the handler is broken");
        count.fetch_add(1, Ordering::SeqCst);
        std::future::ready(())
    };
    let registry = Arc::new(Registry::new());
    let config = ExecutorConfig {
        metrics: Some(Arc::clone(&registry) as _),
        ..ExecutorConfig::default()
    };
    let (executor, _tracker) = executor(handler, config);
    let restarts = || registry.value(metrics::TASK_RESTARTS_TOTAL, &["event_lane"]);
    executor.try_dispatch(pins(20, 2)).unwrap();
    settle().await;
    assert_eq!(restarts(), None, "starting a lane is no restart");
    for seq in [1, 3] {
        executor.try_dispatch(pins(10, seq)).unwrap();
    }
    settle().await;
    assert_eq!(restarts(), Some(1.0));
    assert_eq!(ran.load(Ordering::SeqCst), 2, "the lane went on");
}

#[tokio::test(start_paused = true)]
async fn abandoned_events_are_counted_by_reason() {
    use rda_base::metrics::Registry;

    const MIB: usize = 1024 * 1024;
    let budget = ByteBudget::new(64 * MIB as u64).unwrap();
    let budget = budget.shard(64 * MIB as u64, 1024).unwrap();
    let event = |seq| {
        let mut envelope = pins(10, seq);
        envelope.charge = Some(budget.try_charge(MIB).unwrap());
        envelope
    };
    let registry = Arc::new(Registry::new());
    let config = ExecutorConfig {
        metrics: Some(Arc::clone(&registry) as _),
        key_cap: 3 * MIB,
        ..ExecutorConfig::default()
    };
    let (executor, _tracker) = executor(|_: Envelope| std::future::ready(()), config);
    let abandoned = |reason| registry.value(metrics::EVENTS_ABANDONED_TOTAL, &[reason]);
    // The lane's task has not run yet, so all of them wait.
    for seq in 1..=3 {
        executor.try_dispatch(event(seq)).unwrap();
    }
    assert_eq!(abandoned("key_cap"), None, "at the cap");
    for seq in 4..=5 {
        executor.try_dispatch(event(seq)).unwrap();
    }
    assert_eq!(abandoned("key_cap"), Some(2.0), "events 1 and 2");
    assert_eq!(executor.abandon_heaviest_key(), 3);
    assert_eq!(abandoned("pre_close"), Some(3.0));
    assert_eq!(executor.abandon_heaviest_key(), 0);
    assert_eq!(abandoned("pre_close"), Some(3.0));
    assert_eq!(executor.stats().abandoned, 5);
}

#[tokio::test(start_paused = true)]
async fn a_lane_goes_on_after_a_panic_of_its_own_task() {
    #[derive(Debug)]
    struct Broken;
    impl rda_base::metrics::MetricsSink for Broken {
        fn add(&self, _: &'static str, _: &[&str], _: u64) {
            panic!("the sink is broken");
        }
        fn set(&self, _: &'static str, _: &[&str], _: f64) {}
        fn observe(&self, _: &'static str, _: &[&str], _: f64) {}
    }
    let ran = Arc::new(AtomicU64::new(0));
    let count = Arc::clone(&ran);
    let handler = move |envelope: Envelope| {
        let count = Arc::clone(&count);
        async move {
            count.fetch_add(1, Ordering::SeqCst);
            if envelope.seq == Some(1) {
                // Slow enough to be reported to the sink, which panics.
                RealClock::new().sleep(SLOW_HANDLER * 2).await;
            }
        }
    };
    let config = ExecutorConfig {
        metrics: Some(Arc::new(Broken)),
        ..ExecutorConfig::default()
    };
    let (executor, _tracker) = executor(handler, config);
    for seq in 1..=2 {
        executor.try_dispatch(pins(10, seq)).unwrap();
    }
    RealClock::new().sleep(SLOW_HANDLER * 3).await;
    settle().await;
    assert_eq!(ran.load(Ordering::SeqCst), 2);
    assert_eq!(executor.stats().active_keys, 0);
}

use std::sync::Mutex;

use bytes::Bytes;
use rda_base::time::Mono;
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
    assert_eq!(
        ran.load(Ordering::SeqCst),
        1,
        "queued events do not run after shutdown"
    );
}

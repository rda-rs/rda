//! The coarse timer service, on a paused test clock.
#![cfg(all(feature = "test-util", not(target_arch = "wasm32")))]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda_base::time::{Clock, JumpKind, Wall};
use rda_rt::test::TestClock;
use rda_rt::timer::{Deadline, TimerService};
use rda_rt::tokio::TaskTracker;

const START: Wall = Wall::from_unix_millis(1_700_000_000_000);

struct Fixture {
    clock: TestClock,
    timers: TimerService,
    fired: Arc<Mutex<Vec<&'static str>>>,
    _tracker: TaskTracker,
}

fn fixture() -> Fixture {
    let clock = TestClock::new(START);
    let tracker = TaskTracker::new();
    let shared: Arc<dyn Clock> = Arc::new(clock.clone());
    let timers = TimerService::with_shards(shared, &tracker, 2);
    Fixture {
        clock,
        timers,
        fired: Arc::default(),
        _tracker: tracker,
    }
}

impl Fixture {
    fn after(&self, delay: Duration) -> Deadline {
        Deadline::Mono(self.clock.mono() + delay)
    }

    fn record(&self, name: &'static str) -> impl FnOnce() + Send + 'static {
        let fired = Arc::clone(&self.fired);
        move || fired.lock().unwrap().push(name)
    }

    fn fired(&self) -> Vec<&'static str> {
        self.fired.lock().unwrap().clone()
    }

    /// Advances time in small steps so the shard tasks run in between.
    async fn advance(&self, total: Duration) {
        let step = Duration::from_millis(50);
        let mut done = Duration::ZERO;
        while done < total {
            self.clock.advance(step).await;
            tokio::task::yield_now().await;
            done += step;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn timers_fire_once_at_their_rounded_deadline_unless_dropped() {
    let fixture = fixture();
    let first = fixture.timers.insert(
        fixture.after(Duration::from_millis(100)),
        fixture.record("first"),
    );
    let second = fixture.timers.insert(
        fixture.after(Duration::from_secs(2)),
        fixture.record("second"),
    );
    let dropped = fixture.timers.insert(
        fixture.after(Duration::from_secs(1)),
        fixture.record("dropped"),
    );
    drop(dropped);
    fixture.advance(Duration::from_millis(200)).await;
    assert!(fixture.fired().is_empty(), "100 ms rounds up to 250 ms");
    fixture.advance(Duration::from_millis(100)).await;
    assert_eq!(fixture.fired(), ["first"]);
    fixture.advance(Duration::from_secs(3)).await;
    assert_eq!(fixture.fired(), ["first", "second"]);
    // Handles of fired timers are inert.
    first.reset(fixture.after(Duration::from_secs(1)));
    second.cancel();
    fixture.advance(Duration::from_secs(2)).await;
    assert_eq!(fixture.fired(), ["first", "second"]);
}

#[tokio::test(start_paused = true)]
async fn reset_moves_a_timer_and_a_panicking_callback_hurts_no_one() {
    let fixture = fixture();
    let moved = fixture.timers.insert(
        fixture.after(Duration::from_secs(1)),
        fixture.record("moved"),
    );
    let _panics = fixture
        .timers
        .insert(fixture.after(Duration::from_millis(500)), || {
            panic!("callback bug")
        });
    let _past = fixture
        .timers
        .insert(fixture.after(Duration::ZERO), fixture.record("past"));
    moved.reset(fixture.after(Duration::from_secs(3)));
    fixture.advance(Duration::from_secs(2)).await;
    assert_eq!(
        fixture.fired(),
        ["past"],
        "a deadline already reached fires at once"
    );
    fixture.advance(Duration::from_millis(1500)).await;
    assert_eq!(fixture.fired(), ["past", "moved"]);
}

#[tokio::test(start_paused = true)]
async fn wall_timers_follow_clock_jumps() {
    let fixture = fixture();
    let in_an_hour = Deadline::Wall(START.saturating_add(Duration::from_secs(3600)));
    let _wall = fixture.timers.insert(in_an_hour, fixture.record("wall"));
    let _mono = fixture.timers.insert(
        fixture.after(Duration::from_secs(3600)),
        fixture.record("mono"),
    );
    tokio::task::yield_now().await;
    // The machine slept for an hour: the wall deadline has passed, the
    // monotonic one has not.
    fixture.clock.suspend(Duration::from_secs(3600));
    fixture.advance(Duration::from_millis(500)).await;
    assert_eq!(fixture.fired(), ["wall"]);

    // A wall timer whose wall time is pushed back by a backward step waits
    // longer.
    let later = Deadline::Wall(fixture.clock.wall().saturating_add(Duration::from_secs(10)));
    let _later = fixture.timers.insert(later, fixture.record("later"));
    tokio::task::yield_now().await;
    fixture
        .clock
        .jump_wall(JumpKind::Backward, Duration::from_secs(60));
    fixture.advance(Duration::from_secs(20)).await;
    assert_eq!(fixture.fired(), ["wall"]);
    fixture.advance(Duration::from_secs(55)).await;
    assert_eq!(fixture.fired(), ["wall", "later"]);
}

#[tokio::test(start_paused = true)]
async fn a_callback_may_use_the_service_and_shutdown_discards_timers() {
    let fixture = fixture();
    // A callback that inserts the next timer (a repeating timer) must not
    // deadlock the shard.
    let chained = Arc::new(Mutex::new(None));
    let timers = fixture.timers.clone();
    let slot = Arc::clone(&chained);
    let next = fixture.after(Duration::from_secs(2));
    let record = fixture.record("second");
    let _first = fixture
        .timers
        .insert(fixture.after(Duration::from_secs(1)), move || {
            *slot.lock().unwrap() = Some(timers.insert(next, record));
        });
    fixture.advance(Duration::from_millis(2500)).await;
    assert_eq!(fixture.fired(), ["second"]);

    let _pending = fixture.timers.insert(
        fixture.after(Duration::from_secs(1)),
        fixture.record("discarded"),
    );
    fixture._tracker.cancellation().cancel();
    tokio::task::yield_now().await;
    let _late = fixture.timers.insert(
        fixture.after(Duration::ZERO),
        fixture.record("after shutdown"),
    );
    fixture.advance(Duration::from_secs(2)).await;
    assert_eq!(fixture.fired(), ["second"]);
}

#[tokio::test(start_paused = true)]
async fn a_deadline_that_passed_fires_without_waiting_for_a_tick() {
    let fixture = fixture();
    fixture.clock.advance(Duration::from_millis(130)).await;
    let _past = fixture
        .timers
        .insert(fixture.after(Duration::ZERO), fixture.record("now"));
    for _ in 0..4 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fixture.fired(), ["now"], "no time passed");
}

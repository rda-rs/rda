//! TestClock: paused time, wall jumps and suspend.
#![cfg(all(feature = "test-util", not(target_arch = "wasm32")))]

use rda_base::time::{Clock, JumpKind, Mono, Wall, hours, mins, secs};
use rda_rt::test::TestClock;

const START: i64 = 1_774_740_600_000;

#[tokio::test(start_paused = true)]
async fn advance_moves_every_clock_and_timer() {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let sleeper = clock.clone();
    let woke = tokio::spawn(async move { sleeper.sleep(secs(30)).await });
    // Let the task start and arm its timer before time moves.
    tokio::task::yield_now().await;
    clock.advance(secs(29)).await;
    tokio::task::yield_now().await;
    assert!(!woke.is_finished(), "the timer waits for its deadline");
    clock.advance(secs(61)).await;
    woke.await.unwrap();
    assert_eq!(clock.mono(), Mono::ZERO + secs(90));
    assert_eq!(clock.wall().as_unix_millis(), START + 90_000);
    assert_eq!(clock.boot().as_nanos(), clock.mono().as_nanos());
}

#[tokio::test(start_paused = true)]
async fn wall_jumps_leave_monotonic_time_alone_and_are_reported() {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let mut jumps = clock.subscribe_jumps();
    clock.jump_wall(JumpKind::Backward, hours(1));
    assert_eq!(clock.mono(), Mono::ZERO);
    assert_eq!(clock.wall().as_unix_millis(), START - 3_600_000);
    let jump = jumps.next().await.unwrap();
    assert_eq!(
        (jump.kind, jump.by, jump.epoch.get()),
        (JumpKind::Backward, hours(1), 1)
    );
}

#[tokio::test(start_paused = true)]
async fn suspend_moves_wall_and_boot_but_not_timers() {
    let clock = TestClock::new(Wall::from_unix_millis(START));
    let sleep = clock.sleep(secs(1));
    clock.suspend(mins(40));
    assert_eq!(clock.mono(), Mono::ZERO);
    assert_eq!(clock.boot().as_nanos(), mins(40).as_nanos() as u64);
    assert_eq!(clock.wall().as_unix_millis(), START + 2_400_000);
    assert_eq!(clock.epoch().get(), 1);
    assert!(
        tokio::time::timeout(secs(0), sleep).await.is_err(),
        "timers did not fire"
    );
}

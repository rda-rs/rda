//! The waiter registry.

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Wall};
use rda_gateway::waiter::{CapacityExceeded, EndReason, Mode, Registry, WaitKey, WaitOptions};
use rda_model::id::{ChannelId, UserId};
use rda_rt::test::TestClock;

fn channel(id: u64) -> WaitKey {
    WaitKey::Channel(ChannelId::new(id).unwrap())
}

fn registry() -> (Registry<u32>, TestClock) {
    let clock = TestClock::new(Wall::from_unix_millis(0));
    let shared: Arc<dyn Clock> = Arc::new(clock.clone());
    (Registry::with_caps(shared, 100, 1), clock)
}

const MINUTE: Duration = Duration::from_secs(60);

#[tokio::test(start_paused = true)]
async fn shared_items_reach_every_matching_waiter() {
    let (registry, _clock) = registry();
    let mut keyed = registry
        .subscribe(WaitOptions::new(Mode::Shared, vec![channel(1)], MINUTE))
        .unwrap();
    let mut unkeyed = registry
        .subscribe(WaitOptions::new(Mode::Shared, vec![], MINUTE))
        .unwrap();
    let mut even = registry
        .subscribe(WaitOptions::new(Mode::Shared, vec![channel(1)], MINUTE).filter(|n| n % 2 == 0))
        .unwrap();
    assert_eq!(registry.feed_shared(&[channel(1)], &1), 2);
    assert_eq!(
        registry.feed_shared(&[channel(2)], &2),
        1,
        "only the unkeyed waiter"
    );
    assert_eq!(registry.feed_shared(&[channel(1)], &4), 3);
    assert_eq!((keyed.next().await, keyed.next().await), (Some(1), Some(4)));
    assert_eq!(
        (unkeyed.next().await, unkeyed.next().await),
        (Some(1), Some(2))
    );
    assert_eq!(even.next().await, Some(4));
}

#[tokio::test(start_paused = true)]
async fn exclusive_items_go_to_one_waiter_or_come_back() {
    let (registry, _clock) = registry();
    let dropped = registry
        .subscribe(WaitOptions::new(Mode::Exclusive, vec![channel(1)], MINUTE))
        .unwrap();
    let mut first = registry
        .subscribe(WaitOptions::new(Mode::Exclusive, vec![channel(1)], MINUTE))
        .unwrap();
    let mut second = registry
        .subscribe(WaitOptions::new(Mode::Exclusive, vec![channel(1)], MINUTE))
        .unwrap();
    drop(dropped);
    assert_eq!(registry.feed_exclusive(&[channel(1)], 7), Ok(()));
    assert_eq!(first.next().await, Some(7));
    assert_eq!(
        registry.feed_exclusive(&[channel(9)], 8),
        Err(8),
        "no waiter: the item comes back"
    );
    drop(first);
    assert_eq!(registry.feed_exclusive(&[channel(1)], 9), Ok(()));
    assert_eq!(second.next().await, Some(9));
}

#[tokio::test(start_paused = true)]
async fn waiters_end_after_max_items_on_overflow_and_when_a_filter_panics() {
    let (registry, _clock) = registry();
    let mut two = registry
        .subscribe(WaitOptions::new(Mode::Shared, vec![], MINUTE).max_items(2))
        .unwrap();
    let mut small = registry
        .subscribe(WaitOptions::new(Mode::Shared, vec![], MINUTE).buffer(1))
        .unwrap();
    let mut panicky = registry
        .subscribe(WaitOptions::new(Mode::Shared, vec![], MINUTE).filter(|_| panic!("filter bug")))
        .unwrap();
    for item in 1..=3 {
        registry.feed_shared(&[], &item);
    }
    assert_eq!(
        (two.next().await, two.next().await, two.next().await),
        (Some(1), Some(2), None)
    );
    assert_eq!(two.end_reason(), Some(EndReason::Max));
    assert_eq!((small.next().await, small.next().await), (Some(1), None));
    assert_eq!(small.end_reason(), Some(EndReason::Overflow));
    assert_eq!(panicky.next().await, None);
    assert_eq!(panicky.end_reason(), Some(EndReason::FilterPanicked));
    assert!(registry.is_empty());
}

#[tokio::test(start_paused = true)]
async fn caps_timeouts_and_shutdown() {
    let (registry, clock) = registry();
    let user = UserId::new(5).unwrap();
    let mut menu = registry
        .subscribe(WaitOptions::new(Mode::Shared, vec![], MINUTE).user(user))
        .unwrap();
    assert_eq!(
        registry
            .subscribe(WaitOptions::new(Mode::Shared, vec![], MINUTE).user(user))
            .err(),
        Some(CapacityExceeded),
        "one waiter per user"
    );
    let waiting = tokio::spawn(async move { (menu.next().await, menu.end_reason()) });
    clock.advance(MINUTE).await;
    assert_eq!(waiting.await.unwrap(), (None, Some(EndReason::Timeout)));
    assert!(registry.is_empty(), "the timed-out waiter freed its slot");

    let mut open = registry
        .subscribe(WaitOptions::new(Mode::Shared, vec![], Duration::from_secs(3600)).user(user))
        .unwrap();
    let waiting = tokio::spawn(async move { (open.next().await, open.end_reason()) });
    tokio::task::yield_now().await;
    registry.shutdown();
    assert_eq!(waiting.await.unwrap(), (None, Some(EndReason::Shutdown)));
    let mut late = registry
        .subscribe(WaitOptions::new(Mode::Shared, vec![], MINUTE))
        .unwrap();
    assert_eq!(
        (late.next().await, late.end_reason()),
        (None, Some(EndReason::Shutdown))
    );
}

#[tokio::test(start_paused = true)]
async fn the_waiters_of_a_key_can_be_ended() {
    let (registry, _clock) = registry();
    let subscribe = |keys| {
        registry
            .subscribe(WaitOptions::new(Mode::Exclusive, keys, MINUTE))
            .unwrap()
    };
    let mut gone = subscribe(vec![channel(1), channel(2)]);
    let mut other = subscribe(vec![channel(2)]);
    registry.feed_exclusive(&[channel(1)], 7).unwrap();
    assert_eq!(registry.end_waiters(&channel(3), EndReason::Deleted), 0);
    assert_eq!(registry.end_waiters(&channel(1), EndReason::Deleted), 1);
    // What it received before is still there.
    assert_eq!(gone.next().await, Some(7));
    assert_eq!(gone.next().await, None);
    assert_eq!(gone.end_reason(), Some(EndReason::Deleted));
    // Under its other key it is gone, too.
    registry.feed_exclusive(&[channel(2)], 8).unwrap();
    assert_eq!(other.next().await, Some(8));
}

#[tokio::test(start_paused = true)]
async fn a_restarted_waiter_gets_its_whole_time_again() {
    let (registry, clock) = registry();
    let mut waiter = registry
        .subscribe(WaitOptions::new(Mode::Shared, vec![channel(1)], MINUTE))
        .unwrap();
    clock.advance(MINUTE / 2).await;
    waiter.restart(MINUTE);
    clock.advance(MINUTE / 2).await;
    // The first minute is over; the wait is not.
    tokio::select! {
        biased;
        ended = waiter.next() => panic!("ended with {ended:?}"),
        () = std::future::ready(()) => {}
    }
    registry.feed_shared(&[channel(1)], &1);
    assert_eq!(waiter.next().await, Some(1));
    clock.advance(MINUTE / 2).await;
    assert_eq!(waiter.next().await, None);
    assert_eq!(waiter.end_reason(), Some(EndReason::Timeout));
}

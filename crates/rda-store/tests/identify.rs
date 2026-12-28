//! The in-memory identify queue, driven by a paused test clock.

use std::sync::Arc;

use rda_base::time::{Clock, Wall, secs};
use rda_rt::test::TestClock;
use rda_store::identify::{IdentifyQueue, IdentifyRequest, MemoryIdentifyQueue};

fn queue() -> (Arc<MemoryIdentifyQueue>, TestClock) {
    let clock = TestClock::new(Wall::from_unix_millis(0));
    let queue = MemoryIdentifyQueue::new(Arc::new(clock.clone()));
    (Arc::new(queue), clock)
}

#[tokio::test(start_paused = true)]
async fn one_bucket_goes_every_five_seconds_in_order() {
    let (queue, clock) = queue();
    let start = clock.mono();
    let mut times = Vec::new();
    for shard in 0..3 {
        queue.acquire(IdentifyRequest::new(shard, 1)).await.unwrap();
        times.push(clock.mono() - start);
    }
    assert_eq!(times, [secs(0), secs(5), secs(10)]);
}

#[tokio::test(start_paused = true)]
async fn buckets_go_in_parallel() {
    let (queue, clock) = queue();
    let start = clock.mono();
    // Shards 0 and 1 are in different buckets; 2 shares a bucket with 0.
    queue.acquire(IdentifyRequest::new(0, 2)).await.unwrap();
    queue.acquire(IdentifyRequest::new(1, 2)).await.unwrap();
    assert_eq!(clock.mono() - start, secs(0));
    queue.acquire(IdentifyRequest::new(2, 2)).await.unwrap();
    assert_eq!(clock.mono() - start, secs(5));
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_request_does_not_hold_up_the_line() {
    let (queue, clock) = queue();
    let start = clock.mono();
    queue.acquire(IdentifyRequest::new(0, 1)).await.unwrap();
    // Shard 1 waits for the bucket and gives up; shard 2 takes its turn.
    let waiting = queue.acquire(IdentifyRequest::new(1, 1));
    let behind = tokio::spawn({
        let queue = queue.clone();
        async move { queue.acquire(IdentifyRequest::new(2, 1)).await }
    });
    tokio::task::yield_now().await;
    drop(waiting);
    behind.await.unwrap().unwrap();
    assert_eq!(
        clock.mono() - start,
        secs(5),
        "the slot after shard 0 went to shard 2"
    );
}

/// The bot grew: its shards ask with more buckets than before. The new ones
/// open together, but not before the shard that went last.
#[tokio::test(start_paused = true)]
async fn a_raised_concurrency_applies_to_the_next_requests() {
    let (queue, clock) = queue();
    let start = clock.mono();
    queue.acquire(IdentifyRequest::new(0, 1)).await.unwrap();
    for shard in 0..4 {
        queue.acquire(IdentifyRequest::new(shard, 4)).await.unwrap();
        assert_eq!(clock.mono() - start, secs(5), "shard {shard}");
    }
    queue.acquire(IdentifyRequest::new(5, 4)).await.unwrap();
    assert_eq!(clock.mono() - start, secs(10));
}

mod ledger {
    use std::sync::Arc;
    use std::time::Duration;

    use rda_base::time::Wall;
    use rda_rt::test::TestClock;
    use rda_store::identify::SessionStartLedger;
    use rda_store::{Expect, Kv, Memory};

    const HOUR: Duration = Duration::from_secs(3600);

    fn setup() -> (SessionStartLedger, Arc<Memory>, TestClock) {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let memory = Arc::new(Memory::new(Arc::new(clock.clone())));
        (SessionStartLedger::new(memory.clone()), memory, clock)
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_known_or_spent_before_a_count_is_recorded() {
        let (ledger, memory, _) = setup();
        assert_eq!(ledger.load().await.unwrap(), None);
        assert_eq!(ledger.spend().await.unwrap(), None);
        assert!(memory.get(SessionStartLedger::KEY).await.unwrap().is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn spends_of_every_process_count_and_stop_at_zero() {
        let (one, memory, clock) = setup();
        let two = SessionStartLedger::new(memory);
        one.record(3, 1000, HOUR).await.unwrap();
        clock.advance(Duration::from_secs(600)).await;
        assert_eq!(two.spend().await.unwrap().unwrap().remaining, 2);
        assert_eq!(one.spend().await.unwrap().unwrap().remaining, 1);
        let loaded = two.load().await.unwrap().unwrap();
        assert_eq!((loaded.remaining, loaded.total), (1, 1000));
        assert_eq!(loaded.reset_after, Duration::from_secs(3000));
        one.spend().await.unwrap();
        assert_eq!(two.spend().await.unwrap().unwrap().remaining, 0);
        // Discord's own answer replaces the shared count.
        two.record(500, 1000, HOUR).await.unwrap();
        assert_eq!(one.load().await.unwrap().unwrap().remaining, 500);
    }

    #[tokio::test(start_paused = true)]
    async fn a_count_whose_limit_reset_is_unknown() {
        let (ledger, _, clock) = setup();
        ledger.record(10, 1000, HOUR).await.unwrap();
        clock.advance(HOUR).await;
        assert_eq!(ledger.load().await.unwrap(), None);
        assert_eq!(ledger.spend().await.unwrap(), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_count_of_another_format_is_an_error() {
        let (ledger, memory, _) = setup();
        memory
            .put(SessionStartLedger::KEY, vec![0, 0, 0, 7], None, Expect::Any)
            .await
            .unwrap();
        assert!(ledger.load().await.is_err());
    }
}

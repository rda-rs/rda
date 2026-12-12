//! The in-memory identify queue, driven by a paused test clock.

use std::sync::Arc;

use rda_base::time::{Clock, Wall, secs};
use rda_rt::test::TestClock;
use rda_store::identify::{IdentifyQueue, MemoryIdentifyQueue};

fn queue(max_concurrency: u16) -> (Arc<MemoryIdentifyQueue>, TestClock) {
    let clock = TestClock::new(Wall::from_unix_millis(0));
    (
        Arc::new(MemoryIdentifyQueue::new(
            Arc::new(clock.clone()),
            max_concurrency,
        )),
        clock,
    )
}

#[tokio::test(start_paused = true)]
async fn one_bucket_goes_every_five_seconds_in_order() {
    let (queue, clock) = queue(1);
    let start = clock.mono();
    let mut times = Vec::new();
    for shard in 0..3 {
        queue.acquire(shard).await.unwrap();
        times.push(clock.mono() - start);
    }
    assert_eq!(times, [secs(0), secs(5), secs(10)]);
}

#[tokio::test(start_paused = true)]
async fn buckets_go_in_parallel() {
    let (queue, clock) = queue(2);
    let start = clock.mono();
    // Shards 0 and 1 are in different buckets; 2 shares a bucket with 0.
    queue.acquire(0).await.unwrap();
    queue.acquire(1).await.unwrap();
    assert_eq!(clock.mono() - start, secs(0));
    queue.acquire(2).await.unwrap();
    assert_eq!(clock.mono() - start, secs(5));
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_request_does_not_hold_up_the_line() {
    let (queue, clock) = queue(1);
    let start = clock.mono();
    queue.acquire(0).await.unwrap();
    // Shard 1 waits for the bucket and gives up; shard 2 takes its turn.
    let waiting = queue.acquire(1);
    let behind = tokio::spawn({
        let queue = queue.clone();
        async move { queue.acquire(2).await }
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

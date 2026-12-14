//! The in-memory backend against the conformance suite.

use std::sync::Arc;

use rda_base::time::{Wall, secs};
use rda_rt::test::TestClock;
use rda_store::{Expect, Kv, Memory, conformance};

fn store() -> (Memory, TestClock) {
    let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
    (Memory::new(Arc::new(clock.clone())), clock)
}

#[tokio::test(start_paused = true)]
async fn passes_the_conformance_suite() {
    let (store, clock) = store();
    conformance::all(&store, |by| {
        let clock = clock.clone();
        async move { clock.advance(by).await }
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn purges_expired_entries() {
    let (store, clock) = store();
    store
        .put("a", vec![1], Some(secs(5)), Expect::Any)
        .await
        .unwrap();
    store.put("b", vec![2], None, Expect::Any).await.unwrap();
    assert_eq!(store.purge_expired(), 0);
    clock.advance(secs(5)).await;
    assert_eq!(store.purge_expired(), 1);
    assert!(store.get("b").await.unwrap().is_some());
}

#[tokio::test(start_paused = true)]
async fn clones_share_data() {
    let (store, _clock) = store();
    let other = store.clone();
    store.put("k", vec![7], None, Expect::Absent).await.unwrap();
    assert_eq!(other.get("k").await.unwrap().unwrap().value, [7]);
}

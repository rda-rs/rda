//! The broker against a real Redis server. The tests run only when
//! `RDA_TEST_REDIS_URL` is set (for example `redis://127.0.0.1:6379/15`)
//! and pass trivially otherwise. Every test writes under its own prefix and
//! deletes its keys at the end.

#![cfg(feature = "broker")]
// Unique key prefixes across runs come from the system time.
#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rda_base::time::Wall;
use rda_gateway::source::{Deliveries, Delivery, EventEnvelope, EventSource};
use rda_redis::RedisStore;
use rda_redis::broker::{ConsumerStats, EnvelopeKeys, RedisBroker, RedisConsumer};
use rda_rt::tokio::Cancellation;
use tokio::sync::mpsc;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(30);

fn url() -> Option<String> {
    std::env::var("RDA_TEST_REDIS_URL").ok()
}

fn prefix(test: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("rda-test:{test}:{nanos}:")
}

async fn cleanup(url: &str, prefix: &str) {
    let client = redis::Client::open(url).unwrap();
    let mut connection = client.get_multiplexed_async_connection().await.unwrap();
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{prefix}*"))
        .query_async(&mut connection)
        .await
        .unwrap();
    if !keys.is_empty() {
        let _: () = redis::cmd("DEL")
            .arg(keys)
            .query_async(&mut connection)
            .await
            .unwrap();
    }
}

async fn broker(url: &str, prefix: &str) -> RedisBroker {
    let store = RedisStore::builder(url)
        .prefix(prefix)
        .connect()
        .await
        .unwrap();
    RedisBroker::new(store).partitions(4)
}

/// A MESSAGE_CREATE of guild `guild` with sequence number `seq`.
fn envelope(broker: &RedisBroker, seq: u64, guild: u64) -> EventEnvelope {
    let raw = Bytes::from(format!(
        r#"{{"op":0,"s":{seq},"t":"MESSAGE_CREATE","d":{{"id":"{seq}","guild_id":"{guild}"}}}}"#
    ));
    let partition = broker.partition_of(0, &raw);
    EventEnvelope::new(
        0,
        "session",
        1,
        seq,
        partition,
        "MESSAGE_CREATE",
        raw,
        Wall::UNIX_EPOCH,
    )
}

/// A running consumer: its deliveries, counters and stop switch.
struct Running {
    deliveries: mpsc::Receiver<Delivery>,
    stats: Arc<ConsumerStats>,
    cancel: Cancellation,
    task: tokio::task::JoinHandle<()>,
}

fn start(consumer: RedisConsumer) -> Running {
    let consumer = consumer
        .lease_ttl(Duration::from_secs(1))
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    let (sender, deliveries) = Deliveries::channel(64);
    let cancel = Cancellation::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move {
            Box::new(consumer).run(sender, cancel).await.unwrap();
        }
    });
    Running {
        deliveries,
        stats,
        cancel,
        task,
    }
}

/// Waits until `condition` holds.
async fn eventually(mut condition: impl FnMut() -> bool) {
    timeout(LIMIT, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the condition holds in time");
}

#[tokio::test]
async fn two_consumers_share_the_partitions_and_handle_each_event_once() {
    let Some(url) = url() else { return };
    let prefix = prefix("broker-share");
    let broker = broker(&url, &prefix).await;
    let mut first = start(broker.consumer("bot").name("a"));
    let mut second = start(broker.consumer("bot").name("b"));
    eventually(|| first.stats.partitions() == 2 && second.stats.partitions() == 2).await;

    let events: Vec<_> = (1..=40)
        .map(|seq| envelope(&broker, seq, 1000 + seq % 7))
        .collect();
    broker.publish(&events).await.unwrap();
    // A publisher that retried: the repeats are not handled again.
    broker.publish(&events[..10]).await.unwrap();

    let mut handled: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let mut by_consumer = [0, 0];
    timeout(LIMIT, async {
        while handled.values().map(Vec::len).sum::<usize>() < 40 {
            let (index, delivery) = tokio::select! {
                Some(delivery) = first.deliveries.recv() => (0, delivery),
                Some(delivery) = second.deliveries.recv() => (1, delivery),
            };
            by_consumer[index] += 1;
            let envelope = &delivery.envelope;
            handled
                .entry(u64::from(envelope.partition))
                .or_default()
                .push(envelope.seq);
            drop(delivery);
        }
    })
    .await
    .expect("every event arrives");
    assert!(by_consumer[0] > 0 && by_consumer[1] > 0, "{by_consumer:?}");
    for seqs in handled.values() {
        assert!(
            seqs.is_sorted(),
            "a partition is delivered in order: {seqs:?}"
        );
    }
    eventually(|| first.stats.acknowledged() + second.stats.acknowledged() == 40).await;
    eventually(|| first.stats.duplicates() + second.stats.duplicates() == 10).await;
    assert!(first.deliveries.try_recv().is_err() && second.deliveries.try_recv().is_err());

    first.cancel.cancel();
    second.cancel.cancel();
    first.task.await.unwrap();
    second.task.await.unwrap();
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn a_crashed_consumers_events_go_to_the_next_owner() {
    let Some(url) = url() else { return };
    let prefix = prefix("broker-crash");
    let broker = broker(&url, &prefix).await;
    let mut crashing = start(broker.consumer("bot").name("a"));
    eventually(|| crashing.stats.partitions() == 4).await;
    broker
        .publish(&[envelope(&broker, 1, 5), envelope(&broker, 2, 5)])
        .await
        .unwrap();
    let one = timeout(LIMIT, crashing.deliveries.recv())
        .await
        .unwrap()
        .unwrap();
    let two = timeout(LIMIT, crashing.deliveries.recv())
        .await
        .unwrap()
        .unwrap();
    // Event 1 is handled; the worker dies while handling event 2.
    drop(one);
    eventually(|| crashing.stats.acknowledged() == 1).await;
    crashing.task.abort();
    let _ = crashing.task.await;
    std::mem::forget(two);

    let mut next = start(broker.consumer("bot").name("b"));
    let again = timeout(LIMIT, next.deliveries.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((again.envelope.seq, again.envelope.attempt), (2, 1));
    drop(again);
    eventually(|| next.stats.acknowledged() == 1).await;
    assert_eq!(next.stats.claimed(), 1, "only the unfinished event");
    next.cancel.cancel();
    next.task.await.unwrap();
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn an_event_that_keeps_failing_is_quarantined() {
    let Some(url) = url() else { return };
    let prefix = prefix("broker-poison");
    let broker = broker(&url, &prefix).await;
    let mut crashing = start(broker.consumer("bot").name("a").max_attempts(1));
    eventually(|| crashing.stats.partitions() == 4).await;
    broker.publish(&[envelope(&broker, 1, 5)]).await.unwrap();
    let poison = timeout(LIMIT, crashing.deliveries.recv())
        .await
        .unwrap()
        .unwrap();
    crashing.task.abort();
    let _ = crashing.task.await;
    std::mem::forget(poison);

    let mut next = start(broker.consumer("bot").name("b").max_attempts(1));
    eventually(|| next.stats.quarantined() == 1).await;
    assert!(next.deliveries.try_recv().is_err());
    let client = redis::Client::open(url.as_str()).unwrap();
    let mut connection = client.get_multiplexed_async_connection().await.unwrap();
    let partition = envelope(&broker, 1, 5).partition;
    let length: u64 = redis::cmd("XLEN")
        .arg(format!("{prefix}{{broker:{partition}}}:quarantine"))
        .query_async(&mut connection)
        .await
        .unwrap();
    assert_eq!(length, 1);
    next.cancel.cancel();
    next.task.await.unwrap();
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn envelopes_without_the_right_mac_are_dropped() {
    let Some(url) = url() else { return };
    let prefix = prefix("broker-mac");
    let keys = EnvelopeKeys::new(1, [7; 32]).unwrap();
    let signed = broker(&url, &prefix).await.keys(keys.clone());
    let unsigned = broker(&url, &prefix).await;
    let forged = broker(&url, &prefix)
        .await
        .keys(EnvelopeKeys::new(1, [8; 32]).unwrap());
    let mut consumer = start(signed.consumer("bot"));
    eventually(|| consumer.stats.partitions() == 4).await;
    unsigned
        .publish(&[envelope(&unsigned, 1, 5)])
        .await
        .unwrap();
    forged.publish(&[envelope(&forged, 2, 5)]).await.unwrap();
    signed.publish(&[envelope(&signed, 3, 5)]).await.unwrap();
    let delivery = timeout(LIMIT, consumer.deliveries.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(delivery.envelope.seq, 3);
    assert_eq!(consumer.stats.rejected(), 2);
    drop(delivery);
    consumer.cancel.cancel();
    consumer.task.await.unwrap();
    cleanup(&url, &prefix).await;
}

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

/// An opcode 8 request for every member of `guild`, with nonce `n-1`.
fn member_request(guild: u64) -> Bytes {
    Bytes::from(format!(
        r#"{{"op":8,"d":{{"guild_id":"{guild}","query":"","limit":0,"nonce":"n-1"}}}}"#
    ))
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

#[tokio::test]
async fn worker_commands_reach_the_gateway_process_with_their_reply_partition() {
    use rda_gateway::shard::command::{BotActivity, BotPresence};
    use rda_gateway::source::command::{CommandKind, CommandSink, ShardCommand};

    let Some(url) = url() else { return };
    let prefix = prefix("broker-commands");
    let keys = EnvelopeKeys::new(1, [7; 32]).unwrap();
    let broker = broker(&url, &prefix).await.keys(keys);
    let mut reader = broker.command_reader(0..2).await.unwrap();
    assert_eq!(broker.shard_count().await.unwrap(), None);
    broker.announce_shards(2).await.unwrap();

    // One worker holds every partition; the other none.
    let consumer = broker.consumer("bot").name("a");
    let sink = consumer.commands();
    let idle = broker.consumer("bot").name("b").commands();
    let running = start(consumer);
    eventually(|| running.stats.partitions() == 4).await;
    assert_eq!(sink.shard_count().await, Some(2));

    let presence = BotPresence::online().activity(BotActivity::playing("chess"));
    let at = Wall::from_unix_millis(1_000);
    sink.send(ShardCommand::new(1, presence.payload().unwrap(), at).unwrap())
        .await
        .unwrap();
    let request = member_request(77);
    sink.send(ShardCommand::new(0, request.clone(), at).unwrap())
        .await
        .unwrap();
    idle.send(ShardCommand::new(0, request.clone(), at).unwrap())
        .await
        .unwrap();

    let mut read = Vec::new();
    timeout(LIMIT, async {
        while read.len() < 3 {
            read.extend(reader.read().await.unwrap());
        }
    })
    .await
    .unwrap();
    read.sort_by_key(|command| command.shard);
    let presence_command = read
        .iter()
        .find(|c| c.kind == CommandKind::Presence)
        .unwrap();
    assert_eq!(presence_command.shard, 1);
    assert_eq!(
        BotPresence::from_payload(&presence_command.payload),
        Some(presence)
    );
    let requests: Vec<_> = read
        .iter()
        .filter(|c| c.kind == CommandKind::RequestMembers)
        .collect();
    assert_eq!(requests.len(), 2);
    // The worker holding the guild's partition needs no reply partition;
    // the one holding none cannot get one either.
    assert!(requests.iter().all(|c| c.reply_partition.is_none()));
    assert_eq!(requests[0].nonce().as_deref(), Some("n-1"));
    // The presence is kept for the shard's next IDENTIFY.
    let kept = broker.last_presence(1).await.unwrap().unwrap();
    assert_eq!(kept.kind, CommandKind::Presence);
    assert!(broker.last_presence(0).await.unwrap().is_none());
    // Nothing is read twice, and unsigned commands are refused.
    let unsigned = self::broker(&url, &prefix).await;
    unsigned
        .send_command(&ShardCommand::new(0, request, at).unwrap())
        .await
        .unwrap();
    let again = reader.read().await.unwrap();
    assert!(again.is_empty());
    assert_eq!(reader.rejected(), 1);

    running.cancel.cancel();
    running.task.await.unwrap();
    cleanup(&url, &prefix).await;
}

#[tokio::test]
async fn a_member_request_names_a_partition_its_worker_holds() {
    use rda_gateway::source::command::{CommandSink, ShardCommand};
    use rda_gateway::source::partition::PartitionKey;

    let Some(url) = url() else { return };
    let prefix = prefix("broker-reply");
    let broker = broker(&url, &prefix).await;
    let mut reader = broker.command_reader(0..1).await.unwrap();
    // Two workers: each holds two of the four partitions.
    let first = broker.consumer("bot").name("a");
    let second = broker.consumer("bot").name("b");
    let sinks = [first.commands(), second.commands()];
    let mut running = [start(first), start(second)];
    eventually(|| running.iter().all(|r| r.stats.partitions() == 2)).await;

    // A guild in partition 0 (held by "a") requested from "b".
    let guild = (1..)
        .find(|&id| PartitionKey::Guild(id).partition(4) == 0)
        .unwrap();
    let command = ShardCommand::new(0, member_request(guild), Wall::UNIX_EPOCH).unwrap();
    sinks[1].send(command.clone()).await.unwrap();
    sinks[0].send(command).await.unwrap();
    let mut read = Vec::new();
    timeout(LIMIT, async {
        while read.len() < 2 {
            read.extend(reader.read().await.unwrap());
        }
    })
    .await
    .unwrap();
    // "b" holds partitions 1 and 3 (`p mod 2 == 1`) and names the lowest.
    assert_eq!(read[0].reply_partition, Some(1));
    assert_eq!(read[1].reply_partition, None);

    for running in &mut running {
        running.cancel.cancel();
    }
    for running in running {
        running.task.await.unwrap();
    }
    cleanup(&url, &prefix).await;
}

/// Records the hooks' calls; `acquired` takes a while, like a snapshot
/// download.
#[derive(Default)]
struct Recorder {
    calls: std::sync::Mutex<Vec<(&'static str, u32)>>,
}

impl rda_gateway::source::PartitionHooks for Recorder {
    fn acquired(&self, partition: u32, _: u32) -> rda_base::rt::BoxFuture<'static, ()> {
        self.calls.lock().unwrap().push(("acquired", partition));
        Box::pin(tokio::time::sleep(Duration::from_millis(100)))
    }

    fn released(&self, partition: u32, _: u32) {
        self.calls.lock().unwrap().push(("released", partition));
    }
}

#[tokio::test]
async fn hooks_run_before_a_partition_is_read_and_tokens_carry_the_entry_id() {
    let Some(url) = url() else { return };
    let prefix = prefix("broker-hooks");
    let broker = broker(&url, &prefix).await;
    let event = envelope(&broker, 1, 5);
    let partition = event.partition;
    let ids = broker.publish(&[event]).await.unwrap();
    assert_eq!(ids.len(), 1);
    let first_hooks = Arc::new(Recorder::default());
    let mut first = start(broker.consumer("bot").name("a").hooks(first_hooks.clone()));
    let delivery = timeout(LIMIT, first.deliveries.recv())
        .await
        .unwrap()
        .unwrap();
    {
        let calls = first_hooks.calls.lock().unwrap();
        assert!(
            calls.contains(&("acquired", partition)),
            "warmed before the event: {calls:?}"
        );
    }
    assert_eq!(
        delivery.token.cache_position(),
        Some((ids[0].millis, ids[0].seq)),
        "ordered by the stream entry ID"
    );
    drop(delivery);
    eventually(|| first.stats.acknowledged() == 1).await;

    // A second consumer takes half the partitions: the first gives them up.
    let second_hooks = Arc::new(Recorder::default());
    let second = start(broker.consumer("bot").name("b").hooks(second_hooks.clone()));
    eventually(|| second.stats.partitions() == 2 && first.stats.partitions() == 2).await;
    eventually(|| {
        first_hooks
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(call, _)| *call == "released")
            .count()
            == 2
    })
    .await;
    let released: Vec<u32> = first_hooks
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(call, _)| *call == "released")
        .map(|(_, partition)| *partition)
        .collect();
    eventually(|| second_hooks.calls.lock().unwrap().len() == 2).await;
    let mut acquired: Vec<u32> = second_hooks
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|(_, partition)| *partition)
        .collect();
    acquired.sort_unstable();
    let mut released = released;
    released.sort_unstable();
    assert_eq!(acquired, released, "the partitions moved");

    first.cancel.cancel();
    second.cancel.cancel();
    first.task.await.unwrap();
    second.task.await.unwrap();
    cleanup(&url, &prefix).await;
}

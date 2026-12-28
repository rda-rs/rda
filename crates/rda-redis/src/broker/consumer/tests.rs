//! Against a real Redis server, when `RDA_TEST_REDIS_URL` is set (for
//! example `redis://127.0.0.1:6379/15`); they pass trivially otherwise.

use bytes::Bytes;
use rda_base::time::Wall;
use tokio::time::timeout;

use super::*;
use crate::RedisStore;

const LIMIT: Duration = Duration::from_secs(30);

async fn eventually(mut condition: impl FnMut() -> bool) {
    let clock = RealClock::new();
    timeout(LIMIT, async {
        while !condition() {
            clock.sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the condition holds in time");
}

#[tokio::test]
async fn a_partition_whose_lease_is_not_renewed_is_not_read() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let clock = RealClock::new();
    let prefix = format!(
        "rda-test:broker-fence:{}:",
        rda_base::time::Clock::wall(&clock).as_unix_millis()
    );
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let broker = RedisBroker::new(store.clone()).partitions(1);
    let consumer = broker
        .consumer("bot")
        .name("a")
        .lease_ttl(Duration::from_secs(3))
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    let fail = Arc::clone(&consumer.fail_renewals);
    let (deliveries, mut received) = Deliveries::channel(8);
    let cancel = Cancellation::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { Box::new(consumer).run(deliveries, cancel).await }
    });
    eventually(|| stats.partitions() == 1).await;
    fail.store(true, Ordering::Release);
    eventually(|| stats.fenced() == 1).await;
    let raw = Bytes::from_static(br#"{"op":0,"s":1,"t":"TYPING_START","d":{}}"#);
    let envelope = EventEnvelope::new(0, "s", 1, 1, 0, "TYPING_START", raw, Wall::UNIX_EPOCH);
    broker.publish(&[envelope]).await.unwrap();
    assert!(
        timeout(Duration::from_millis(300), received.recv())
            .await
            .is_err(),
        "a fenced partition is not read"
    );
    // Renewed again: reading resumes.
    fail.store(false, Ordering::Release);
    let delivery = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(delivery.envelope.seq, 1);
    drop(delivery);
    eventually(|| stats.acknowledged() == 1).await;
    cancel.cancel();
    task.await.unwrap().unwrap();
    delete(&store, &prefix).await;
}

/// A partition that cannot be taken in time does not cost the consumer the
/// one it holds.
#[tokio::test]
async fn a_lease_that_is_not_answered_does_not_stop_the_renewals() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let (store, prefix) = connect(&url, "broker-stuck-lease").await;
    let broker = RedisBroker::new(store.clone()).partitions(2);
    let other = store
        .acquire("broker:bot:partition:1", "other", Duration::from_secs(60))
        .await
        .unwrap()
        .expect("nobody has it");
    let consumer = broker
        .consumer("bot")
        .name("a")
        .lease_ttl(Duration::from_secs(3))
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    let late = Arc::clone(&consumer.late_leases);
    let mut running = start(consumer);
    eventually(|| stats.partitions() == 1).await;
    // From now on every try to take the other partition hangs.
    late.store(60_000, Ordering::Release);
    RealClock::new().sleep(Duration::from_secs(4)).await;
    assert_eq!((stats.partitions(), stats.fenced()), (1, 0));
    broker.publish(&[event(1, 0)]).await.unwrap();
    let delivery = timeout(LIMIT, running.received.recv()).await.unwrap();
    assert_eq!(delivery.unwrap().envelope.seq, 1);
    running.stop().await;
    store.release(&other).await.unwrap();
    delete(&store, &prefix).await;
}

/// A lease whose answer took long counts from the request: most of it
/// is over when the consumer learns of it.
#[tokio::test]
async fn a_lease_answered_late_is_not_relied_on() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let clock = RealClock::new();
    let prefix = format!(
        "rda-test:broker-late:{}:",
        rda_base::time::Clock::wall(&clock).as_unix_millis()
    );
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let broker = RedisBroker::new(store.clone()).partitions(1);
    let raw = Bytes::from_static(br#"{"op":0,"s":1,"t":"TYPING_START","d":{}}"#);
    let envelope = EventEnvelope::new(0, "s", 1, 1, 0, "TYPING_START", raw, Wall::UNIX_EPOCH);
    broker.publish(&[envelope]).await.unwrap();
    let consumer = broker
        .consumer("bot")
        .name("a")
        .lease_ttl(Duration::from_secs(6))
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    let fail = Arc::clone(&consumer.fail_renewals);
    let late = Arc::clone(&consumer.late_leases);
    // Known at 1.6 s, and not to be relied on after 3.6 s.
    fail.store(true, Ordering::Release);
    late.store(1_600, Ordering::Release);
    let (deliveries, mut received) = Deliveries::channel(8);
    let cancel = Cancellation::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { Box::new(consumer).run(deliveries, cancel).await }
    });
    let delivery = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(delivery.envelope.seq, 1);
    drop(delivery);
    let known = clock.mono();
    eventually(|| stats.fenced() == 1).await;
    // 2 s; counted from the answer, it would be 3.6 s.
    let relied_on = clock.mono().saturating_duration_since(known);
    assert!(relied_on < Duration::from_secs(3), "{relied_on:?}");
    eventually(|| stats.acknowledged() == 1).await;
    cancel.cancel();
    task.await.unwrap().unwrap();
    delete(&store, &prefix).await;
}

#[tokio::test]
async fn the_trace_context_travels_in_a_stream_field() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let clock = RealClock::new();
    let prefix = format!(
        "rda-test:broker-trace:{}:",
        rda_base::time::Clock::wall(&clock).as_unix_millis()
    );
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let broker = RedisBroker::new(store.clone()).partitions(1);
    let inside = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
    let field = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let event = |seq: u64, traceparent: &str| {
        let raw = Bytes::from_static(br#"{"op":0,"s":1,"t":"TYPING_START","d":{}}"#);
        let mut envelope =
            EventEnvelope::new(0, "s", 1, seq, 0, "TYPING_START", raw, Wall::UNIX_EPOCH);
        envelope.traceparent = Some(traceparent.into());
        envelope
    };
    let consumer = broker
        .consumer("bot")
        .name("a")
        .lease_ttl(Duration::from_secs(3))
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    let (deliveries, mut received) = Deliveries::channel(8);
    let cancel = Cancellation::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { Box::new(consumer).run(deliveries, cancel).await }
    });
    eventually(|| stats.partitions() == 1).await;
    // Published: the trace is a field of its own next to the envelope.
    broker.publish(&[event(1, inside)]).await.unwrap();
    let entries: Value = redis::cmd("XRANGE")
        .arg(broker.stream(0))
        .arg("-")
        .arg("+")
        .query_async(&mut store.connection())
        .await
        .unwrap();
    let entries = super::entries(entries).unwrap();
    assert_eq!(entries[0].traceparent.as_deref(), Some(inside));
    // Entries written by hand: the field wins over the envelope's copy
    // when valid; without it (an older publisher), or when it is not a
    // trace context, the envelope's copy is used.
    let add = |envelope: EventEnvelope, traceparent: Option<&'static str>| {
        let mut command = redis::cmd("XADD");
        command
            .arg(broker.stream(0))
            .arg("*")
            .arg(FIELD)
            .arg(codec::encode(&envelope, None));
        if let Some(traceparent) = traceparent {
            command.arg(TRACEPARENT).arg(traceparent);
        }
        command
    };
    for (seq, traceparent) in [(2, Some(field)), (3, None), (4, Some("garbage"))] {
        let _: String = add(event(seq, inside), traceparent)
            .query_async(&mut store.connection())
            .await
            .unwrap();
    }
    let mut seen = Vec::new();
    for _ in 0..4 {
        let delivery = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
        seen.push((
            delivery.envelope.seq,
            delivery.envelope.traceparent.clone().unwrap().into_string(),
        ));
    }
    assert_eq!(
        seen,
        [
            (1, inside.to_owned()),
            (2, field.to_owned()),
            (3, inside.to_owned()),
            (4, inside.to_owned()),
        ]
    );
    cancel.cancel();
    task.await.unwrap().unwrap();
    delete(&store, &prefix).await;
}

async fn delete(store: &RedisStore, prefix: &str) {
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg(format!("{prefix}*"))
        .query_async(&mut store.connection())
        .await
        .unwrap();
    if !keys.is_empty() {
        let _: () = redis::cmd("DEL")
            .arg(keys)
            .query_async(&mut store.connection())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn events_go_on_after_redis_lost_its_data() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let clock = RealClock::new();
    let prefix = format!(
        "rda-test:broker-lost:{}:",
        rda_base::time::Clock::wall(&clock).as_unix_millis()
    );
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let broker = RedisBroker::new(store.clone()).partitions(1);
    let consumer = broker
        .consumer("bot")
        .name("a")
        .lease_ttl(Duration::from_secs(3))
        .poll(Duration::from_millis(50));
    let (deliveries, mut received) = Deliveries::channel(8);
    let cancel = Cancellation::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { Box::new(consumer).run(deliveries, cancel).await }
    });
    let event = |seq| {
        EventEnvelope::new(
            0,
            "session",
            0,
            seq,
            1,
            "TYPING_START",
            bytes::Bytes::from_static(b"{}"),
            rda_base::time::Wall::from_unix_millis(0),
        )
    };
    broker.publish(&[event(1)]).await.unwrap();
    let first = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(first.envelope.seq, 1);
    drop(first);
    delete(&store, &prefix).await;
    broker.publish(&[event(2)]).await.unwrap();
    let second = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(second.envelope.seq, 2);
    drop(second);
    cancel.cancel();
    task.await.unwrap().unwrap();
    delete(&store, &prefix).await;
}

#[tokio::test]
async fn events_whose_acknowledgement_failed_are_read_again() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let clock = RealClock::new();
    let prefix = format!(
        "rda-test:broker-recheck:{}:",
        rda_base::time::Clock::wall(&clock).as_unix_millis()
    );
    let store = RedisStore::builder(&url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    let broker = RedisBroker::new(store.clone()).partitions(1);
    let consumer = broker
        .consumer("bot")
        .name("a")
        .lease_ttl(Duration::from_secs(3))
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    // Every attempt of the first acknowledgement fails.
    consumer.fail_acks.store(3, Ordering::Release);
    let (deliveries, mut received) = Deliveries::channel(8);
    let cancel = Cancellation::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { Box::new(consumer).run(deliveries, cancel).await }
    });
    eventually(|| stats.partitions() == 1).await;
    let raw = Bytes::from_static(br#"{"op":0,"s":1,"t":"TYPING_START","d":{}}"#);
    let envelope = EventEnvelope::new(0, "s", 1, 1, 0, "TYPING_START", raw, Wall::UNIX_EPOCH);
    broker.publish(&[envelope]).await.unwrap();

    let first = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(first.envelope.seq, 1);
    drop(first);
    // The acknowledgement failed, so the event comes back from this
    // consumer's own pending list, and is acknowledged this time.
    let again = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!((again.envelope.seq, again.envelope.attempt), (1, 1));
    assert_eq!(stats.rechecked(), 1);
    drop(again);
    eventually(|| stats.acknowledged() == 1).await;
    let pending: Value = redis::cmd("XPENDING")
        .arg(broker.stream(0))
        .arg("bot")
        .query_async(&mut store.connection())
        .await
        .unwrap();
    let count = reply::array(pending, "XPENDING")
        .unwrap()
        .into_iter()
        .next()
        .map(|count| reply::int(&count, "XPENDING").unwrap());
    assert_eq!(count, Some(0), "nothing is left pending");

    cancel.cancel();
    task.await.unwrap().unwrap();
    delete(&store, &prefix).await;
}

/// A consumer of `broker` running in a task.
struct Running {
    received: tokio::sync::mpsc::Receiver<Delivery>,
    cancel: Cancellation,
    task: tokio::task::JoinHandle<Result<(), SourceError>>,
}

fn start(consumer: RedisConsumer) -> Running {
    start_with(consumer, 8)
}

/// Starts `consumer` with room for `slots` deliveries not yet taken.
fn start_with(consumer: RedisConsumer, slots: usize) -> Running {
    let (deliveries, received) = Deliveries::channel(slots);
    let cancel = Cancellation::new();
    let task = tokio::spawn({
        let cancel = cancel.clone();
        async move { Box::new(consumer).run(deliveries, cancel).await }
    });
    Running {
        received,
        cancel,
        task,
    }
}

impl Running {
    async fn stop(self) {
        self.cancel.cancel();
        self.task.await.unwrap().unwrap();
    }
}

fn event(seq: u64, partition: u32) -> EventEnvelope {
    let raw = Bytes::from(format!(
        r#"{{"op":0,"s":{seq},"t":"TYPING_START","d":{{}}}}"#
    ));
    EventEnvelope::new(
        0,
        "s",
        1,
        seq,
        partition,
        "TYPING_START",
        raw,
        Wall::UNIX_EPOCH,
    )
}

async fn connect(url: &str, test: &str) -> (RedisStore, String) {
    let clock = RealClock::new();
    let prefix = format!(
        "rda-test:{test}:{}:",
        rda_base::time::Clock::wall(&clock).as_unix_millis()
    );
    let store = RedisStore::builder(url)
        .prefix(&prefix)
        .connect()
        .await
        .unwrap();
    (store, prefix)
}

/// How many entries of `stream` are pending in the group `bot`.
async fn pending_count(store: &RedisStore, stream: &str) -> i64 {
    let summary: Value = redis::cmd("XPENDING")
        .arg(stream)
        .arg("bot")
        .query_async(&mut store.connection())
        .await
        .unwrap();
    reply::array(summary, "XPENDING")
        .unwrap()
        .into_iter()
        .next()
        .map_or(0, |count| reply::int(&count, "XPENDING").unwrap())
}

/// Takes deliveries from `consumers` (dropping each, which acknowledges
/// it) until `count` arrived or nothing came for a while; the
/// sequence numbers in the order received.
async fn collect(consumers: &mut [&mut Running], count: usize) -> Vec<u64> {
    let mut seqs = Vec::new();
    while seqs.len() < count {
        let next = async {
            loop {
                for running in consumers.iter_mut() {
                    if let Ok(delivery) = running.received.try_recv() {
                        return delivery;
                    }
                }
                RealClock::new().sleep(Duration::from_millis(5)).await;
            }
        };
        match timeout(Duration::from_secs(10), next).await {
            Ok(delivery) => seqs.push(delivery.envelope.seq),
            Err(_) => break,
        }
    }
    seqs
}

#[tokio::test]
async fn a_partition_is_not_given_up_while_a_read_lists_it() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let clock = RealClock::new();
    let (store, prefix) = connect(&url, "broker-handover-read").await;
    let broker = RedisBroker::new(store.clone()).partitions(2);
    let setup = |name: &str| {
        broker
            .consumer("bot")
            .name(name)
            .lease_ttl(Duration::from_secs(1))
            .poll(Duration::from_millis(50))
    };
    let (first, second) = (setup("a"), setup("b"));
    let first_stats = first.stats();
    let (first_gate, second_gate) = (Arc::clone(&first.read_gate), Arc::clone(&second.read_gate));
    let mut first = start(first);
    eventually(|| first_stats.partitions() == 2).await;
    // The first consumer's next read lists both partitions and is held
    // before it reaches Redis.
    first_gate.armed.store(true, Ordering::Release);
    eventually(|| first_gate.waiting.load(Ordering::Acquire)).await;
    // Partition 1 now belongs to the second consumer. Were it given up
    // while the held read lists it, the second consumer would take it
    // and hold its own first read of it.
    second_gate.armed.store(true, Ordering::Release);
    let mut second = start(second);
    for _ in 0..100 {
        if second_gate.waiting.load(Ordering::Acquire) {
            break;
        }
        clock.sleep(Duration::from_millis(20)).await;
    }
    // The held read takes the first event of partition 1.
    broker.publish(&[event(1, 1)]).await.unwrap();
    first_gate.open.notify_one();
    let stream = broker.stream(1);
    while pending_count(&store, &stream).await == 0 {
        clock.sleep(Duration::from_millis(10)).await;
    }
    let rest: Vec<_> = (2..=5).map(|seq| event(seq, 1)).collect();
    broker.publish(&rest).await.unwrap();
    second_gate.open.notify_one();

    let seqs = collect(&mut [&mut first, &mut second], 5).await;
    assert_eq!(seqs, [1, 2, 3, 4, 5], "partition 1 is delivered in order");
    first.stop().await;
    second.stop().await;
    delete(&store, &prefix).await;
}

#[tokio::test]
async fn entries_a_late_read_of_the_previous_owner_took_are_delivered_first() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let (store, prefix) = connect(&url, "broker-handover-late").await;
    let broker = RedisBroker::new(store.clone()).partitions(1);
    let consumer = broker
        .consumer("bot")
        .name("b")
        .lease_ttl(Duration::from_secs(1))
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    let gate = Arc::clone(&consumer.read_gate);
    gate.armed.store(true, Ordering::Release);
    let mut running = start(consumer);
    // Taken, claimed (nothing was pending), and the first read held.
    eventually(|| gate.waiting.load(Ordering::Acquire)).await;
    broker.publish(&[event(1, 0)]).await.unwrap();
    // A read of the previous owner that reached Redis only now takes
    // the first event: it is pending there, not delivered.
    let late: Value = redis::cmd("XREADGROUP")
        .arg("GROUP")
        .arg("bot")
        .arg("previous")
        .arg("COUNT")
        .arg(1)
        .arg("STREAMS")
        .arg(broker.stream(0))
        .arg(">")
        .query_async(&mut store.connection())
        .await
        .unwrap();
    assert_eq!(streams(late).unwrap()[0].1.len(), 1);
    let rest: Vec<_> = (2..=5).map(|seq| event(seq, 0)).collect();
    broker.publish(&rest).await.unwrap();
    gate.open.notify_one();

    let seqs = collect(&mut [&mut running], 5).await;
    assert_eq!(seqs, [1, 2, 3, 4, 5], "the partition is delivered in order");
    assert_eq!(stats.claimed(), 1);
    eventually(|| stats.acknowledged() == 5).await;
    assert_eq!(pending_count(&store, &broker.stream(0)).await, 0);
    running.stop().await;
    delete(&store, &prefix).await;
}

#[tokio::test]
async fn a_partition_given_up_behind_a_full_pipeline_moves_at_once() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let (store, prefix) = connect(&url, "broker-handover-blocked").await;
    let broker = RedisBroker::new(store.clone()).partitions(2);
    let setup = |name: &str| {
        broker
            .consumer("bot")
            .name(name)
            .lease_ttl(Duration::from_secs(1))
            .poll(Duration::from_millis(50))
    };
    // One read takes all six: partition 0's entries come first in it,
    // then partition 1's.
    let events: Vec<_> = (1..=3)
        .flat_map(|seq| [event(seq, 0), event(seq, 1)])
        .collect();
    broker.publish(&events).await.unwrap();
    // One slot: "a" hands out events 1 and 2 of partition 0 and then
    // waits for room, with the rest of the read still to hand out.
    let mut old = start_with(setup("a"), 1);
    let first = timeout(LIMIT, old.received.recv()).await.unwrap().unwrap();
    assert_eq!((first.envelope.partition, first.envelope.seq), (0, 1));

    // Partition 1 moves to "b" although "a" is stuck on partition 0:
    // its entries in the read were never handed out, so they reach
    // "b" as first deliveries.
    let mut new = start(setup("b"));
    let mut moved = Vec::new();
    while moved.len() < 3 {
        let delivery = timeout(LIMIT, new.received.recv()).await.unwrap().unwrap();
        let envelope = &delivery.envelope;
        moved.push((envelope.partition, envelope.seq, envelope.attempt));
    }
    assert_eq!(moved, [(1, 1, 0), (1, 2, 0), (1, 3, 0)]);

    // "a" goes on with partition 0 only.
    drop(first);
    let mut rest = Vec::new();
    while rest.len() < 2 {
        let delivery = timeout(LIMIT, old.received.recv()).await.unwrap().unwrap();
        rest.push((delivery.envelope.partition, delivery.envelope.seq));
    }
    assert_eq!(rest, [(0, 2), (0, 3)]);
    old.stop().await;
    new.stop().await;
    delete(&store, &prefix).await;
}

#[tokio::test]
async fn an_event_no_handler_got_does_not_count_as_a_delivery() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let (store, prefix) = connect(&url, "broker-uncounted").await;
    let broker = RedisBroker::new(store.clone()).partitions(1);
    let events: Vec<_> = (1..=4).map(|seq| event(seq, 0)).collect();
    broker.publish(&events).await.unwrap();
    let setup = || {
        broker
            .consumer("bot")
            .name("a")
            .lease_ttl(Duration::from_secs(1))
            .poll(Duration::from_millis(50))
    };
    // Reads all four, hands out the first and has room for one more.
    let mut old = start_with(setup(), 1);
    let first = timeout(LIMIT, old.received.recv()).await.unwrap().unwrap();
    assert_eq!(first.envelope.seq, 1);
    drop(first);
    // Stops with 2 in the pipeline's channel and the others waiting.
    old.stop().await;

    let mut new = start(setup());
    let mut attempts = Vec::new();
    while attempts.len() < 2 {
        let delivery = timeout(LIMIT, new.received.recv()).await.unwrap().unwrap();
        if delivery.envelope.seq > 2 {
            attempts.push((delivery.envelope.seq, delivery.envelope.attempt));
        }
    }
    assert_eq!(attempts, [(3, 0), (4, 0)]);
    new.stop().await;
    delete(&store, &prefix).await;
}

#[tokio::test]
async fn a_dedup_window_of_any_length_is_accepted() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let (store, prefix) = connect(&url, "broker-dedup-max").await;
    let broker = RedisBroker::new(store.clone()).partitions(1);
    broker.publish(&[event(1, 0)]).await.unwrap();
    let consumer = broker
        .consumer("bot")
        .name("a")
        .poll(Duration::from_millis(50))
        .dedup_window(Duration::MAX);
    let stats = consumer.stats();
    let mut running = start(consumer);
    let delivery = timeout(LIMIT, running.received.recv()).await.unwrap();
    drop(delivery.unwrap());
    eventually(|| stats.acknowledged() == 1).await;
    assert_eq!(pending_count(&store, &broker.stream(0)).await, 0);
    running.stop().await;
    delete(&store, &prefix).await;
}

#[tokio::test]
async fn a_claim_that_fails_does_not_count_as_a_delivery() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let (store, prefix) = connect(&url, "broker-failed-claim").await;
    let broker = RedisBroker::new(store.clone()).partitions(1);
    broker.publish(&[event(1, 0), event(2, 0)]).await.unwrap();
    // A consumer that is gone took both, the first one too often, and
    // Redis refuses the quarantine.
    let quarantine = broker.quarantine(0);
    let setup = "redis.call('XGROUP', 'CREATE', KEYS[1], 'bot', '0') \
                 local read = redis.call('XREADGROUP', 'GROUP', 'bot', 'gone', \
                   'STREAMS', KEYS[1], '>')[1][2] \
                 redis.call('XCLAIM', KEYS[1], 'bot', 'gone', 0, read[1][1], \
                   'RETRYCOUNT', 9) \
                 redis.call('SET', KEYS[2], 'no stream')";
    let () = Script::new(setup)
        .key(broker.stream(0))
        .key(&quarantine)
        .invoke_async(&mut store.connection())
        .await
        .unwrap();
    let consumer = broker
        .consumer("bot")
        .name("a")
        .lease_ttl(Duration::from_secs(1))
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    let mut running = start(consumer);
    // More tries than deliveries are allowed; each takes both events.
    eventually(|| stats.claimed() >= 4).await;
    let () = redis::cmd("DEL")
        .arg(&quarantine)
        .query_async(&mut store.connection())
        .await
        .unwrap();
    let second = timeout(LIMIT, running.received.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((second.envelope.seq, second.envelope.attempt), (2, 1));
    assert_eq!(stats.quarantined(), 1);
    drop(second);
    running.stop().await;
    delete(&store, &prefix).await;
}

#[tokio::test]
async fn a_consumer_leaves_although_its_leases_cannot_be_released() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let (store, prefix) = connect(&url, "broker-stuck-release").await;
    let broker = RedisBroker::new(store.clone()).partitions(8);
    let consumer = broker
        .consumer("bot")
        .name("a")
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    let stuck = Arc::clone(&consumer.stuck_releases);
    let running = start(consumer);
    eventually(|| stats.partitions() == 8).await;
    stuck.store(true, Ordering::Release);
    // Two seconds for all of them, not for each.
    timeout(Duration::from_secs(8), running.stop())
        .await
        .expect("the consumer does not wait for the releases");
    assert_eq!(stats.partitions(), 0);
    delete(&store, &prefix).await;
}

#[tokio::test]
async fn a_consumer_stops_although_an_acknowledgement_is_not_answered() {
    let Some(url) = crate::test_url() else {
        return;
    };
    let (store, prefix) = connect(&url, "broker-stuck-ack").await;
    let broker = RedisBroker::new(store.clone()).partitions(1);
    let consumer = broker
        .consumer("bot")
        .name("a")
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    consumer.fail_acks.store(u32::MAX, Ordering::Release);
    let mut running = start(consumer);
    eventually(|| stats.partitions() == 1).await;
    let raw = Bytes::from_static(br#"{"op":0,"s":1,"t":"TYPING_START","d":{}}"#);
    let envelope = EventEnvelope::new(0, "s", 1, 1, 0, "TYPING_START", raw, Wall::UNIX_EPOCH);
    broker.publish(&[envelope]).await.unwrap();
    drop(timeout(LIMIT, running.received.recv()).await.unwrap());
    timeout(Duration::from_secs(8), running.stop())
        .await
        .expect("the consumer does not wait for the acknowledgement");
    assert_eq!(stats.acknowledged(), 0);
    delete(&store, &prefix).await;
}

async fn delete_user(store: &RedisStore, user: &str) {
    let () = redis::cmd("ACL")
        .arg("DELUSER")
        .arg(user)
        .query_async(&mut store.connection())
        .await
        .unwrap();
}

/// `store`, reached at `url`, as a new user `user` who may do everything
/// but call `denied`; `None` on a cluster, where every node would need the
/// user.
async fn without_right(
    store: &RedisStore,
    url: &str,
    prefix: &str,
    user: &str,
    denied: &str,
) -> Option<RedisStore> {
    let (scheme, address) = url.split_once("://")?;
    if scheme.contains("cluster") {
        return None;
    }
    let address = address.rsplit_once('@').map_or(address, |(_, host)| host);
    // One that a failed test left behind, with its connections.
    delete_user(store, user).await;
    let () = redis::cmd("ACL")
        .arg("SETUSER")
        .arg(user)
        .arg(&["reset", "on", "nopass", "~*", "&*", "+@all"])
        .arg(format!("-{denied}"))
        .query_async(&mut store.connection())
        .await
        .unwrap();
    let limited = RedisStore::builder(&format!("{scheme}://{user}:any@{address}"))
        .prefix(prefix)
        .connect()
        .await
        .unwrap();
    Some(limited)
}

/// Without the right to claim, the events of a partition would stay
/// unread for as long as the consumer goes on trying.
#[tokio::test]
async fn a_missing_right_to_claim_ends_the_run() {
    const USER: &str = "rda-test-no-claims";
    let Some(url) = crate::test_url() else {
        return;
    };
    let (store, prefix) = connect(&url, "broker-no-claims").await;
    let Some(limited) = without_right(&store, &url, &prefix, USER, "xclaim").await else {
        return;
    };
    let broker = RedisBroker::new(store.clone()).partitions(1);
    broker.publish(&[event(1, 0)]).await.unwrap();
    // A consumer that is gone left the event pending.
    create_groups(&broker, "bot").await.unwrap();
    let _: Value = redis::cmd("XREADGROUP")
        .arg(&["GROUP", "bot", "gone", "STREAMS"])
        .arg(broker.stream(0))
        .arg(">")
        .query_async(&mut store.connection())
        .await
        .unwrap();

    let consumer = RedisBroker::new(limited)
        .partitions(1)
        .consumer("bot")
        .name("a")
        .poll(Duration::from_millis(50));
    let running = start(consumer);
    let ended = timeout(LIMIT, running.task).await;
    delete_user(&store, USER).await;
    delete(&store, &prefix).await;
    let error = ended.unwrap().unwrap().unwrap_err().to_string();
    assert!(error.contains("xclaim"), "{error}");
}

/// Without the right to acknowledge, handled events would come back until
/// they are quarantined.
#[tokio::test]
async fn a_missing_right_to_acknowledge_ends_the_run() {
    const USER: &str = "rda-test-no-acks";
    let Some(url) = crate::test_url() else {
        return;
    };
    let (store, prefix) = connect(&url, "broker-no-acks").await;
    let Some(limited) = without_right(&store, &url, &prefix, USER, "xack").await else {
        return;
    };
    let broker = RedisBroker::new(store.clone()).partitions(1);
    broker.publish(&[event(1, 0)]).await.unwrap();
    let consumer = RedisBroker::new(limited)
        .partitions(1)
        .consumer("bot")
        .name("a")
        .poll(Duration::from_millis(50));
    let stats = consumer.stats();
    let mut running = start(consumer);
    let delivery = timeout(LIMIT, running.received.recv()).await;
    drop(delivery);
    let ended = timeout(LIMIT, running.task).await;
    let pending = pending_count(&store, &broker.stream(0)).await;
    delete_user(&store, USER).await;
    delete(&store, &prefix).await;
    let error = ended.unwrap().unwrap().unwrap_err().to_string();
    assert!(error.contains("xack"), "{error}");
    assert_eq!((stats.delivered(), stats.acknowledged()), (1, 0));
    assert_eq!(pending, 1, "it stays for the next consumer");
}

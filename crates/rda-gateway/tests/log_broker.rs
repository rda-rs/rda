//! The log broker on the in-process `MemoryLog` and `Memory` store,
//! through the shared broker conformance suite.

#![cfg(feature = "unstable-conformance")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};
use rda_gateway::source::conformance::{
    self, BrokerFactory, LogTestBroker, PARTITIONS, TestBroker,
};
use rda_gateway::source::log::{Append, LogBroker, LogReader, MemoryLog, PartitionLog, Topic};
use rda_gateway::source::{Deliveries, Delivery, EventSource};
use rda_rt::test::TestClock;
use rda_rt::tokio::{Cancellation, RealClock};
use rda_store::conformance::{FlakyLeases, LeaseAnswer, LeaseCall};
use rda_store::{Expect, Kv, KvEntry, LeaseStore, Memory, StoreError};
use tokio::sync::mpsc;

fn clock() -> Arc<dyn Clock> {
    Arc::new(RealClock::new())
}

/// A broker on `log` and a fresh in-memory store.
fn broker(log: &MemoryLog) -> LogBroker {
    let store = Memory::new(clock());
    LogBroker::new(
        Arc::new(log.clone()),
        Arc::new(store.clone()),
        Arc::new(store),
    )
    .partitions(PARTITIONS)
    .clock(clock())
}

/// A JetStream-like log (deduplicating by message ID) or a Kafka-like one.
struct Factory {
    dedup: bool,
}

impl BrokerFactory for Factory {
    fn broker(&self, _test: &'static str) -> BoxFuture<'_, Box<dyn TestBroker>> {
        let log = if self.dedup {
            MemoryLog::new().dedup(1024)
        } else {
            MemoryLog::new()
        };
        let broker = LogTestBroker::new(broker(&log));
        Box::pin(std::future::ready(Box::new(broker) as Box<dyn TestBroker>))
    }
}

macro_rules! suite {
    ($($name:ident),* $(,)?) => {$(
        mod $name {
            use super::*;

            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn with_message_id_dedup() {
                let broker = Factory { dedup: true }.broker(stringify!($name)).await;
                conformance::$name(&*broker, &clock()).await;
            }

            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn without_dedup() {
                let broker = Factory { dedup: false }.broker(stringify!($name)).await;
                conformance::$name(&*broker, &clock()).await;
            }
        }
    )*};
}

suite!(
    sharing,
    crash_redelivery,
    quarantine,
    signing,
    commands,
    reply_partition,
    hooks,
    slow_hook,
    handover,
    partition_count,
    racing_counts,
);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quarantined_event_lands_in_the_quarantine_log() {
    let log = MemoryLog::new().dedup(64);
    conformance::quarantine(&LogTestBroker::new(broker(&log)), &clock()).await;
    let partition = conformance::envelope(1, 5).partition;
    assert_eq!(log.len(Topic::Quarantine, partition), 1);
}

/// Progress that cannot be read stays that way however often it is read, so
/// the source ends with the reason instead of waiting without a word.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_ends_with_an_error_that_does_not_pass() {
    let clock = clock();
    let store = Memory::new(clock.clone());
    let broker = LogBroker::new(
        Arc::new(MemoryLog::new()),
        Arc::new(store.clone()),
        Arc::new(store.clone()),
    )
    .partitions(1)
    .clock(clock.clone());
    let garbage = store.put("broker:bot:commit:0", b"?".to_vec(), None, Expect::Any);
    garbage.await.expect("the memory store takes it");

    let (sender, _receiver) = Deliveries::channel(8);
    let consumer = broker.consumer("bot").lease_ttl(Duration::from_secs(1));
    let running = Box::new(consumer).run(sender, Cancellation::new());
    let error = tokio::select! {
        ended = running => ended.expect_err("the record is damaged"),
        () = clock.sleep(Duration::from_secs(30)) => panic!("the source went on"),
    };
    let text = error.to_string();
    assert!(text.contains("commit record does not decode"), "{text}");
}

/// The next delivery of `receiver`, within 30 seconds.
async fn next(receiver: &mut mpsc::Receiver<Delivery>, clock: &Arc<dyn Clock>) -> Delivery {
    tokio::select! {
        delivery = receiver.recv() => delivery.expect("the consumer keeps running"),
        () = clock.sleep(Duration::from_secs(30)) => panic!("no delivery arrived in time"),
    }
}

/// The new owner of a partition taken over in the middle of a batch counts
/// only the events the old owner actually handed out as delivered before;
/// the rest of the batch arrives as a first delivery.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handover_counts_only_events_handed_out_as_delivered() {
    let clock = clock();
    let broker = broker(&MemoryLog::new());
    // A guild whose partition goes to "a", the first of two members.
    let guild = (1..)
        .find(|&guild| conformance::envelope(1, guild).partition.is_multiple_of(2))
        .expect("some guild maps to an even partition");
    let events: Vec<_> = (1..=10)
        .map(|seq| conformance::envelope(seq, guild))
        .collect();
    broker
        .publish(&events)
        .await
        .expect("the events are published");

    let start = |name: &str, slots: usize| {
        let consumer = broker
            .consumer("bot")
            .name(name)
            .lease_ttl(Duration::from_secs(1));
        let (sender, receiver) = Deliveries::channel(slots);
        let cancel = Cancellation::new();
        let task = tokio::spawn(Box::new(consumer).run(sender, cancel.clone()));
        (receiver, cancel, task)
    };
    // The old owner hands out events 1 and 2 and waits with the rest.
    let (mut old, old_cancel, old_task) = start("b", 1);
    let first = next(&mut old, &clock).await;
    assert_eq!(first.envelope.seq, 1);
    let (mut new, new_cancel, new_task) = start("a", 64);
    let mut attempts = Vec::new();
    while attempts.len() < events.len() {
        let delivery = next(&mut new, &clock).await;
        attempts.push((delivery.envelope.seq, delivery.envelope.attempt));
    }
    let expected: Vec<(u64, u32)> = (1..=10).map(|seq| (seq, u32::from(seq <= 2))).collect();
    assert_eq!(
        attempts, expected,
        "only the two events handed out count as delivered before"
    );
    // Event 2 still waits in the old owner's pipeline: drop it with the
    // receiver, so the old owner stops without waiting for it.
    drop((first, old));
    old_cancel.cancel();
    new_cancel.cancel();
    old_task.await.expect("joins").expect("stops cleanly");
    new_task.await.expect("joins").expect("stops cleanly");
}

/// Runs a consumer until its first `count` deliveries were handled, and
/// returns their sequence numbers.
async fn handle(broker: &LogBroker, count: usize) -> Vec<u64> {
    let clock = clock();
    let (sender, mut receiver) = Deliveries::channel(16);
    let cancel = Cancellation::new();
    let consumer = broker.consumer("bot").lease_ttl(Duration::from_secs(1));
    let task = tokio::spawn(Box::new(consumer).run(sender, cancel.clone()));
    let mut seqs = Vec::new();
    for _ in 0..count {
        seqs.push(next(&mut receiver, &clock).await.envelope.seq);
    }
    cancel.cancel();
    drop(receiver);
    let _ = task.await;
    seqs
}

/// A log that was deleted counts from its beginning again; the group's
/// saved position is far past that.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deleted_log_is_read_from_its_beginning() {
    let store = Memory::new(clock());
    let on = |log: MemoryLog| {
        LogBroker::new(
            Arc::new(log),
            Arc::new(store.clone()),
            Arc::new(store.clone()),
        )
        .partitions(PARTITIONS)
        .clock(clock())
    };
    let events = |seqs: std::ops::RangeInclusive<u64>| -> Vec<_> {
        seqs.map(|seq| conformance::envelope(seq, 5)).collect()
    };
    let broker = on(MemoryLog::new());
    broker.publish(&events(1..=8)).await.unwrap();
    assert_eq!(handle(&broker, 8).await, (1..=8).collect::<Vec<_>>());

    let broker = on(MemoryLog::new());
    broker.publish(&events(9..=10)).await.unwrap();
    assert_eq!(handle(&broker, 2).await, [9, 10]);
}

/// The same while a consumer reads: it goes on with the new log.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_consumer_notices_that_the_log_was_deleted() {
    let store = Memory::new(clock());
    let log = MemoryLog::new();
    let broker = LogBroker::new(
        Arc::new(log.clone()),
        Arc::new(store.clone()),
        Arc::new(store),
    )
    .partitions(PARTITIONS)
    .clock(clock());
    let clock = clock();
    let (sender, mut receiver) = Deliveries::channel(16);
    let cancel = Cancellation::new();
    let consumer = broker.consumer("bot").lease_ttl(Duration::from_secs(1));
    let task = tokio::spawn(Box::new(consumer).run(sender, cancel.clone()));
    let publish = async |seqs: std::ops::RangeInclusive<u64>| {
        let events: Vec<_> = seqs.map(|seq| conformance::envelope(seq, 5)).collect();
        broker.publish(&events).await.unwrap();
    };
    publish(1..=8).await;
    for seq in 1..=8 {
        assert_eq!(next(&mut receiver, &clock).await.envelope.seq, seq);
    }
    log.clear();
    publish(9..=10).await;
    for seq in 9..=10 {
        assert_eq!(next(&mut receiver, &clock).await.envelope.seq, seq);
    }
    cancel.cancel();
    drop(receiver);
    let _ = task.await;
}

/// A batch read while the lease was good is not handed out any further
/// once the lease may have run out: another member could have it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_lapsed_lease_stops_the_rest_of_a_batch() {
    let clock = clock();
    let store = Memory::new(Arc::clone(&clock));
    let leases = Arc::new(FlakyLeases::new(
        Arc::new(store.clone()),
        Arc::clone(&clock),
    ));
    let broker = LogBroker::new(Arc::new(MemoryLog::new()), Arc::new(store), leases.clone())
        .partitions(PARTITIONS)
        .clock(Arc::clone(&clock));
    let events: Vec<_> = (1..=10).map(|seq| conformance::envelope(seq, 1)).collect();
    broker.publish(&events).await.expect("published");
    let consumer = broker
        .consumer("bot")
        .name("a")
        .lease_ttl(Duration::from_secs(1));
    let (sender, mut receiver) = Deliveries::channel(1);
    let cancel = Cancellation::new();
    let task = tokio::spawn(Box::new(consumer).run(sender, cancel.clone()));

    assert_eq!(next(&mut receiver, &clock).await.envelope.seq, 1);
    // Event 2 is in the full pipeline and event 3 waits for room.
    leases.answer(LeaseCall::Renew, LeaseAnswer::Unavailable);
    clock.sleep(Duration::from_millis(1_100)).await;
    assert_eq!(next(&mut receiver, &clock).await.envelope.seq, 2);
    tokio::select! {
        delivery = receiver.recv() => panic!(
            "event {:?} was handed out without a lease",
            delivery.map(|delivery| delivery.envelope.seq)
        ),
        () = clock.sleep(Duration::from_millis(300)) => {}
    }
    leases.answer(LeaseCall::Renew, LeaseAnswer::Normal);
    assert_eq!(next(&mut receiver, &clock).await.envelope.seq, 3);
    cancel.cancel();
    drop(receiver);
    let _ = task.await;
}

/// The time the computer slept is part of the lease, although the timers of
/// the consumer stood still meanwhile.
#[tokio::test(start_paused = true)]
async fn a_suspend_uses_up_the_lease_of_a_partition() {
    let test_clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
    let clock: Arc<dyn Clock> = Arc::new(test_clock.clone());
    let store = Memory::new(Arc::clone(&clock));
    let leases = Arc::new(FlakyLeases::new(
        Arc::new(store.clone()),
        Arc::clone(&clock),
    ));
    let broker = LogBroker::new(Arc::new(MemoryLog::new()), Arc::new(store), leases.clone())
        .partitions(1)
        .clock(Arc::clone(&clock));
    let events: Vec<_> = (1..=3).map(|seq| conformance::envelope(seq, 1)).collect();
    broker.publish(&events).await.expect("published");
    let consumer = broker
        .consumer("bot")
        .name("a")
        .lease_ttl(Duration::from_secs(30));
    let stats = consumer.stats();
    let (sender, mut receiver) = Deliveries::channel(1);
    let cancel = Cancellation::new();
    let task = tokio::spawn(Box::new(consumer).run(sender, cancel.clone()));

    assert_eq!(next(&mut receiver, &clock).await.envelope.seq, 1);
    // Event 2 is in the full pipeline and event 3 waits for room.
    clock.sleep(Duration::from_millis(100)).await;
    leases.answer(LeaseCall::Renew, LeaseAnswer::Unavailable);
    test_clock.suspend(Duration::from_secs(19));
    assert_eq!(next(&mut receiver, &clock).await.envelope.seq, 2);
    tokio::select! {
        delivery = receiver.recv() => panic!(
            "event {:?} was handed out on a lease that may have run out",
            delivery.map(|delivery| delivery.envelope.seq)
        ),
        () = clock.sleep(Duration::from_secs(1)) => {}
    }
    assert_eq!(stats.fenced(), 1);
    leases.answer(LeaseCall::Renew, LeaseAnswer::Normal);
    assert_eq!(next(&mut receiver, &clock).await.envelope.seq, 3);
    cancel.cancel();
    drop(receiver);
    let _ = task.await;
}

/// A store call that never answers costs its own partition, not the leases
/// of the others.
#[tokio::test(start_paused = true)]
async fn a_store_that_hangs_for_one_partition_does_not_stop_the_renewals() {
    let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    let store = Memory::new(Arc::clone(&clock));
    let leases = Arc::new(FlakyLeases::new(
        Arc::new(store.clone()),
        Arc::clone(&clock),
    ));
    let broker = LogBroker::new(Arc::new(MemoryLog::new()), Arc::new(store), leases.clone())
        .partitions(3)
        .clock(Arc::clone(&clock));
    // The first partition can never be taken.
    let key = |partition: u32| format!("broker:bot:partition:{partition}");
    leases.answer_for(&key(0), LeaseCall::Acquire, LeaseAnswer::Never);
    let consumer = broker
        .consumer("bot")
        .name("a")
        .lease_ttl(Duration::from_secs(15));
    let stats = consumer.stats();
    let (sender, mut receiver) = Deliveries::channel(8);
    let cancel = Cancellation::new();
    let task = tokio::spawn(Box::new(consumer).run(sender, cancel.clone()));
    let taken = async |partition: u32| leases.current(&key(partition)).await.unwrap();

    clock.sleep(Duration::from_secs(12)).await;
    assert_eq!(stats.partitions(), 2, "the others are taken all the same");
    let fence = taken(1).await.expect("held").fence;
    clock.sleep(Duration::from_secs(60)).await;
    let lease = taken(1).await.expect("still held");
    assert_eq!(lease.fence, fence, "it never lapsed");

    // Neither do renewals that hang for the third one.
    leases.answer_for(&key(2), LeaseCall::Renew, LeaseAnswer::Never);
    clock.sleep(Duration::from_secs(60)).await;
    let lease = taken(1).await.expect("still held");
    assert_eq!(lease.fence, fence, "it never lapsed");
    assert!(taken(2).await.is_none(), "the third one lapsed");
    let mut event = conformance::envelope(1, 1);
    event.partition = 1;
    broker.publish(&[event]).await.expect("published");
    assert_eq!(next(&mut receiver, &clock).await.envelope.seq, 1);

    // The consumer can still leave.
    cancel.cancel();
    drop(receiver);
    let _ = task.await;
    assert!(taken(1).await.is_none(), "given up");
}

/// A lease whose answer took long counts from the request, not from when the
/// consumer learns of it.
#[tokio::test(start_paused = true)]
async fn a_lease_answered_late_is_not_relied_on() {
    let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    let store = Memory::new(Arc::clone(&clock));
    let leases = Arc::new(FlakyLeases::new(
        Arc::new(store.clone()),
        Arc::clone(&clock),
    ));
    leases.answer(LeaseCall::Renew, LeaseAnswer::Unavailable);
    let late = LeaseAnswer::Late(Duration::from_secs(9));
    leases.answer(LeaseCall::Acquire, late);
    let broker = LogBroker::new(Arc::new(MemoryLog::new()), Arc::new(store), leases.clone())
        .partitions(1)
        .clock(Arc::clone(&clock));
    let event = |seq| [conformance::envelope(seq, 1)];
    broker.publish(&event(1)).await.expect("published");
    let consumer = broker
        .consumer("bot")
        .name("a")
        .lease_ttl(Duration::from_secs(30));
    let stats = consumer.stats();
    let (sender, mut receiver) = Deliveries::channel(1);
    let cancel = Cancellation::new();
    let task = tokio::spawn(Box::new(consumer).run(sender, cancel.clone()));

    // Taken at 0 s and known at 9 s, it may be relied on until 18 s, not 27 s.
    assert_eq!(next(&mut receiver, &clock).await.envelope.seq, 1);
    clock.sleep(Duration::from_secs(10)).await;
    broker.publish(&event(2)).await.expect("published");
    tokio::select! {
        delivery = receiver.recv() => panic!(
            "event {:?} was handed out on a lease that may have run out",
            delivery.map(|delivery| delivery.envelope.seq)
        ),
        () = clock.sleep(Duration::from_secs(6)) => {}
    }
    assert_eq!(stats.fenced(), 1);
    // The store is well again: the partition is renewed or taken anew.
    leases.answer(LeaseCall::Acquire, LeaseAnswer::Normal);
    leases.answer(LeaseCall::Renew, LeaseAnswer::Normal);
    assert_eq!(next(&mut receiver, &clock).await.envelope.seq, 2);
    cancel.cancel();
    drop(receiver);
    let _ = task.await;
}

/// A log and a key-value store that work like the ones in it until `stuck`:
/// from then on the log never says where a partition ends, and the store never
/// answers a write of progress.
struct Stuck<T> {
    inner: T,
    stuck: Arc<AtomicBool>,
}

impl<T> Stuck<T> {
    async fn pass(&self) {
        if self.stuck.load(Ordering::Acquire) {
            std::future::pending::<()>().await;
        }
    }
}

impl PartitionLog for Stuck<MemoryLog> {
    fn append<'a>(
        &'a self,
        topic: Topic,
        records: &'a [Append<'a>],
    ) -> BoxFuture<'a, Result<Vec<u64>, StoreError>> {
        self.inner.append(topic, records)
    }

    fn open(
        &self,
        topic: Topic,
        partition: u32,
        from: Option<u64>,
    ) -> BoxFuture<'_, Result<Box<dyn LogReader>, StoreError>> {
        self.inner.open(topic, partition, from)
    }

    fn next_offset(
        &self,
        topic: Topic,
        partition: u32,
    ) -> BoxFuture<'_, Result<Option<u64>, StoreError>> {
        Box::pin(async move {
            self.pass().await;
            self.inner.next_offset(topic, partition).await
        })
    }
}

impl Kv for Stuck<Memory> {
    fn now(&self) -> BoxFuture<'_, Result<Wall, StoreError>> {
        Kv::now(&self.inner)
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, Result<Option<KvEntry>, StoreError>> {
        self.inner.get(key)
    }

    fn put<'a>(
        &'a self,
        key: &'a str,
        value: Vec<u8>,
        ttl: Option<Duration>,
        expect: Expect,
    ) -> BoxFuture<'a, Result<u64, StoreError>> {
        Box::pin(async move {
            if key.contains(":commit:") {
                self.pass().await;
            }
            self.inner.put(key, value, ttl, expect).await
        })
    }

    fn delete<'a>(
        &'a self,
        key: &'a str,
        expect: Expect,
    ) -> BoxFuture<'a, Result<bool, StoreError>> {
        self.inner.delete(key, expect)
    }
}

/// Stops a consumer of one partition whose log (`log`) or store got stuck,
/// and checks that it gave the partition up in time.
async fn leaves_although_stuck(log: bool) {
    let clock: Arc<dyn Clock> = Arc::new(TestClock::new(Wall::from_unix_millis(0)));
    let store = Memory::new(Arc::clone(&clock));
    let never = Arc::new(AtomicBool::new(false));
    let stuck = Arc::new(AtomicBool::new(log));
    let broker = LogBroker::new(
        Arc::new(Stuck {
            inner: MemoryLog::new(),
            stuck: Arc::clone(if log { &stuck } else { &never }),
        }),
        Arc::new(Stuck {
            inner: store.clone(),
            stuck: Arc::clone(if log { &never } else { &stuck }),
        }),
        Arc::new(store.clone()),
    )
    .partitions(1)
    .clock(Arc::clone(&clock));
    let mut event = conformance::envelope(1, 1);
    event.partition = 0;
    broker.publish(&[event]).await.expect("published");
    let consumer = broker.consumer("bot").name("a");
    let (sender, mut receiver) = Deliveries::channel(8);
    let cancel = Cancellation::new();
    let task = tokio::spawn(Box::new(consumer).run(sender, cancel.clone()));
    if log {
        // The reader asks for the end of the partition when it takes it over.
        clock.sleep(Duration::from_secs(1)).await;
    } else {
        // The progress is written once the event is handled.
        let delivery = next(&mut receiver, &clock).await;
        stuck.store(true, Ordering::Release);
        drop(delivery);
        clock.sleep(Duration::from_secs(12)).await;
    }
    let key = "broker:bot:partition:0";
    assert!(store.current(key).await.unwrap().is_some(), "still held");
    cancel.cancel();
    tokio::select! {
        ended = task => ended.expect("no panic").expect("stopped, not failed"),
        () = clock.sleep(Duration::from_secs(10)) => panic!("the consumer waits for the stuck call"),
    }
    let lease = store.current(key).await.unwrap();
    assert!(lease.is_none(), "the next owner need not wait for the TTL");
}

#[tokio::test(start_paused = true)]
async fn a_consumer_leaves_although_a_reader_is_stuck_in_the_log() {
    leaves_although_stuck(true).await;
}

#[tokio::test(start_paused = true)]
async fn a_consumer_leaves_although_its_progress_cannot_be_written() {
    leaves_although_stuck(false).await;
}

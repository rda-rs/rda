//! The shared conformance suite every broker backend must pass (feature
//! `unstable-conformance`).
//!
//! A broker backend has two halves: a publisher that the gateway process
//! writes envelopes and reads commands with, and a consumer, an
//! [`EventSource`] for workers. The functions here drive both halves
//! through a [`TestBroker`] and panic with a description of the first
//! violation of the [`EventSource`] contract:
//!
//! - [`sharing`]: consumers split the partitions, every event is delivered
//!   once, in order per partition, and a publisher's repeats are dropped;
//! - [`crash_redelivery`]: the unfinished events of a consumer that died
//!   go to the partition's next owner, marked as delivered before;
//! - [`quarantine`]: an event that keeps failing is set aside and the
//!   partition moves on;
//! - [`signing`]: envelopes without a valid MAC are dropped;
//! - [`commands`] and [`reply_partition`]: worker commands reach the
//!   gateway process, with the partition their answers must go to;
//! - [`hooks`]: partition hooks run before a partition is read, and every
//!   delivery carries a cache position that grows within its partition;
//! - [`handover`]: a consumer that gives a partition up while it is in the
//!   middle of handing out a batch stops there, so the partition is never
//!   delivered by two consumers at once;
//! - [`partition_count`]: a consumer with another partition count than the
//!   gateway process stops with an error that says so.
//!
//! Run them from the backend's tests with [`all`]:
//!
//! ```ignore
//! rda_gateway::source::conformance::all(&MyFactory, clock).await;
//! ```
//!
//! The suite waits by the [`Clock`] it is given (a real clock: the brokers
//! under test run in real time) and gives up on a condition after 30
//! seconds of it. It spawns the consumers on the current tokio runtime.

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};
use rda_model::id::GuildId;
use rda_rt::tokio::Cancellation;
use rda_store::{StoreError, StoreErrorKind};
use tokio::sync::mpsc;

use super::command::{CommandKind, CommandSink, ShardCommand};
use super::partition::PartitionKey;
use super::{
    Deliveries, Delivery, EnvelopeKeys, EventEnvelope, EventSource, PartitionHooks,
    QuarantinedEvent,
};
use crate::shard::command::{BotActivity, BotPresence};

/// How long the suite waits for a condition.
const LIMIT: Duration = Duration::from_secs(30);
/// How often it looks again.
const STEP: Duration = Duration::from_millis(20);
/// The partition count the suite expects of a [`TestBroker`].
pub const PARTITIONS: u32 = 4;

/// Makes a fresh, empty broker for each test of the suite.
pub trait BrokerFactory: Send + Sync {
    /// A broker for the test named `test`, with [`PARTITIONS`] partitions,
    /// sharing nothing with the brokers of other calls (a fresh key prefix,
    /// stream or topic name).
    fn broker(&self, test: &'static str) -> BoxFuture<'_, Box<dyn TestBroker>>;
}

/// One broker under test: both halves of a backend, configured for quick
/// tests (a lease TTL of about one second and short polls).
pub trait TestBroker: Send + Sync {
    /// Publishes `envelopes`, signed with `keys` when given, and returns
    /// once the broker stored them.
    fn publish<'a>(
        &'a self,
        envelopes: &'a [EventEnvelope],
        keys: Option<&'a EnvelopeKeys>,
    ) -> BoxFuture<'a, ()>;

    /// A consumer in the group `bot` set up as `setup` says; it does not
    /// run until the suite runs its source.
    fn consumer(&self, setup: ConsumerSetup) -> TestConsumer;

    /// Records the partition count, as a gateway process with `partitions`
    /// partitions does.
    fn announce_partitions(&self, partitions: u32) -> BoxFuture<'_, Result<(), StoreError>>;

    /// Records the total shard count for the workers' command sinks.
    fn announce_shards(&self, total: u32) -> BoxFuture<'_, ()>;

    /// Publishes `command` unsigned, the way a writer without the keys
    /// would.
    fn send_unsigned<'a>(&'a self, command: &'a ShardCommand) -> BoxFuture<'a, ()>;

    /// The last presence sent to `shard`, as the gateway process reads it
    /// to identify with, checking its MAC with `keys`.
    fn last_presence<'a>(
        &'a self,
        shard: u32,
        keys: Option<&'a EnvelopeKeys>,
    ) -> BoxFuture<'a, Option<ShardCommand>>;

    /// A reader of the commands of `shards`, checking MACs with `keys`.
    fn command_reader<'a>(
        &'a self,
        shards: Range<u32>,
        keys: Option<&'a EnvelopeKeys>,
    ) -> BoxFuture<'a, Box<dyn TestCommandReader>>;

    /// The events in quarantine, at most `limit`.
    fn list_quarantined(&self, limit: usize) -> BoxFuture<'_, Vec<QuarantinedEvent>>;

    /// Publishes the quarantined event `id` of `partition` again; `false`
    /// when there is none.
    fn replay<'a>(&'a self, partition: u32, id: &'a str) -> BoxFuture<'a, bool>;

    /// Gives the quarantined event `id` of `partition` up; `false` when
    /// there is none.
    fn discard<'a>(&'a self, partition: u32, id: &'a str) -> BoxFuture<'a, bool>;

    /// Removes what the test left in the broker.
    fn cleanup(&self) -> BoxFuture<'_, ()>;
}

/// How the suite wants a consumer.
#[derive(Clone)]
#[non_exhaustive]
pub struct ConsumerSetup {
    /// The consumer's name in the group; names order the partition
    /// assignment (`p mod n` to the n-th name in sort order).
    pub name: String,
    /// Deliveries without an acknowledgement before an event goes to
    /// quarantine.
    pub max_attempts: u32,
    /// The keys envelopes must be signed with, if any.
    pub keys: Option<EnvelopeKeys>,
    /// Hooks to call when partitions move.
    pub hooks: Option<Arc<dyn PartitionHooks>>,
}

impl ConsumerSetup {
    fn named(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            max_attempts: 3,
            keys: None,
            hooks: None,
        }
    }
}

/// A consumer made by [`TestBroker::consumer`], with [`TestConsumer::new`].
#[non_exhaustive]
pub struct TestConsumer {
    /// The event source to run.
    pub source: Box<dyn EventSource>,
    /// Its counters.
    pub probe: Arc<dyn ConsumerProbe>,
    /// Its command sink.
    pub commands: Arc<dyn CommandSink>,
}

impl TestConsumer {
    /// The consumer `source` with its counters `probe` and its command
    /// sink `commands`.
    pub fn new(
        source: Box<dyn EventSource>,
        probe: Arc<dyn ConsumerProbe>,
        commands: Arc<dyn CommandSink>,
    ) -> Self {
        Self {
            source,
            probe,
            commands,
        }
    }
}

/// The counters of a consumer the suite checks.
pub trait ConsumerProbe: Send + Sync {
    /// Partitions held now.
    fn partitions(&self) -> usize;
    /// Events acknowledged after their token was dropped.
    fn acknowledged(&self) -> u64;
    /// Entries dropped for a missing or wrong MAC (or not decoding).
    fn rejected(&self) -> u64;
    /// Events moved to quarantine.
    fn quarantined(&self) -> u64;
}

/// Reads worker commands, as the gateway process does.
pub trait TestCommandReader: Send {
    /// The commands that arrived since the last call; waits a little for
    /// one when none did.
    fn read(&mut self) -> BoxFuture<'_, Vec<ShardCommand>>;
    /// Entries dropped because they did not decode.
    fn rejected(&self) -> u64;
}

/// Runs every test of the suite, each on a fresh broker from `factory`.
///
/// # Panics
///
/// Panics at the first violated contract.
pub async fn all(factory: &dyn BrokerFactory, clock: Arc<dyn Clock>) {
    sharing(&*factory.broker("sharing").await, &clock).await;
    crash_redelivery(&*factory.broker("crash").await, &clock).await;
    quarantine(&*factory.broker("quarantine").await, &clock).await;
    signing(&*factory.broker("signing").await, &clock).await;
    commands(&*factory.broker("commands").await, &clock).await;
    reply_partition(&*factory.broker("reply").await, &clock).await;
    hooks(&*factory.broker("hooks").await, &clock).await;
    slow_hook(&*factory.broker("slow_hook").await, &clock).await;
    handover(&*factory.broker("handover").await, &clock).await;
    partition_count(&*factory.broker("count").await, &clock).await;
    racing_counts(&*factory.broker("racing").await, &clock).await;
}

/// A MESSAGE_CREATE of guild `guild` with sequence number `seq` on shard 0.
pub fn envelope(seq: u64, guild: u64) -> EventEnvelope {
    let raw = Bytes::from(format!(
        r#"{{"op":0,"s":{seq},"t":"MESSAGE_CREATE","d":{{"id":"{seq}","guild_id":"{guild}"}}}}"#
    ));
    let partition = PartitionKey::of(0, &raw).partition(PARTITIONS);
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

/// A consumer running on the tokio runtime.
struct Running {
    deliveries: mpsc::Receiver<Delivery>,
    probe: Arc<dyn ConsumerProbe>,
    cancel: Cancellation,
    task: tokio::task::JoinHandle<()>,
}

impl Running {
    fn start(consumer: TestConsumer) -> Self {
        Self::start_with(consumer, 64)
    }

    /// Starts `consumer` with room for `slots` deliveries the test has not
    /// received yet.
    fn start_with(consumer: TestConsumer, slots: usize) -> Self {
        let (sender, deliveries) = Deliveries::channel(slots);
        let cancel = Cancellation::new();
        let source = consumer.source;
        let task = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                if let Err(error) = source.run(sender, cancel).await {
                    panic!("the source stopped with an error: {error}");
                }
            }
        });
        Self {
            deliveries,
            probe: consumer.probe,
            cancel,
            task,
        }
    }

    /// The next delivery, within the time limit.
    async fn next(&mut self, clock: &Arc<dyn Clock>) -> Delivery {
        tokio::select! {
            delivery = self.deliveries.recv() => delivery.expect("the source keeps running"),
            () = clock.sleep(LIMIT) => panic!("no delivery arrived in time"),
        }
    }

    /// Stops the consumer gracefully.
    async fn stop(self) {
        self.cancel.cancel();
        self.task.await.expect("the source stops cleanly");
    }

    /// Kills the consumer: no graceful leave, events in flight stay
    /// unacknowledged.
    async fn crash(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

/// Waits until `condition` holds; panics with `what` after the limit.
async fn eventually(clock: &Arc<dyn Clock>, what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = clock.mono() + LIMIT;
    while !condition() {
        assert!(clock.mono() < deadline, "timed out waiting until {what}");
        clock.sleep(STEP).await;
    }
}

/// A consumer runs while no partition count, or its own, is recorded. One
/// with another count than the gateway process stops with an error that names
/// both, also when the gateway process started after it, and so does a gateway
/// process with another count than the one that runs.
///
/// # Panics
///
/// Panics when the contract is violated.
pub async fn partition_count(broker: &dyn TestBroker, clock: &Arc<dyn Clock>) {
    let running = Running::start(broker.consumer(ConsumerSetup::named("a")));
    eventually(clock, "a consumer runs without a recorded count", || {
        running.probe.partitions() == PARTITIONS as usize
    })
    .await;
    running.stop().await;

    // The consumer runs already when the first gateway process starts.
    let (sender, deliveries) = Deliveries::channel(64);
    let consumer = broker.consumer(ConsumerSetup::named("a"));
    let running = tokio::spawn(consumer.source.run(sender, Cancellation::new()));
    eventually(clock, "the consumer holds every partition", || {
        consumer.probe.partitions() == PARTITIONS as usize
    })
    .await;
    let other = PARTITIONS * 2;
    let announced = broker.announce_partitions(other).await;
    announced.expect("the first count is recorded");
    let stopped = tokio::select! {
        stopped = running => stopped.expect("the source does not panic"),
        () = clock.sleep(LIMIT) => panic!("a consumer with another partition count went on"),
    };
    let error = stopped
        .expect_err("another partition count is an error")
        .to_string();
    for count in [PARTITIONS, other] {
        assert!(error.contains(&count.to_string()), "{error}");
    }
    drop(deliveries);

    let error = broker
        .announce_partitions(PARTITIONS)
        .await
        .expect_err("two gateway processes with different counts");
    assert_eq!(error.kind(), StoreErrorKind::Invalid, "{error}");
    let again = broker.announce_partitions(other).await;
    again.expect("the same count is recorded again");
    broker.cleanup().await;
}

/// Of two gateway processes with different partition counts that start at the
/// same time, one is told.
///
/// # Panics
///
/// Panics when the contract is violated.
pub async fn racing_counts(broker: &dyn TestBroker, _: &Arc<dyn Clock>) {
    let (one, other) = tokio::join!(
        broker.announce_partitions(PARTITIONS),
        broker.announce_partitions(PARTITIONS * 2),
    );
    assert!(one.is_ok() != other.is_ok(), "{one:?} {other:?}");
    broker.cleanup().await;
}

/// Two consumers share the partitions; each event is delivered once, in
/// publishing order within its partition, and a publisher's repeats are
/// not delivered again.
///
/// # Panics
///
/// Panics when the contract is violated.
pub async fn sharing(broker: &dyn TestBroker, clock: &Arc<dyn Clock>) {
    let mut first = Running::start(broker.consumer(ConsumerSetup::named("a")));
    let mut second = Running::start(broker.consumer(ConsumerSetup::named("b")));
    eventually(clock, "two consumers hold two partitions each", || {
        first.probe.partitions() == 2 && second.probe.partitions() == 2
    })
    .await;

    let events: Vec<_> = (1..=40).map(|seq| envelope(seq, 1000 + seq % 7)).collect();
    broker.publish(&events, None).await;
    // A publisher that retried: the repeats are not handled again.
    broker.publish(&events[..10], None).await;

    let mut handled: BTreeMap<u32, Vec<u64>> = BTreeMap::new();
    let mut by_consumer = [0, 0];
    let deadline = clock.mono() + LIMIT;
    while handled.values().map(Vec::len).sum::<usize>() < 40 {
        let (index, delivery) = tokio::select! {
            Some(delivery) = first.deliveries.recv() => (0, delivery),
            Some(delivery) = second.deliveries.recv() => (1, delivery),
            () = clock.sleep_until(deadline) => panic!("not every event arrived: {handled:?}"),
        };
        by_consumer[index] += 1;
        handled
            .entry(delivery.envelope.partition)
            .or_default()
            .push(delivery.envelope.seq);
    }
    assert!(
        by_consumer[0] > 0 && by_consumer[1] > 0,
        "both consumers receive events: {by_consumer:?}"
    );
    for seqs in handled.values() {
        assert!(
            seqs.is_sorted(),
            "a partition is delivered in order: {seqs:?}"
        );
    }
    eventually(clock, "every event is acknowledged", || {
        first.probe.acknowledged() + second.probe.acknowledged() == 40
    })
    .await;
    // Give stray repeats a moment to show up.
    clock.sleep(Duration::from_millis(300)).await;
    assert!(
        first.deliveries.try_recv().is_err() && second.deliveries.try_recv().is_err(),
        "a repeated event was delivered again"
    );
    first.stop().await;
    second.stop().await;
    broker.cleanup().await;
}

/// A consumer dies while handling an event; the partition's next owner
/// receives it again, marked as delivered before, and nothing it finished.
///
/// # Panics
///
/// Panics when the contract is violated.
pub async fn crash_redelivery(broker: &dyn TestBroker, clock: &Arc<dyn Clock>) {
    let mut crashing = Running::start(broker.consumer(ConsumerSetup::named("a")));
    eventually(clock, "one consumer holds every partition", || {
        crashing.probe.partitions() == PARTITIONS as usize
    })
    .await;
    broker
        .publish(&[envelope(1, 5), envelope(2, 5)], None)
        .await;
    let one = crashing.next(clock).await;
    let two = crashing.next(clock).await;
    assert_eq!((one.envelope.seq, two.envelope.seq), (1, 2));
    // Event 1 is handled; the worker dies while handling event 2.
    drop(one);
    eventually(clock, "the handled event is acknowledged", || {
        crashing.probe.acknowledged() == 1
    })
    .await;
    crashing.crash().await;
    two.leave_unfinished();

    let mut next = Running::start(broker.consumer(ConsumerSetup::named("b")));
    let again = next.next(clock).await;
    assert_eq!(
        again.envelope.seq, 2,
        "only the unfinished event comes back"
    );
    assert!(
        again.envelope.attempt >= 1,
        "a redelivered event counts its earlier delivery"
    );
    drop(again);
    eventually(clock, "the redelivered event is acknowledged", || {
        next.probe.acknowledged() == 1
    })
    .await;
    clock.sleep(Duration::from_millis(300)).await;
    assert!(
        next.deliveries.try_recv().is_err(),
        "a finished event came back"
    );
    next.stop().await;
    broker.cleanup().await;
}

/// With one allowed attempt, an event whose consumer died is quarantined
/// by the next owner instead of being delivered again, until it is
/// replayed.
///
/// # Panics
///
/// Panics when the contract is violated.
pub async fn quarantine(broker: &dyn TestBroker, clock: &Arc<dyn Clock>) {
    let setup = |name| ConsumerSetup {
        max_attempts: 1,
        ..ConsumerSetup::named(name)
    };
    let mut crashing = Running::start(broker.consumer(setup("a")));
    eventually(clock, "one consumer holds every partition", || {
        crashing.probe.partitions() == PARTITIONS as usize
    })
    .await;
    broker.publish(&[envelope(1, 5)], None).await;
    let poison = crashing.next(clock).await;
    crashing.crash().await;
    poison.leave_unfinished();

    let mut next = Running::start(broker.consumer(setup("b")));
    eventually(clock, "the poison event is quarantined", || {
        next.probe.quarantined() == 1
    })
    .await;
    // The partition moves on.
    broker.publish(&[envelope(2, 5)], None).await;
    let after = next.next(clock).await;
    assert_eq!(
        after.envelope.seq, 2,
        "the quarantined event is not delivered"
    );
    drop(after);

    // It can be looked at and, with its cause fixed, handled after all.
    let listed = broker.list_quarantined(usize::MAX).await;
    assert_eq!(listed.len(), 1);
    let (partition, id) = (listed[0].partition, &listed[0].id);
    assert_eq!(listed[0].event.as_ref().map(|event| event.seq), Ok(1));
    assert!(!broker.replay(partition, "99999999999").await);
    assert!(broker.replay(partition, id).await);
    let replayed = next.next(clock).await;
    assert_eq!(replayed.envelope.seq, 1, "the event is published again");
    drop(replayed);
    assert!(broker.list_quarantined(10).await.is_empty());
    assert!(!broker.replay(partition, id).await, "it is gone");
    assert!(!broker.discard(partition, id).await, "it is gone");
    next.stop().await;
    broker.cleanup().await;
}

/// A consumer with keys drops unsigned envelopes and envelopes signed with
/// other keys, and counts them.
///
/// # Panics
///
/// Panics when the contract is violated.
pub async fn signing(broker: &dyn TestBroker, clock: &Arc<dyn Clock>) {
    let keys = EnvelopeKeys::new(1, [7; 32]).expect("a valid key");
    let forged = EnvelopeKeys::new(1, [8; 32]).expect("a valid key");
    let mut consumer = Running::start(broker.consumer(ConsumerSetup {
        keys: Some(keys.clone()),
        ..ConsumerSetup::named("a")
    }));
    eventually(clock, "the consumer holds every partition", || {
        consumer.probe.partitions() == PARTITIONS as usize
    })
    .await;
    broker.publish(&[envelope(1, 5)], None).await;
    broker.publish(&[envelope(2, 5)], Some(&forged)).await;
    broker.publish(&[envelope(3, 5)], Some(&keys)).await;
    let delivery = consumer.next(clock).await;
    assert_eq!(delivery.envelope.seq, 3, "only the signed envelope arrives");
    eventually(clock, "both bad envelopes are counted", || {
        consumer.probe.rejected() == 2
    })
    .await;
    drop(delivery);
    consumer.stop().await;
    broker.cleanup().await;
}

/// Worker commands reach the reader of their shard, a presence is kept for
/// the next identify, and unsigned commands are refused.
///
/// # Panics
///
/// Panics when the contract is violated.
pub async fn commands(broker: &dyn TestBroker, clock: &Arc<dyn Clock>) {
    let keys = EnvelopeKeys::new(1, [7; 32]).expect("a valid key");
    let mut reader = broker.command_reader(0..2, Some(&keys)).await;
    broker.announce_shards(2).await;
    let signed = |name| ConsumerSetup {
        keys: Some(keys.clone()),
        ..ConsumerSetup::named(name)
    };
    // One worker holds every partition; the other none.
    let consumer = broker.consumer(signed("a"));
    let sink = Arc::clone(&consumer.commands);
    let idle = broker.consumer(signed("b")).commands;
    let running = Running::start(consumer);
    eventually(clock, "the consumer holds every partition", || {
        running.probe.partitions() == PARTITIONS as usize
    })
    .await;
    assert_eq!(
        sink.shard_count().await,
        Some(2),
        "the shard count is known"
    );

    let presence = BotPresence::online().activity(BotActivity::playing("chess"));
    let at = Wall::from_unix_millis(1_000);
    let command = |shard, payload| ShardCommand::new(shard, payload, at).expect("a valid command");
    let payload = presence.payload().expect("a presence payload");
    sink.send(command(1, payload)).await.expect("sent");
    sink.send(command(0, member_request(77)))
        .await
        .expect("sent");
    idle.send(command(0, member_request(77)))
        .await
        .expect("sent");

    let mut read = Vec::new();
    let deadline = clock.mono() + LIMIT;
    while read.len() < 3 {
        assert!(
            clock.mono() < deadline,
            "not every command arrived: {read:?}"
        );
        read.extend(reader.read().await);
    }
    let found = read
        .iter()
        .find(|command| command.kind == CommandKind::Presence)
        .expect("the presence arrives");
    assert_eq!(found.shard, 1);
    assert_eq!(BotPresence::from_payload(&found.payload), Some(presence));
    let requests: Vec<_> = read
        .iter()
        .filter(|command| command.kind == CommandKind::RequestMembers)
        .collect();
    assert_eq!(requests.len(), 2);
    // The worker holding the guild's partition needs no reply partition;
    // the one holding none cannot get one either.
    assert!(requests.iter().all(|c| c.reply_partition.is_none()));
    assert_eq!(requests[0].nonce().as_deref(), Some("n-1"));
    let kept = broker.last_presence(1, Some(&keys)).await;
    assert_eq!(
        kept.expect("the presence is kept").kind,
        CommandKind::Presence
    );
    assert!(broker.last_presence(0, Some(&keys)).await.is_none());
    // Nothing is read twice, and unsigned commands are refused.
    broker.send_unsigned(&command(0, member_request(77))).await;
    let deadline = clock.mono() + LIMIT;
    while reader.rejected() == 0 {
        assert!(
            clock.mono() < deadline,
            "the unsigned command is not refused"
        );
        let again = reader.read().await;
        assert!(again.is_empty(), "a command was read twice: {again:?}");
    }
    assert_eq!(reader.rejected(), 1);
    running.stop().await;
    broker.cleanup().await;
}

/// A member request from a worker that does not hold the guild's partition
/// names the lowest partition the worker holds, so the chunks reach it.
///
/// # Panics
///
/// Panics when the contract is violated.
pub async fn reply_partition(broker: &dyn TestBroker, clock: &Arc<dyn Clock>) {
    let mut reader = broker.command_reader(0..1, None).await;
    let first = broker.consumer(ConsumerSetup::named("a"));
    let second = broker.consumer(ConsumerSetup::named("b"));
    let sinks = [Arc::clone(&first.commands), Arc::clone(&second.commands)];
    let running = [Running::start(first), Running::start(second)];
    eventually(clock, "two consumers hold two partitions each", || {
        running.iter().all(|r| r.probe.partitions() == 2)
    })
    .await;
    // A guild in partition 0 (held by "a") requested from "b".
    let guild = (1..)
        .find(|&id| {
            GuildId::new(id)
                .is_some_and(|guild| PartitionKey::Guild(guild).partition(PARTITIONS) == 0)
        })
        .expect("some guild is in partition 0");
    let command = ShardCommand::new(0, member_request(guild), Wall::UNIX_EPOCH).expect("valid");
    sinks[1].send(command.clone()).await.expect("sent");
    let mut read = Vec::new();
    let deadline = clock.mono() + LIMIT;
    while read.is_empty() {
        assert!(clock.mono() < deadline, "the command does not arrive");
        read.extend(reader.read().await);
    }
    sinks[0].send(command).await.expect("sent");
    while read.len() < 2 {
        assert!(clock.mono() < deadline, "the command does not arrive");
        read.extend(reader.read().await);
    }
    // "b" holds partitions 1 and 3 (`p mod 2 == 1`) and names the lowest.
    assert_eq!(read[0].reply_partition, Some(1));
    assert_eq!(read[1].reply_partition, None);
    for running in running {
        running.stop().await;
    }
    broker.cleanup().await;
}

/// Records the hooks' calls.
struct Recorder {
    calls: Mutex<Vec<(&'static str, u32)>>,
    clock: Arc<dyn Clock>,
}

impl Recorder {
    fn calls(&self, kind: &str) -> Vec<u32> {
        let mut found: Vec<u32> = self
            .calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(call, _)| *call == kind)
            .map(|(_, partition)| *partition)
            .collect();
        found.sort_unstable();
        found
    }
}

impl PartitionHooks for Recorder {
    fn acquired(&self, partition: u32, _: u32) -> BoxFuture<'static, ()> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(("acquired", partition));
        // Takes a while, like a snapshot download.
        let sleep = self.clock.sleep(Duration::from_millis(100));
        Box::pin(sleep)
    }

    fn released(&self, partition: u32, _: u32) {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(("released", partition));
    }
}

/// The hooks run before a partition is read and when it moves away, and
/// deliveries carry cache positions that grow within a partition.
///
/// # Panics
///
/// Panics when the contract is violated.
pub async fn hooks(broker: &dyn TestBroker, clock: &Arc<dyn Clock>) {
    let events = [envelope(1, 5), envelope(2, 5)];
    let partition = events[0].partition;
    broker.publish(&events, None).await;
    let recorder = |clock: &Arc<dyn Clock>| {
        Arc::new(Recorder {
            calls: Mutex::default(),
            clock: Arc::clone(clock),
        })
    };
    let first_hooks = recorder(clock);
    let mut first = Running::start(broker.consumer(ConsumerSetup {
        hooks: Some(first_hooks.clone()),
        ..ConsumerSetup::named("a")
    }));
    let one = first.next(clock).await;
    assert!(
        first_hooks.calls("acquired").contains(&partition),
        "the partition is warmed before its first event"
    );
    let two = first.next(clock).await;
    let (Some(a), Some(b)) = (one.token.cache_position(), two.token.cache_position()) else {
        panic!("deliveries carry a cache position");
    };
    assert!(a < b, "positions grow within a partition: {a:?} {b:?}");
    drop((one, two));
    eventually(clock, "both events are acknowledged", || {
        first.probe.acknowledged() == 2
    })
    .await;

    // A second consumer takes half the partitions: the first gives them up.
    let second_hooks = recorder(clock);
    let second = Running::start(broker.consumer(ConsumerSetup {
        hooks: Some(second_hooks.clone()),
        ..ConsumerSetup::named("b")
    }));
    eventually(clock, "the partitions are split", || {
        second.probe.partitions() == 2 && first.probe.partitions() == 2
    })
    .await;
    eventually(clock, "the first consumer released two partitions", || {
        first_hooks.calls("released").len() == 2
    })
    .await;
    eventually(clock, "the second consumer acquired two partitions", || {
        second_hooks.calls("acquired").len() == 2
    })
    .await;
    assert_eq!(
        second_hooks.calls("acquired"),
        first_hooks.calls("released"),
        "the released partitions are the acquired ones"
    );
    first.stop().await;
    second.stop().await;
    broker.cleanup().await;
}

/// Hooks that never finish for partition `.0`.
struct Stuck(u32);

impl PartitionHooks for Stuck {
    fn acquired(&self, partition: u32, _: u32) -> BoxFuture<'static, ()> {
        if partition == self.0 {
            return Box::pin(std::future::pending());
        }
        Box::pin(std::future::ready(()))
    }

    fn released(&self, _: u32, _: u32) {}
}

/// While the hooks are at work on one partition, for example because the
/// process that has its snapshot does not answer, the others are read.
///
/// # Panics
///
/// Panics when the contract is violated.
pub async fn slow_hook(broker: &dyn TestBroker, clock: &Arc<dyn Clock>) {
    let stuck = envelope(1, 5);
    let other = (6..)
        .map(|guild| envelope(2, guild))
        .find(|other| other.partition != stuck.partition)
        .expect("some guild is in another partition");
    let hooks = Arc::new(Stuck(stuck.partition));
    broker.publish(&[stuck, other.clone()], None).await;
    let mut running = Running::start(broker.consumer(ConsumerSetup {
        hooks: Some(hooks),
        ..ConsumerSetup::named("a")
    }));
    let delivery = running.next(clock).await;
    assert_eq!(delivery.envelope.partition, other.partition);
    drop(delivery);
    // Also the events that come later.
    let later = EventEnvelope { seq: 3, ..other };
    broker.publish(&[later], None).await;
    let delivery = running.next(clock).await;
    assert_eq!(delivery.envelope.seq, 3);
    drop(delivery);
    running.stop().await;
    broker.cleanup().await;
}

/// A consumer is in the middle of handing out a batch of a partition when
/// a second consumer joins and the partition moves to it. The first
/// consumer stops handing out the partition's events before it gives the
/// partition up: once the new owner delivers the partition, the old one
/// delivers nothing more of it, and the new owner delivers every event in
/// order.
///
/// # Panics
///
/// Panics when the contract is violated.
pub async fn handover(broker: &dyn TestBroker, clock: &Arc<dyn Clock>) {
    const EVENTS: u64 = 20;
    // A guild whose partition goes to "a", the first of two members.
    let guild = (1..)
        .find(|&guild| envelope(1, guild).partition.is_multiple_of(2))
        .expect("some guild maps to an even partition");
    let events: Vec<_> = (1..=EVENTS).map(|seq| envelope(seq, guild)).collect();
    broker.publish(&events, None).await;

    // One slot: the old owner hands out event 1, then event 2, and then
    // waits with the rest of its batch still to hand out.
    let mut old = Running::start_with(broker.consumer(ConsumerSetup::named("b")), 1);
    let first = old.next(clock).await;
    assert_eq!(
        first.envelope.seq, 1,
        "the partition starts at its first event"
    );

    // The partition moves to the new consumer while event 1 is still
    // being handled at the old one.
    let mut new = Running::start(broker.consumer(ConsumerSetup::named("a")));
    let mut taken = Vec::new();
    let deadline = clock.mono() + LIMIT;
    while taken.last() != Some(&EVENTS) {
        let delivery = tokio::select! {
            Some(delivery) = new.deliveries.recv() => delivery,
            () = clock.sleep_until(deadline) => panic!("the new owner did not deliver every event: {taken:?}"),
        };
        taken.push(delivery.envelope.seq);
    }
    assert!(
        taken.is_sorted() && taken.first() == Some(&1),
        "the new owner delivers the partition in order from its first unfinished event: {taken:?}"
    );

    // Whatever the old owner still hands out now was handed out after the
    // partition moved.
    let mut late = Vec::new();
    let quiet = clock.mono() + Duration::from_millis(500);
    loop {
        tokio::select! {
            Some(delivery) = old.deliveries.recv() => late.push(delivery.envelope.seq),
            () = clock.sleep_until(quiet) => break,
        }
    }
    assert!(
        late.iter().all(|&seq| seq <= 2),
        "the old owner kept delivering a partition it gave up: {late:?}"
    );
    drop(first);
    old.stop().await;
    new.stop().await;
    broker.cleanup().await;
}

/// A [`TestBroker`] over a [`LogBroker`](super::log::LogBroker), for log
/// backends: build the broker on the backend's log (with
/// [`PARTITIONS`] partitions), wrap it, and hand it out from a
/// [`BrokerFactory`]. Consumers get a one-second lease TTL.
pub struct LogTestBroker {
    broker: super::log::LogBroker,
    cleanup: Option<Box<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>>,
}

impl LogTestBroker {
    /// Wraps `broker`.
    pub fn new(broker: super::log::LogBroker) -> Self {
        Self {
            broker,
            cleanup: None,
        }
    }

    /// Runs `cleanup` at the end of the test, to remove what it left in
    /// the backend.
    #[must_use]
    pub fn cleanup(
        mut self,
        cleanup: impl Fn() -> BoxFuture<'static, ()> + Send + Sync + 'static,
    ) -> Self {
        self.cleanup = Some(Box::new(cleanup));
        self
    }

    fn with(&self, keys: Option<&EnvelopeKeys>) -> super::log::LogBroker {
        match keys {
            Some(keys) => self.broker.clone().keys(keys.clone()),
            None => self.broker.clone(),
        }
    }
}

/// The counters of a log consumer.
struct LogProbe(Arc<super::log::LogConsumerStats>);

impl ConsumerProbe for LogProbe {
    fn partitions(&self) -> usize {
        self.0.partitions()
    }
    fn acknowledged(&self) -> u64 {
        self.0.acknowledged()
    }
    fn rejected(&self) -> u64 {
        self.0.rejected()
    }
    fn quarantined(&self) -> u64 {
        self.0.quarantined()
    }
}

/// A log broker's command reader.
struct LogReaderProbe(super::log::LogCommandReader);

impl TestCommandReader for LogReaderProbe {
    fn read(&mut self) -> BoxFuture<'_, Vec<ShardCommand>> {
        Box::pin(async move { self.0.read().await.expect("commands are read") })
    }
    fn rejected(&self) -> u64 {
        self.0.rejected()
    }
}

impl TestBroker for LogTestBroker {
    fn publish<'a>(
        &'a self,
        envelopes: &'a [EventEnvelope],
        keys: Option<&'a EnvelopeKeys>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.with(keys)
                .publish(envelopes)
                .await
                .expect("the envelopes are published");
        })
    }

    fn consumer(&self, setup: ConsumerSetup) -> TestConsumer {
        let mut consumer = self
            .with(setup.keys.as_ref())
            .consumer("bot")
            .name(&setup.name)
            .max_attempts(setup.max_attempts)
            .lease_ttl(Duration::from_secs(1));
        if let Some(hooks) = setup.hooks {
            consumer = consumer.hooks(hooks);
        }
        TestConsumer {
            probe: Arc::new(LogProbe(consumer.stats())),
            commands: Arc::new(consumer.commands()),
            source: Box::new(consumer),
        }
    }

    fn announce_partitions(&self, partitions: u32) -> BoxFuture<'_, Result<(), StoreError>> {
        let broker = self.broker.clone().partitions(partitions);
        Box::pin(async move { broker.announce_partitions().await })
    }

    fn announce_shards(&self, total: u32) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.broker
                .announce_shards(total)
                .await
                .expect("the shard count is stored");
        })
    }

    fn send_unsigned<'a>(&'a self, command: &'a ShardCommand) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.broker
                .send_command(command)
                .await
                .expect("the command is sent");
        })
    }

    fn last_presence<'a>(
        &'a self,
        shard: u32,
        keys: Option<&'a EnvelopeKeys>,
    ) -> BoxFuture<'a, Option<ShardCommand>> {
        Box::pin(async move {
            self.with(keys)
                .last_presence(shard)
                .await
                .expect("the presence is read")
        })
    }

    fn command_reader<'a>(
        &'a self,
        shards: Range<u32>,
        keys: Option<&'a EnvelopeKeys>,
    ) -> BoxFuture<'a, Box<dyn TestCommandReader>> {
        Box::pin(async move {
            let reader = self
                .with(keys)
                .command_reader(shards)
                .await
                .expect("a command reader opens");
            Box::new(LogReaderProbe(reader)) as Box<dyn TestCommandReader>
        })
    }

    fn list_quarantined(&self, limit: usize) -> BoxFuture<'_, Vec<QuarantinedEvent>> {
        Box::pin(async move {
            let listed = self.broker.quarantined(limit).await;
            listed.expect("the quarantine is read")
        })
    }

    fn replay<'a>(&'a self, partition: u32, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let replayed = self.broker.replay(partition, id).await;
            replayed.expect("the event is replayed")
        })
    }

    fn discard<'a>(&'a self, partition: u32, id: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let discarded = self.broker.discard(partition, id).await;
            discarded.expect("the event is discarded")
        })
    }

    fn cleanup(&self) -> BoxFuture<'_, ()> {
        match &self.cleanup {
            Some(cleanup) => cleanup(),
            None => Box::pin(async {}),
        }
    }
}

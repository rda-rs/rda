//! What RDA 0.1.1 left in a store, read by this version.
//!
//! `fixtures/store-0.1.1.txt` holds every table of a store after [`fill`]
//! ran on that version: one line for each row, with the table, the key and
//! the value in hex. A bot that is updated finds its data in exactly these
//! bytes, and during a rolling update the old and the new version work on
//! them at the same time.
//!
//! When [`today_writes_the_same_bytes`] fails, a stored format changed.
//! Keep the code that reads the old form, give the new form its own version
//! number, and add its bytes as another fixture for that test. The fixture
//! of a released version is never edited.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::ops::Bound;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda_base::time::{Wall, secs};
use rda_base::trace::TraceContext;
use rda_rt::test::TestClock;
use rda_store::generation::GenerationStore;
use rda_store::identify::SessionStartLedger;
use rda_store::queue::{JobPriority, JobState, NewJob, Retry};
use rda_store::session::{SessionRecord, SessionStore, SnapshotStore};
use rda_store::tables::{Entries, Table, TableStore, Tables, Transaction};
use rda_store::{Expect, Kv, LeaseStore, QueueStore, StoreError};

const STORE_0_1_1: &str = include_str!("fixtures/store-0.1.1.txt");

const NOW: i64 = 1_700_000_000_000;
const TRACE: &str = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";

type Rows = BTreeMap<(&'static str, Vec<u8>), Vec<u8>>;

/// Tables in memory whose rows a test can set and read.
#[derive(Clone, Default)]
struct Raw(Arc<Mutex<Rows>>);

struct Open<'a>(&'a mut Rows);

impl Transaction for Open<'_> {
    fn get(&mut self, table: Table, key: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.0.get(&(table.name(), key.to_vec())).cloned())
    }

    fn put(&mut self, table: Table, key: &[u8], value: &[u8]) -> Result<(), StoreError> {
        self.0.insert((table.name(), key.to_vec()), value.to_vec());
        Ok(())
    }

    fn remove(&mut self, table: Table, key: &[u8]) -> Result<(), StoreError> {
        self.0.remove(&(table.name(), key.to_vec()));
        Ok(())
    }

    fn scan(
        &mut self,
        table: Table,
        start: &[u8],
        end: Option<&[u8]>,
        limit: usize,
    ) -> Result<Entries, StoreError> {
        let from = Bound::Included((table.name(), start.to_vec()));
        Ok(self
            .0
            .range((from, Bound::Unbounded))
            .take_while(|((name, key), _)| {
                *name == table.name() && end.is_none_or(|end| key.as_slice() < end)
            })
            .take(limit)
            .map(|((_, key), value)| (key.clone(), value.clone()))
            .collect())
    }
}

impl Tables for Raw {
    fn transaction<T>(
        &self,
        op: impl FnOnce(&mut dyn Transaction) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        op(&mut Open(&mut self.0.lock().unwrap()))
    }
}

impl Raw {
    /// One line for each row: the table, the key and the value in hex.
    fn text(&self) -> String {
        let mut out = String::new();
        for ((table, key), value) in self.0.lock().unwrap().iter() {
            writeln!(out, "{table} {} {}", hex(key), hex(value)).unwrap();
        }
        out
    }

    fn parse(text: &str) -> Self {
        let names = [
            Table::Meta,
            Table::Kv,
            Table::Lease,
            Table::Jobs,
            Table::Due,
            Table::Unique,
            Table::Dead,
        ]
        .map(Table::name);
        let rows = text.lines().map(|line| {
            let mut parts = line.split(' ');
            let mut part = || parts.next().unwrap();
            let table = part();
            let table = names.into_iter().find(|name| *name == table).unwrap();
            ((table, bytes(part())), bytes(part()))
        });
        Self(Arc::new(Mutex::new(rows.collect())))
    }
}

/// `-` for no bytes, so that every line has three parts.
fn hex(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "-".to_owned();
    }
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn bytes(hex: &str) -> Vec<u8> {
    let digits = hex.strip_prefix('-').unwrap_or(hex).as_bytes();
    digits
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn at(offset: i64) -> Wall {
    Wall::from_unix_millis(NOW + offset * 1000)
}

fn open(tables: &Raw, clock: &TestClock) -> TableStore<Raw> {
    TableStore::open(tables.clone(), Arc::new(clock.clone())).unwrap()
}

fn session(shard: u32, total: u32, snapshot: Option<u64>) -> SessionRecord {
    let mut record = SessionRecord::new("session-a", shard, total);
    record.session_epoch = 3;
    record.watermark_seq = 41;
    record.received_seq = 44;
    record.resume_url = "wss://resume.example".into();
    record.intents_bits = 513;
    record.token_hash = [7; 32];
    record.snapshot = snapshot;
    record.saved_at = at(-5);
    record
}

/// Uses every kind of record once.
async fn fill(store: &TableStore<Raw>) {
    let kv: Arc<dyn Kv> = Arc::new(store.clone());
    let leases: Arc<dyn LeaseStore> = Arc::new(store.clone());
    store
        .put("settings", b"de".to_vec(), None, Expect::Absent)
        .await
        .unwrap();
    store
        .put("cooldown", vec![1], Some(secs(90)), Expect::Any)
        .await
        .unwrap();
    store
        .acquire("leader", "bot-1", secs(30))
        .await
        .unwrap()
        .unwrap();
    let released = store
        .acquire("released", "bot-1", secs(30))
        .await
        .unwrap()
        .unwrap();
    leases.release(&released).await.unwrap();

    // One job that waits, one that failed once, one that runs, one that is
    // dead.
    let waits = NewJob::new(b"waits".to_vec())
        .run_at(at(3600))
        .unique("reminder-7")
        .priority(JobPriority::High)
        .trace(TraceContext::from_traceparent(TRACE));
    store.enqueue("mail", waits).await.unwrap();
    for (payload, priority) in [
        (&b"failed"[..], JobPriority::Normal),
        (&b"runs"[..], JobPriority::Low),
        (&b"dead"[..], JobPriority::Bulk),
    ] {
        let job = NewJob::new(payload.to_vec()).priority(priority);
        store.enqueue("mail", job).await.unwrap();
    }
    let claimed = store.claim("mail", "bot-1", 10, secs(60)).await.unwrap();
    assert_eq!(claimed.len(), 3);
    for job in &claimed {
        store.checkpoint(job, b"page 2".to_vec()).await.unwrap();
        match &job.payload[..] {
            b"failed" => {
                let retry = Retry::at(at(120));
                store.fail(job, retry, "no answer").await.unwrap();
            }
            b"dead" => {
                store.bury(job, "gave up", Some("refused")).await.unwrap();
            }
            _ => {}
        }
    }

    let snapshots = SnapshotStore::new(Arc::clone(&kv));
    let snapshot = snapshots.put(1, b"the cache", secs(600)).await.unwrap();
    let sessions = SessionStore::new(Arc::clone(&kv), leases);
    for (sessions, mut record) in [
        (sessions.clone(), session(1, 2, Some(snapshot))),
        (sessions.generation(1), session(0, 4, None)),
    ] {
        let lease = sessions
            .acquire(record.shard, "bot-1", secs(15))
            .await
            .unwrap()
            .unwrap();
        sessions.save(&mut record, &lease, secs(120)).await.unwrap();
    }

    let generations = GenerationStore::new(Arc::clone(&kv));
    let seen = generations.load(2).await.unwrap();
    generations.request(&seen, 4, secs(300)).await.unwrap();
    generations.mark_ready(1, 0, 1).await.unwrap();
    generations.mark_ready(1, 2, 4).await.unwrap();

    SessionStartLedger::new(kv)
        .record(990, 1000, secs(7200))
        .await
        .unwrap();
}

/// Reads everything [`fill`] wrote.
async fn check(store: &TableStore<Raw>) {
    let kv: Arc<dyn Kv> = Arc::new(store.clone());
    let leases: Arc<dyn LeaseStore> = Arc::new(store.clone());
    let settings = store.get("settings").await.unwrap().unwrap();
    assert_eq!(
        (&settings.value[..], settings.expires_at),
        (&b"de"[..], None)
    );
    let cooldown = store.get("cooldown").await.unwrap().unwrap();
    assert_eq!(cooldown.expires_at, Some(at(90)));
    // The version still guards the entry.
    let version = Expect::Version(settings.version);
    store
        .put("settings", b"en".to_vec(), None, version)
        .await
        .unwrap();

    let leader = store.current("leader").await.unwrap().unwrap();
    assert_eq!((&*leader.owner, leader.expires_at), ("bot-1", at(30)));
    assert!(
        store
            .acquire("leader", "bot-2", secs(1))
            .await
            .unwrap()
            .is_none()
    );
    store.renew(&leader, secs(30)).await.unwrap();
    assert!(store.current("released").await.unwrap().is_none());
    let next = store.acquire("released", "bot-2", secs(1)).await.unwrap();
    assert_eq!(next.unwrap().fence, 2, "fences go on");

    let jobs = store.list("mail", 10).await.unwrap();
    let find = |payload: &[u8]| {
        let job = jobs.iter().find(|job| job.payload == payload);
        job.unwrap_or_else(|| panic!("{payload:?} in {jobs:?}"))
    };
    assert_eq!(jobs.len(), 3);
    let waits = find(b"waits");
    assert_eq!(waits.state, JobState::Waiting { run_at: at(3600) });
    assert_eq!(waits.unique_key.as_deref(), Some("reminder-7"));
    assert_eq!((waits.attempt, waits.priority), (0, JobPriority::High));
    let failed = find(b"failed");
    assert_eq!(failed.state, JobState::Waiting { run_at: at(120) });
    assert_eq!((failed.attempt, failed.errors.len()), (1, 1));
    assert_eq!(&*failed.errors[0].message, "no answer");
    assert_eq!(failed.checkpoint.as_deref(), Some(&b"page 2"[..]));
    let runs = find(b"runs");
    assert!(
        matches!(&runs.state, JobState::Claimed { locked_until, .. } if *locked_until == at(60)),
        "{runs:?}"
    );
    let dead = store.dead("mail", 10).await.unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!((&*dead[0].reason, dead[0].died_at), ("gave up", at(0)));
    assert_eq!(dead[0].priority, JobPriority::Bulk);
    assert_eq!(dead[0].checkpoint.as_deref(), Some(&b"page 2"[..]));
    assert_eq!(&*dead[0].errors[0].message, "refused");

    let sessions = SessionStore::new(Arc::clone(&kv), leases);
    let saved = sessions.load(1).await.unwrap().unwrap();
    let snapshot = saved.snapshot.unwrap();
    let mut expected = session(1, 2, Some(snapshot));
    expected.fence = saved.fence;
    assert_eq!(saved, expected);
    let bytes = SnapshotStore::new(Arc::clone(&kv)).get(1, snapshot).await;
    assert_eq!(bytes.unwrap().as_deref(), Some(&b"the cache"[..]));
    let next = sessions.generation(1).load(0).await.unwrap().unwrap();
    assert_eq!((next.total, next.snapshot), (4, None));

    let generation = GenerationStore::new(Arc::clone(&kv)).load(9).await.unwrap();
    assert_eq!((generation.generation, generation.total), (0, 2));
    let next = generation.next.unwrap();
    assert_eq!((next.generation, next.total), (1, 4));
    assert_eq!((next.requested_at, next.deadline), (at(0), at(300)));
    assert_eq!(next.ready, [(0, 1), (2, 4)]);
    let starts = SessionStartLedger::new(kv).load().await.unwrap().unwrap();
    assert_eq!((starts.remaining, starts.total), (990, 1000));
    assert_eq!(starts.reset_after, Duration::from_secs(7200));
}

/// Finishes the work the old version left, on its own records.
async fn go_on(store: &TableStore<Raw>, clock: &TestClock) {
    clock.advance(secs(121)).await;
    let claimed = store.claim("mail", "bot-2", 10, secs(60)).await.unwrap();
    let mut payloads: Vec<_> = claimed.iter().map(|job| &job.payload[..]).collect();
    payloads.sort_unstable();
    assert_eq!(payloads, [&b"failed"[..], b"runs"]);
    for job in &claimed {
        assert_eq!(job.attempt, 2);
        store.complete(job).await.unwrap();
    }
    let again = NewJob::new(b"again".to_vec()).unique("reminder-7");
    let known = store.enqueue("mail", again).await.unwrap().id();
    clock.advance(secs(3600)).await;
    let due = store.claim("mail", "bot-2", 10, secs(60)).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!((due[0].id, &due[0].payload[..]), (known, &b"waits"[..]));
    assert_eq!(due[0].trace, TraceContext::from_traceparent(TRACE));
    let dead = store.dead("mail", 10).await.unwrap()[0].id;
    let now = store.now().await.unwrap();
    assert!(store.retry_dead("mail", dead, now).await.unwrap().is_some());
}

#[tokio::test(start_paused = true)]
async fn a_store_of_0_1_1_is_read() {
    let clock = TestClock::new(at(0));
    let store = open(&Raw::parse(STORE_0_1_1), &clock);
    check(&store).await;
    go_on(&store, &clock).await;
}

#[tokio::test(start_paused = true)]
async fn today_writes_the_same_bytes() {
    let tables = Raw::default();
    fill(&open(&tables, &TestClock::new(at(0)))).await;
    let today = tables.text();
    for (old, new) in STORE_0_1_1.lines().zip(today.lines()) {
        assert_eq!(old, new, "the left line is what RDA 0.1.1 wrote");
    }
    assert_eq!(STORE_0_1_1.lines().count(), today.lines().count());
}

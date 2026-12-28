//! `TableStore` on a small copy-on-write backend against the conformance
//! suite.

use std::collections::BTreeMap;
use std::ops::Bound;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rda_base::time::Wall;
use rda_rt::test::TestClock;
use rda_store::queue::{Enqueued, NewJob, QueueStore};
use rda_store::tables::{Entries, Table, TableStore, Tables, Transaction};
use rda_store::{Expect, Kv, StoreError, StoreErrorKind, conformance};

/// Every table in one map keyed by `(table name, key)`. A transaction works
/// on a copy that replaces the map only when it succeeds, so a failed
/// operation leaves nothing behind.
#[derive(Default)]
struct CopyOnWrite(Mutex<Map>);

/// Values by table name and key.
type Map = BTreeMap<(&'static str, Vec<u8>), Vec<u8>>;

struct Draft<'a>(&'a mut Map);

impl Transaction for Draft<'_> {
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
        let name = table.name();
        let upper = match end {
            Some(end) => Bound::Excluded((name, end.to_vec())),
            None => Bound::Unbounded,
        };
        Ok(self
            .0
            .range((Bound::Included((name, start.to_vec())), upper))
            .take_while(|((table, _), _)| *table == name)
            .take(limit)
            .map(|((_, key), value)| (key.clone(), value.clone()))
            .collect())
    }
}

impl Tables for CopyOnWrite {
    fn transaction<T>(
        &self,
        op: impl FnOnce(&mut dyn Transaction) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let mut data = self.0.lock().unwrap();
        let mut copy = data.clone();
        let result = op(&mut Draft(&mut copy))?;
        *data = copy;
        Ok(result)
    }
}

/// Counts the transactions on a backend.
#[derive(Default)]
struct Counted {
    tables: CopyOnWrite,
    transactions: AtomicUsize,
}

impl Tables for Counted {
    fn transaction<T>(
        &self,
        op: impl FnOnce(&mut dyn Transaction) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        self.transactions.fetch_add(1, Ordering::Relaxed);
        self.tables.transaction(op)
    }
}

fn store() -> (TableStore<CopyOnWrite>, TestClock) {
    let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
    let store = TableStore::open(CopyOnWrite::default(), Arc::new(clock.clone())).unwrap();
    (store, clock)
}

#[tokio::test(start_paused = true)]
async fn passes_the_conformance_suite() {
    let (store, clock) = store();
    conformance::all(&store, |by| {
        let clock = clock.clone();
        async move { clock.advance(by).await }
    })
    .await;
    conformance::dead_checkpoints(&store).await;
}

#[tokio::test(start_paused = true)]
async fn a_job_is_replaced_in_one_transaction() {
    let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
    let store = TableStore::open(Counted::default(), Arc::new(clock)).unwrap();
    let job = |payload: u8| NewJob::new(vec![payload]).unique("k");
    let old = store.enqueue("q", job(1)).await.unwrap().id();
    let transactions = || store.tables().transactions.load(Ordering::Relaxed);
    let before = transactions();
    let replaced = store.replace("q", job(2)).await.unwrap();
    assert!(matches!(replaced, Enqueued::Replaced { old: gone, .. } if gone == old));
    assert_eq!(
        transactions(),
        before + 1,
        "a crash must not leave the queue without either job"
    );
    assert_eq!(
        store.find_unique("q", "k").await.unwrap(),
        Some(replaced.id())
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_operation_keeps_nothing() {
    let (store, _clock) = store();
    store.put("k", vec![1], None, Expect::Absent).await.unwrap();
    let error = store
        .put("k", vec![2], None, Expect::Absent)
        .await
        .unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Conflict);
    assert_eq!(store.get("k").await.unwrap().unwrap().value, [1]);
}

#[tokio::test(start_paused = true)]
async fn reopening_keeps_the_data_and_checks_the_format() {
    let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
    let first = TableStore::open(CopyOnWrite::default(), Arc::new(clock.clone())).unwrap();
    first.put("k", vec![7], None, Expect::Any).await.unwrap();
    let data = std::mem::take(&mut *first.tables().0.lock().unwrap());
    let backend = CopyOnWrite(Mutex::new(data));
    let second = TableStore::open(backend, Arc::new(clock.clone())).unwrap();
    assert_eq!(second.get("k").await.unwrap().unwrap().value, [7]);

    let mut damaged = BTreeMap::new();
    damaged.insert(("meta", b"format".to_vec()), 99u64.to_be_bytes().to_vec());
    let error = TableStore::open(CopyOnWrite(Mutex::new(damaged)), Arc::new(clock)).unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Corrupt);
}

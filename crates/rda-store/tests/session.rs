//! Session records and snapshots: fenced writes, expiry and chunking.

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Wall, secs};
use rda_rt::test::TestClock;
use rda_store::session::{SNAPSHOT_CHUNK_BYTES, SessionRecord, SessionStore, SnapshotStore};
use rda_store::{Memory, StoreErrorKind};

const LEASE: Duration = Duration::from_secs(15);
const KEEP: Duration = Duration::from_secs(600);

fn setup() -> (SessionStore, SnapshotStore, TestClock) {
    let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
    let memory = Arc::new(Memory::new(Arc::new(clock.clone())));
    (
        SessionStore::new(memory.clone(), memory.clone()),
        SnapshotStore::new(memory),
        clock,
    )
}

fn record(shard: u32) -> SessionRecord {
    let mut record = SessionRecord::new("session-a", shard, 2);
    record.session_epoch = 3;
    record.watermark_seq = 41;
    record.received_seq = 44;
    record.resume_url = "wss://resume.example".into();
    record.intents_bits = 513;
    record.token_hash = [7; 32];
    record.snapshot = Some(99);
    record.saved_at = Wall::from_unix_millis(1_700_000_000_000);
    record
}

#[tokio::test(start_paused = true)]
async fn a_saved_record_reads_back_with_its_fence() {
    let (sessions, _, _) = setup();
    let lease = sessions.acquire(1, "a", LEASE).await.unwrap().unwrap();
    let mut saved = record(1);
    sessions.save(&mut saved, &lease, KEEP).await.unwrap();
    assert_eq!(saved.fence, lease.fence);
    assert_eq!(sessions.load(1).await.unwrap(), Some(saved));
    assert_eq!(sessions.load(0).await.unwrap(), None);
    assert!(sessions.delete(1, &lease).await.unwrap());
    assert_eq!(sessions.load(1).await.unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn an_owner_that_lost_its_lease_cannot_write() {
    let (sessions, _, clock) = setup();
    let old = sessions.acquire(0, "old", LEASE).await.unwrap().unwrap();
    assert!(
        sessions.acquire(0, "new", LEASE).await.unwrap().is_none(),
        "held"
    );
    clock.advance(LEASE).await;
    let new = sessions.acquire(0, "new", LEASE).await.unwrap().unwrap();
    assert!(new.fence > old.fence);
    let error = sessions.save(&mut record(0), &old, KEEP).await.unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Conflict);
    sessions.save(&mut record(0), &new, KEEP).await.unwrap();
    assert_eq!(
        sessions.delete(0, &old).await.unwrap_err().kind(),
        StoreErrorKind::Conflict
    );
    // A lease of another shard does not fence this one.
    let other = sessions.acquire(1, "new", LEASE).await.unwrap().unwrap();
    assert_eq!(
        sessions
            .save(&mut record(0), &other, KEEP)
            .await
            .unwrap_err()
            .kind(),
        StoreErrorKind::Conflict
    );
}

#[tokio::test(start_paused = true)]
async fn records_expire() {
    let (sessions, _, clock) = setup();
    let lease = sessions.acquire(0, "a", LEASE).await.unwrap().unwrap();
    sessions
        .save(&mut record(0), &lease, secs(60))
        .await
        .unwrap();
    clock.advance(secs(60)).await;
    assert_eq!(sessions.load(0).await.unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn snapshots_are_chunked_and_deleted() {
    let (_, snapshots, clock) = setup();
    let bytes: Vec<u8> = (0..SNAPSHOT_CHUNK_BYTES * 2 + 10)
        .map(|i| (i % 251) as u8)
        .collect();
    let first = snapshots.put(0, &bytes, KEEP).await.unwrap();
    let second = snapshots.put(0, b"small", KEEP).await.unwrap();
    assert_ne!(first, second, "IDs are unique even within a millisecond");
    assert_eq!(snapshots.get(0, first).await.unwrap(), Some(bytes));
    assert_eq!(
        snapshots.get(0, second).await.unwrap().as_deref(),
        Some(&b"small"[..])
    );
    assert_eq!(snapshots.get(1, first).await.unwrap(), None);
    snapshots.delete(0, first).await.unwrap();
    assert_eq!(snapshots.get(0, first).await.unwrap(), None);
    clock.advance(KEEP).await;
    assert_eq!(snapshots.get(0, second).await.unwrap(), None, "expired");
}

#[tokio::test(start_paused = true)]
async fn a_damaged_manifest_length_is_refused_without_allocating_it() {
    use rda_store::kv::{Expect, Kv};

    let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
    let memory = Arc::new(Memory::new(Arc::new(clock.clone())));
    let snapshots = SnapshotStore::new(memory.clone());
    let id = snapshots.put(0, b"small", KEEP).await.unwrap();
    let key = format!("rda:snapshot:0:{id}");
    let mut manifest = memory.get(&key).await.unwrap().unwrap().value;
    // The length is the manifest's last field.
    let at = manifest.len() - 8;
    manifest[at..].copy_from_slice(&[0x7f, 0, 0, 0, 0, 0, 0, 0x7f]);
    memory
        .put(&key, manifest, Some(KEEP), Expect::Any)
        .await
        .unwrap();
    let error = snapshots.get(0, id).await.unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Corrupt);
}

#[tokio::test(start_paused = true)]
async fn a_record_of_an_older_format_reads_as_none_and_can_be_overwritten() {
    use rda_store::kv::{Expect, Kv};

    let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
    let memory = Arc::new(Memory::new(Arc::new(clock.clone())));
    let sessions = SessionStore::new(memory.clone(), memory.clone());
    // Format version 1 (an older token fingerprint), then anything.
    let mut old = 1u32.to_be_bytes().to_vec();
    old.extend_from_slice(b"an older record");
    memory
        .put("rda:session:0", old, Some(KEEP), Expect::Any)
        .await
        .unwrap();
    assert_eq!(sessions.load(0).await.unwrap(), None, "not an error");
    let lease = sessions.acquire(0, "a", LEASE).await.unwrap().unwrap();
    let mut saved = record(0);
    sessions.save(&mut saved, &lease, KEEP).await.unwrap();
    assert_eq!(sessions.load(0).await.unwrap(), Some(saved));

    // A newer format than this version reads is still refused as corrupt.
    let mut newer = u32::MAX.to_be_bytes().to_vec();
    newer.extend_from_slice(b"from the future");
    memory
        .put("rda:session:1", newer, Some(KEEP), Expect::Any)
        .await
        .unwrap();
    assert_eq!(
        sessions.load(1).await.unwrap_err().kind(),
        StoreErrorKind::Corrupt
    );
}

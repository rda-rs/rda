//! The shard generation record: requests, ready reports, cut-over and
//! deadlines; sessions scoped per generation.

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Wall;
use rda_rt::test::TestClock;
use rda_store::Memory;
use rda_store::generation::{GenerationRecord, GenerationStore};
use rda_store::session::{SessionRecord, SessionStore};

const LEAD: Duration = Duration::from_secs(300);

fn setup() -> (GenerationStore, Arc<Memory>, TestClock) {
    let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
    let memory = Arc::new(Memory::new(Arc::new(clock.clone())));
    (GenerationStore::new(memory.clone()), memory, clock)
}

#[tokio::test(start_paused = true)]
async fn an_absent_record_is_generation_zero_and_is_not_written() {
    let (generations, _, _) = setup();
    assert_eq!(
        generations.load(8).await.unwrap(),
        GenerationRecord::new(0, 8)
    );
    assert_eq!(generations.load(4).await.unwrap().total, 4);
    // Nothing is prepared, so a ready report changes nothing.
    assert!(!generations.mark_ready(1, 0, 8).await.unwrap().changed);
}

#[tokio::test(start_paused = true)]
async fn only_the_first_of_two_requests_wins_and_both_see_its_generation() {
    let (generations, _, _) = setup();
    let seen = generations.load(8).await.unwrap();
    let first = generations.request(&seen, 16, LEAD).await.unwrap();
    let second = generations.request(&seen, 24, LEAD).await.unwrap();
    assert!(first.changed);
    assert!(!second.changed, "a preparation is under way");
    let next = second.record.next.expect("prepared");
    assert_eq!((next.generation, next.total), (1, 16));
    assert_eq!(second.record.generation, 0);
    assert_eq!(next.deadline, next.requested_at.saturating_add(LEAD));
}

#[tokio::test(start_paused = true)]
async fn shards_with_another_count_are_not_ready() {
    let (generations, _, _) = setup();
    let seen = generations.load(4).await.unwrap();
    generations.request(&seen, 8, LEAD).await.unwrap();
    generations.abort(1).await.unwrap();
    generations.request(&seen, 16, LEAD).await.unwrap();
    // Connected before the generation was given up.
    let late = generations.mark_ready_of(1, 8, 0, 8).await.unwrap();
    assert!(!late.changed);
    assert!(late.record.next.unwrap().ready.is_empty());
    let done = generations.mark_ready_of(1, 16, 0, 16).await.unwrap();
    assert_eq!(done.record, GenerationRecord::new(1, 16));
}

#[tokio::test(start_paused = true)]
async fn the_last_ready_report_cuts_over() {
    let (generations, _, _) = setup();
    let seen = generations.load(4).await.unwrap();
    generations.request(&seen, 8, LEAD).await.unwrap();
    let half = generations.mark_ready(1, 4, 8).await.unwrap();
    assert!(half.changed);
    let next = half.record.next.as_ref().unwrap();
    assert_eq!((next.ready.clone(), next.ready_shards()), (vec![(4, 8)], 4));
    assert!(
        !generations.mark_ready(1, 4, 8).await.unwrap().changed,
        "reported twice"
    );
    assert!(
        !generations.mark_ready(2, 0, 4).await.unwrap().changed,
        "not prepared"
    );
    let done = generations.mark_ready(1, 0, 4).await.unwrap();
    assert_eq!(done.record, GenerationRecord::new(1, 8));
    assert_eq!(
        generations.load(4).await.unwrap(),
        GenerationRecord::new(1, 8)
    );
    // A process that still acts on generation 0 cannot ask again.
    assert!(!generations.request(&seen, 16, LEAD).await.unwrap().changed);
    let now = generations.load(4).await.unwrap();
    let again = generations.request(&now, 16, LEAD).await.unwrap();
    assert_eq!(again.record.next.unwrap().generation, 2);
}

#[tokio::test(start_paused = true)]
async fn a_preparation_is_aborted_only_after_its_deadline_unless_forced() {
    let (generations, _, clock) = setup();
    let seen = generations.load(4).await.unwrap();
    generations.request(&seen, 8, LEAD).await.unwrap();
    generations.mark_ready(1, 0, 4).await.unwrap();
    assert!(!generations.abort_expired(1).await.unwrap().changed);
    clock.advance(LEAD).await;
    assert!(
        !generations.abort_expired(2).await.unwrap().changed,
        "other"
    );
    let aborted = generations.abort_expired(1).await.unwrap();
    assert!(aborted.changed);
    assert_eq!(aborted.record, GenerationRecord::new(0, 4));
    // Asked again, and given up at once (Discord wants still more shards).
    generations.request(&seen, 12, LEAD).await.unwrap();
    let forced = generations.abort(1).await.unwrap();
    assert_eq!(forced.record, GenerationRecord::new(0, 4));
    assert!(forced.changed);
}

#[tokio::test(start_paused = true)]
async fn concurrent_ready_reports_all_count() {
    let (generations, _, _) = setup();
    let seen = generations.load(1).await.unwrap();
    generations.request(&seen, 64, LEAD).await.unwrap();
    let tasks: Vec<_> = (0..8)
        .map(|slice| {
            let generations = generations.clone();
            tokio::spawn(async move { generations.mark_ready(1, slice * 8, slice * 8 + 8).await })
        })
        .collect();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert_eq!(
        generations.load(1).await.unwrap(),
        GenerationRecord::new(1, 64)
    );
}

#[tokio::test(start_paused = true)]
async fn sessions_of_two_generations_do_not_meet() {
    let (_, memory, _) = setup();
    let ttl = Duration::from_secs(15);
    let old = SessionStore::new(memory.clone(), memory.clone());
    let new = old.clone().generation(2);
    assert_eq!(new.shard_generation(), 2);
    assert_eq!(old.shard_lease_key(3), SessionStore::lease_key(3));
    assert_eq!(new.shard_lease_key(3), "rda:session-lease:g2:3");
    let old_lease = old.acquire(0, "a", ttl).await.unwrap().unwrap();
    let new_lease = new.acquire(0, "b", ttl).await.unwrap().unwrap();
    let mut record = SessionRecord::new("old-session", 0, 4);
    old.save(&mut record, &old_lease, ttl).await.unwrap();
    assert_eq!(new.load(0).await.unwrap(), None);
    // A lease of one generation does not fence a write of another.
    let mut record = SessionRecord::new("new-session", 0, 8);
    assert!(old.save(&mut record, &new_lease, ttl).await.is_err());
    new.save(&mut record, &new_lease, ttl).await.unwrap();
    assert_eq!(
        &*new.load(0).await.unwrap().unwrap().session_id,
        "new-session"
    );
    assert_eq!(
        &*old.load(0).await.unwrap().unwrap().session_id,
        "old-session"
    );
}

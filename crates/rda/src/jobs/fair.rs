//! The ready buffer of a worker: claimed jobs waiting to start, handed out
//! fairly across partitions.
//!
//! Jobs are grouped by their [partition](super::Schedule::partition).
//! [`Ready::next`] takes the highest effective priority among the oldest
//! jobs of the partitions, and among the partitions whose oldest job has
//! that priority, the one whose turn it is: deficit round robin where
//! every job costs one quantum, which is plain round robin. Within a
//! partition, jobs go in the store's claim order (priority with aging,
//! then due time, then ID).

use std::collections::{HashMap, VecDeque};

use rda_base::time::{Mono, Wall};
use rda_store::queue::{ClaimedJob, JobId, JobPriority};

use super::envelope;

/// A claimed job waiting to start.
#[derive(Debug)]
pub(super) struct Waiting {
    pub(super) claim: ClaimedJob,
    /// When the request of the last successful claim or renewal was sent.
    pub(super) renewed: Mono,
}

impl Waiting {
    /// The job's place in the store's claim order: its due time plus the
    /// aging of its priority level, then its ID.
    fn rank(&self) -> (Wall, JobId) {
        let aging = JobPriority::AGING.saturating_mul(u32::from(self.claim.priority.level()));
        (self.claim.due_at.saturating_add(aging), self.claim.id)
    }

    /// The job's priority level at `now`, raised one level for every
    /// [`JobPriority::AGING`] it is overdue.
    fn level(&self, now: Wall) -> u8 {
        let overdue = now
            .checked_duration_since(self.claim.due_at)
            .unwrap_or_default();
        let raised = overdue.as_secs() / JobPriority::AGING.as_secs();
        let raised = u8::try_from(raised).unwrap_or(u8::MAX);
        self.claim.priority.level().saturating_sub(raised)
    }
}

/// Claimed jobs waiting to start, by partition.
#[derive(Debug, Default)]
pub(super) struct Ready {
    /// The waiting jobs of each partition (`None`: jobs without one), in
    /// claim order. A partition is here only while it has jobs.
    partitions: HashMap<Option<u64>, VecDeque<Waiting>>,
    /// The partitions with waiting jobs, the next turn first.
    turns: VecDeque<Option<u64>>,
    len: usize,
}

impl Ready {
    /// How many jobs wait.
    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// Whether no job waits.
    pub(super) fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Adds a claimed job. A job that already waits (its claim lapsed and
    /// the store handed it out again) takes the new claim.
    pub(super) fn push(&mut self, claim: ClaimedJob, renewed: Mono) {
        self.remove(claim.id);
        let partition = envelope::partition(&claim.payload);
        let waiting = Waiting { claim, renewed };
        let jobs = self.partitions.entry(partition).or_insert_with(|| {
            self.turns.push_back(partition);
            VecDeque::new()
        });
        let rank = waiting.rank();
        let at = jobs.partition_point(|job| job.rank() <= rank);
        jobs.insert(at, waiting);
        self.len += 1;
    }

    /// Takes the job to start next at `now` (store time), fairly across
    /// partitions; `None` when none waits.
    pub(super) fn next(&mut self, now: Wall) -> Option<Waiting> {
        let best = self
            .partitions
            .values()
            .filter_map(|jobs| jobs.front().map(|job| job.level(now)))
            .min()?;
        let turn = self.turns.iter().position(|partition| {
            self.partitions[partition]
                .front()
                .is_some_and(|job| job.level(now) == best)
        })?;
        let partition = self.turns.remove(turn)?;
        let jobs = self.partitions.get_mut(&partition)?;
        let job = jobs.pop_front()?;
        if jobs.is_empty() {
            self.partitions.remove(&partition);
        } else {
            self.turns.push_back(partition);
        }
        self.len -= 1;
        Some(job)
    }

    /// Takes job `id` out, if it waits.
    pub(super) fn remove(&mut self, id: JobId) -> Option<Waiting> {
        let (&partition, jobs) = self
            .partitions
            .iter_mut()
            .find(|(_, jobs)| jobs.iter().any(|job| job.claim.id == id))?;
        let at = jobs.iter().position(|job| job.claim.id == id)?;
        let job = jobs.remove(at)?;
        if jobs.is_empty() {
            self.partitions.remove(&partition);
            self.turns.retain(|turn| *turn != partition);
        }
        self.len -= 1;
        Some(job)
    }

    /// The waiting jobs, in no particular order.
    pub(super) fn iter_mut(&mut self) -> impl Iterator<Item = &mut Waiting> {
        self.partitions.values_mut().flatten()
    }

    /// When the longest-waiting job became due.
    pub(super) fn oldest_due(&self) -> Option<Wall> {
        self.partitions
            .values()
            .flatten()
            .map(|job| job.claim.due_at)
            .min()
    }

    /// Takes every waiting job out.
    pub(super) fn take_all(&mut self) -> Vec<Waiting> {
        self.turns.clear();
        self.len = 0;
        self.partitions.drain().flat_map(|(_, jobs)| jobs).collect()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    const START: i64 = 1_800_000_000_000;

    fn job(id: u64, partition: Option<u64>, priority: JobPriority, due: i64) -> ClaimedJob {
        let payload = envelope::encode("probe", 1, partition, b"0");
        ClaimedJob::new(
            JobId(id),
            "default",
            payload,
            1,
            Wall::from_unix_millis(START + due + 30_000),
            Wall::from_unix_millis(START + due),
        )
        .priority(priority)
    }

    fn partition_of(waiting: &Waiting) -> Option<u64> {
        envelope::partition(&waiting.claim.payload)
    }

    fn now() -> Wall {
        Wall::from_unix_millis(START + 1_000)
    }

    #[test]
    fn partitions_take_turns() {
        let mut ready = Ready::default();
        // One heavy partition claimed first, then three light ones.
        for id in 0..20 {
            ready.push(job(id, Some(1), JobPriority::Normal, 0), Mono::ZERO);
        }
        for (id, partition) in (20..26).zip([2, 3, 4, 2, 3, 4]) {
            ready.push(job(id, Some(partition), JobPriority::Normal, 0), Mono::ZERO);
        }
        ready.push(job(26, None, JobPriority::Normal, 0), Mono::ZERO);
        assert_eq!(ready.len(), 27);
        let order: Vec<_> = std::iter::from_fn(|| ready.next(now()))
            .map(|waiting| partition_of(&waiting))
            .collect();
        assert_eq!(
            &order[..10],
            [
                Some(1),
                Some(2),
                Some(3),
                Some(4),
                None,
                Some(1),
                Some(2),
                Some(3),
                Some(4),
                Some(1)
            ]
        );
        assert!(order[10..].iter().all(|partition| *partition == Some(1)));
        assert!(ready.is_empty());
    }

    #[test]
    fn within_a_partition_jobs_keep_the_claim_order() {
        let mut ready = Ready::default();
        ready.push(job(3, Some(1), JobPriority::Normal, 300), Mono::ZERO);
        ready.push(job(1, Some(1), JobPriority::Normal, 100), Mono::ZERO);
        ready.push(job(2, Some(1), JobPriority::Normal, 100), Mono::ZERO);
        let ids: Vec<_> = std::iter::from_fn(|| ready.next(now()))
            .map(|waiting| waiting.claim.id.0)
            .collect();
        assert_eq!(ids, [1, 2, 3]);
    }

    #[test]
    fn higher_effective_priorities_go_first() {
        let mut ready = Ready::default();
        ready.push(job(1, Some(1), JobPriority::Low, 0), Mono::ZERO);
        ready.push(job(2, Some(2), JobPriority::High, 0), Mono::ZERO);
        ready.push(job(3, Some(3), JobPriority::Normal, 0), Mono::ZERO);
        let ids: Vec<_> = std::iter::from_fn(|| ready.next(now()))
            .map(|waiting| waiting.claim.id.0)
            .collect();
        assert_eq!(ids, [2, 3, 1]);
        // Overdue for two agings, a low job counts as high and goes before
        // a normal job that has just become due, whose turn it would be.
        let later = now().saturating_add(JobPriority::AGING * 2);
        ready.push(
            job(5, Some(2), JobPriority::Normal, 1_200_000 + 500),
            Mono::ZERO,
        );
        ready.push(job(4, Some(1), JobPriority::Low, 0), Mono::ZERO);
        assert_eq!(ready.next(later).map(|waiting| waiting.claim.id.0), Some(4));
        assert_eq!(ready.next(later).map(|waiting| waiting.claim.id.0), Some(5));
    }

    #[test]
    fn a_job_claimed_again_replaces_its_waiting_claim() {
        let mut ready = Ready::default();
        ready.push(job(1, Some(1), JobPriority::Normal, 0), Mono::ZERO);
        ready.push(job(2, Some(2), JobPriority::Normal, 0), Mono::ZERO);
        let mut again = job(1, Some(1), JobPriority::Normal, 0);
        again.claim = 7;
        ready.push(again, Mono::ZERO.saturating_add(Duration::from_secs(1)));
        assert_eq!(ready.len(), 2);
        assert_eq!(ready.oldest_due(), Some(Wall::from_unix_millis(START)));
        assert!(ready.remove(JobId(2)).is_some());
        assert!(ready.remove(JobId(2)).is_none());
        let waiting = ready.next(now()).unwrap();
        assert_eq!((waiting.claim.id, waiting.claim.claim), (JobId(1), 7));
        assert!(ready.next(now()).is_none());
        ready.push(job(3, None, JobPriority::Normal, 0), Mono::ZERO);
        assert_eq!(ready.take_all().len(), 1);
        assert!(ready.is_empty() && ready.oldest_due().is_none());
    }
}

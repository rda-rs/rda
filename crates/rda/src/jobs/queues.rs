//! Named queues and shard queues: which store queue a job is saved in,
//! and the management calls that look at all of them.

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::sync::atomic::Ordering;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_model::id::GuildId;
use rda_store::queue::JobId;
use rda_store::{Expect, StoreError};

use super::{Jobs, QUEUE};

/// The queue of a job type that names none
/// ([`JobOptions::queue`](super::JobOptions::queue)).
pub const DEFAULT_QUEUE: &str = "default";

/// The store key of the highest number of shards the queues were used with;
/// see [`Jobs::recall_shard_parts`].
const SHARD_PARTS: &str = "rda:jobs:shards";

/// The store key of the names of the queues the bot ever used, one per
/// line; see [`Jobs::recall_queues`].
const QUEUES: &str = "rda:jobs:queues";

/// How long a job must have been due in a queue that no registered job names
/// before it counts as left behind.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
const UNATTENDED: Duration = Duration::from_secs(60);

/// What a queue that no registered job names holds.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(feature = "gateway"), allow(dead_code))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Leftover {
    /// Nothing.
    Empty,
    /// Jobs, but none that is late: they are scheduled for later, or another
    /// process works on them.
    Attended,
    /// Jobs nobody works on: how many, and whether some are of a type that
    /// is registered here.
    Unattended { jobs: u64, known: bool },
}

/// The store queue of the job queue `queue`, or of its part for `shard`.
pub(crate) fn store_queue(queue: &str, shard: Option<u32>) -> String {
    let base = if queue == DEFAULT_QUEUE {
        QUEUE.to_owned()
    } else {
        format!("{QUEUE}:{queue}")
    };
    match shard {
        Some(shard) => format!("{base}@shard:{shard}"),
        None => base,
    }
}

/// The job queue whose store queue (or shard part) is `store_queue`: the
/// inverse of [`store_queue`], for metric labels.
pub(crate) fn job_queue(store_queue: &str) -> &str {
    let base = match store_queue.rsplit_once("@shard:") {
        Some((base, shard)) if shard.parse::<u32>().is_ok() => base,
        _ => store_queue,
    };
    match base.strip_prefix(QUEUE) {
        Some("") | None => DEFAULT_QUEUE,
        Some(rest) => rest.strip_prefix(':').unwrap_or(rest),
    }
}

impl Jobs {
    /// The queues of the registered job types, [`DEFAULT_QUEUE`] first
    /// (always there), the others by name. The client runs a
    /// [`Worker`](super::Worker) for each.
    pub fn queue_names(&self) -> Vec<&'static str> {
        let named: BTreeSet<&'static str> = self
            .registry
            .values()
            .map(|handler| handler.options().queue)
            .filter(|queue| *queue != DEFAULT_QUEUE)
            .collect();
        std::iter::once(DEFAULT_QUEUE).chain(named).collect()
    }

    /// Whether jobs can be routed to the process that runs a shard; see
    /// [`shard_affine`](Self::shard_affine).
    pub fn is_shard_affine(&self) -> bool {
        self.settings.shard_affine
    }

    /// The number of shards of the bot, once the client knows it; 0 before.
    pub fn shard_total(&self) -> u32 {
        self.shared.shard_total.load(Ordering::Relaxed)
    }

    /// Tells shard routing how many shards the bot has (the client does).
    pub(crate) fn set_shard_total(&self, total: u32) {
        self.shared.shard_total.store(total, Ordering::Relaxed);
    }

    /// The shard of `guild`, when jobs are shard-affine and the number of
    /// shards is known.
    pub(crate) fn shard_of(&self, guild: GuildId) -> Option<u32> {
        if !self.is_shard_affine() {
            return None;
        }
        let total = NonZeroU32::new(self.shard_total())?;
        Some(guild.shard_id(total))
    }

    /// How many shard parts the queues may have jobs in: the number of
    /// shards, or the highest number the bot was ever run with when that
    /// is higher and [known](Self::recall_shard_parts).
    pub(crate) fn shard_parts(&self) -> u32 {
        let highest = self.shared.shard_parts.load(Ordering::Relaxed);
        self.shard_total().max(highest)
    }

    /// Reads from the store the highest number of shards the bot was ever
    /// run with, and raises it to the current one. A bot started with fewer
    /// shards than before would otherwise leave the jobs in the parts of
    /// its former shards waiting for ever, unseen.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub(crate) async fn recall_shard_parts(&self) -> Result<(), StoreError> {
        let kv = self.shared.store.kv();
        loop {
            let total = self.shard_total();
            let stored = kv.get(SHARD_PARTS).await?;
            let highest = stored
                .as_ref()
                .and_then(|entry| std::str::from_utf8(&entry.value).ok()?.parse::<u32>().ok())
                .unwrap_or(0);
            self.shared
                .shard_parts
                .fetch_max(highest, Ordering::Relaxed);
            if highest >= total {
                return Ok(());
            }
            let expect = stored.map_or(Expect::Absent, |entry| Expect::Version(entry.version));
            match kv
                .put(SHARD_PARTS, total.to_string().into_bytes(), None, expect)
                .await
            {
                Ok(_) => return Ok(()),
                // Another process was first; compare with its number.
                Err(error) if error.is_conflict() => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Reads from the store the names of the queues the bot ever used and,
    /// with `save`, adds those of the registered jobs. A job that moved to
    /// another queue, or was removed, would otherwise leave what is saved
    /// in its old queue waiting for ever, unseen.
    ///
    /// Also reads the highest number of shards, when the jobs are not
    /// shard-affine (any more): the shard parts may still hold jobs.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub(crate) async fn recall_queues(&self, save: bool) -> Result<(), StoreError> {
        let kv = self.shared.store.kv();
        if !self.is_shard_affine() {
            let highest = kv
                .get(SHARD_PARTS)
                .await?
                .and_then(|entry| std::str::from_utf8(&entry.value).ok()?.parse::<u32>().ok())
                .unwrap_or(0);
            self.shared
                .shard_parts
                .fetch_max(highest, Ordering::Relaxed);
        }
        loop {
            let stored = kv.get(QUEUES).await?;
            let mut names: BTreeSet<String> = stored
                .as_ref()
                .and_then(|entry| std::str::from_utf8(&entry.value).ok())
                .into_iter()
                .flat_map(str::lines)
                .filter(|name| super::valid_name(name))
                .map(str::to_owned)
                .collect();
            self.saved_queues().extend(names.iter().cloned());
            let known = names.len();
            names.extend(self.queue_names().into_iter().map(str::to_owned));
            if !save || names.len() == known {
                return Ok(());
            }
            let expect = stored.map_or(Expect::Absent, |entry| Expect::Version(entry.version));
            let text = names.into_iter().collect::<Vec<_>>().join("\n");
            match kv.put(QUEUES, text.into_bytes(), None, expect).await {
                Ok(_) => return Ok(()),
                // Another process was first; add to its names.
                Err(error) if error.is_conflict() => {}
                Err(error) => return Err(error),
            }
        }
    }

    fn saved_queues(&self) -> std::sync::MutexGuard<'_, BTreeSet<String>> {
        self.shared
            .saved_queues
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The queues that no registered job names any more but may still hold
    /// jobs, as far as [known](Self::recall_queues).
    pub(crate) fn retired_queues(&self) -> Vec<String> {
        let names = self.queue_names();
        self.saved_queues()
            .iter()
            .filter(|name| !names.contains(&name.as_str()))
            .cloned()
            .collect()
    }

    /// The queues and shard parts that no worker of a client runs by itself:
    /// the [retired queues](Self::retired_queues) with their parts, and the
    /// parts of the others when the jobs are not shard-affine any more.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn abandoned(&self) -> Vec<(String, Option<u32>)> {
        let mut out = Vec::new();
        for name in self.retired_queues() {
            out.push((name.clone(), None));
            out.extend((0..self.used_parts()).map(|part| (name.clone(), Some(part))));
        }
        if !self.is_shard_affine() {
            for name in self.queue_names() {
                out.extend((0..self.used_parts()).map(|part| (name.to_owned(), Some(part))));
            }
        }
        out
    }

    /// The worker of a queue or part of [`abandoned`](Self::abandoned).
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn abandoned_worker(
        &self,
        queue: &str,
        part: Option<u32>,
        http: &rda_http::client::Http,
    ) -> super::Worker {
        let worker = self.worker(http.clone()).queue(queue);
        let worker = match part {
            Some(part) => worker.shard(part),
            None => worker,
        };
        self.configured(queue, worker)
    }

    /// Looks at `queue`, or at its part, for jobs that nobody works on.
    ///
    /// The names of queues are shared by all processes of the store, so
    /// another process may well have jobs for this one; only jobs that have
    /// been due for [`UNATTENDED`] are taken as left behind.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) async fn leftover(
        &self,
        queue: &str,
        part: Option<u32>,
    ) -> Result<Leftover, StoreError> {
        let name = store_queue(queue, part);
        let store = self.shared.store.queues();
        let now = self.store_now();
        let stats = store.stats(&name, now).await?;
        let jobs = stats.scheduled + stats.due + stats.running;
        if jobs == 0 {
            return Ok(Leftover::Empty);
        }
        let overdue = stats
            .oldest_due
            .and_then(|due| now.checked_duration_since(due))
            .is_some_and(|late| late >= UNATTENDED);
        if !overdue {
            return Ok(Leftover::Attended);
        }
        let first = store.list(&name, 50).await?;
        let known = first.is_empty()
            || first.into_iter().any(|mut job| {
                super::envelope::decode(&mut job.payload)
                    .is_some_and(|(name, _, _)| self.lookup(&name).is_some())
            });
        Ok(Leftover::Unattended { jobs, known })
    }

    /// How many shard parts may hold jobs: those of the shards when jobs are
    /// shard-affine, else those of a time when they were.
    fn used_parts(&self) -> u32 {
        if self.is_shard_affine() {
            self.shard_parts()
        } else {
            self.shared.shard_parts.load(Ordering::Relaxed)
        }
    }

    /// `worker` of the queue `queue` as the client runs it
    /// ([`configure_workers`](Self::configure_workers)).
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    fn configured(&self, queue: &str, worker: super::Worker) -> super::Worker {
        match &self.settings.configure {
            Some(configure) => configure(queue, worker),
            None => worker,
        }
    }

    /// The workers of the queues themselves that the client runs, one per
    /// queue.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn queue_workers(&self, http: &rda_http::client::Http) -> Vec<super::Worker> {
        self.queue_names()
            .into_iter()
            .map(|queue| self.configured(queue, self.worker(http.clone()).queue(queue)))
            .collect()
    }

    /// The workers of the queues' parts for `shard` that the client runs
    /// for shard-affine jobs, one per queue.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn part_workers(
        &self,
        shard: u32,
        http: &rda_http::client::Http,
    ) -> Vec<super::Worker> {
        self.queue_names()
            .into_iter()
            .map(|queue| {
                let worker = self.worker(http.clone()).queue(queue).shard(shard);
                self.configured(queue, worker)
            })
            .collect()
    }

    /// The store queues of the job queue `only`, or of every queue, also of
    /// the [retired](Self::retired_queues) ones: each queue and its part for
    /// every shard that may have one.
    pub(crate) fn store_queues(&self, only: Option<&str>) -> Vec<String> {
        let retired = self.retired_queues();
        let names = match only {
            Some(name) => vec![name],
            None => self
                .queue_names()
                .into_iter()
                .chain(retired.iter().map(String::as_str))
                .collect(),
        };
        let shards = self.used_parts();
        let mut queues = Vec::new();
        for name in names {
            queues.push(store_queue(name, None));
            queues.extend((0..shards).map(|shard| store_queue(name, Some(shard))));
        }
        queues
    }
}

/// Up to `limit` records with an ID greater than `after` from all
/// `queues`, by ID: one page of a listing across queues. `fetch` reads
/// one queue's page.
pub(crate) async fn merged<'a, T>(
    queues: &'a [String],
    after: Option<JobId>,
    limit: usize,
    fetch: impl Fn(&'a str, Option<JobId>, usize) -> BoxFuture<'a, Result<Vec<T>, StoreError>>,
    id: impl Fn(&T) -> JobId,
) -> Result<Vec<T>, StoreError> {
    let mut all = Vec::new();
    for queue in queues {
        all.extend(fetch(queue, after, limit).await?);
    }
    if queues.len() > 1 {
        // Each queue's page is in ID order; job IDs are unique in the
        // store, so the merged pages are too.
        all.sort_by_key(&id);
        all.truncate(limit);
    }
    Ok(all)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_queues_keep_the_default_name() {
        assert_eq!(store_queue(DEFAULT_QUEUE, None), "rda:jobs");
        assert_eq!(store_queue("mail", None), "rda:jobs:mail");
        assert_eq!(store_queue(DEFAULT_QUEUE, Some(3)), "rda:jobs@shard:3");
        assert_eq!(store_queue("mail", Some(0)), "rda:jobs:mail@shard:0");
    }

    #[test]
    fn job_queues_invert_store_queues() {
        for queue in [DEFAULT_QUEUE, "mail", "a@b"] {
            for shard in [None, Some(0), Some(12)] {
                assert_eq!(job_queue(&store_queue(queue, shard)), queue);
            }
        }
    }
}

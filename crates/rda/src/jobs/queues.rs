//! Named queues and shard queues: which store queue a job is saved in,
//! and the management calls that look at all of them.

use std::collections::BTreeSet;
use std::num::NonZeroU32;
use std::sync::atomic::Ordering;

use rda_base::rt::BoxFuture;
use rda_model::id::GuildId;
use rda_store::StoreError;
use rda_store::queue::JobId;

use super::{Jobs, QUEUE};

/// The queue of a job type that names none
/// ([`JobOptions::queue`](super::JobOptions::queue)).
pub const DEFAULT_QUEUE: &str = "default";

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

    /// The workers the client runs: one per queue and, for shard-affine
    /// jobs, one per queue and shard in `owned`.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(feature = "gateway"), allow(dead_code))]
    pub(crate) fn workers(
        &self,
        owned: std::ops::Range<u32>,
        http: &rda_http::client::Http,
    ) -> Vec<super::Worker> {
        let mut workers = Vec::new();
        for queue in self.queue_names() {
            workers.push(self.worker(http.clone()).queue(queue));
            if self.is_shard_affine() {
                workers.extend(
                    owned
                        .clone()
                        .map(|shard| self.worker(http.clone()).queue(queue).shard(shard)),
                );
            }
        }
        workers
    }

    /// The store queues of the job queue `only`, or of every queue: each
    /// queue and, for shard-affine jobs, its part for every shard.
    pub(crate) fn store_queues(&self, only: Option<&str>) -> Vec<String> {
        let names = match only {
            Some(name) => vec![name],
            None => self.queue_names(),
        };
        let shards = if self.is_shard_affine() {
            self.shard_total()
        } else {
            0
        };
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

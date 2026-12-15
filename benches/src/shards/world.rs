//! State shared by every simulated shard: the active scenario, Discord's
//! global view (identify times per bucket, session starts) and the
//! counters the invariants are checked against.

use std::time::Duration;

use rda_base::time::Mono;
use rda_gateway::shard::identify::{SessionStarts, StartRefused};
use rda_store::identify::IDENTIFY_INTERVAL;

use super::{Counters, Scenario};

/// The scenario being played, as the shards see it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Active {
    pub(super) scenario: Scenario,
    /// Distinguishes plays of the same scenario in the shards' choices.
    pub(super) epoch: u64,
}

/// What Discord and the harness know about all shards together.
pub(super) struct World {
    pub(super) shards: u32,
    pub(super) seed: u64,
    pub(super) active: Option<Active>,
    /// Connections fail until then.
    pub(super) outage_until: Option<Mono>,
    /// Shards whose session is READY or RESUMED.
    pub(super) connected: u32,
    /// Shards hit by the current scenario that are not connected again.
    pub(super) affected: u32,
    /// Shards the current scenario hit.
    pub(super) hits: u32,
    /// Shards that stopped for good.
    pub(super) stopped: u32,
    /// When every shard that still runs was connected again with none
    /// left affected; reset when a scenario starts.
    pub(super) recovered_at: Option<Mono>,
    /// When each bucket last identified, as Discord saw it.
    last_identify: Vec<Option<Mono>>,
    /// Identifies the current scenario will need per bucket, for its
    /// recovery bound.
    pub(super) demand: Vec<u32>,
    /// The client's count of session starts, shared by all shards.
    pub(super) starts: SessionStarts,
    /// Discord's count of session starts and its daily limit.
    pub(super) discord_starts: u32,
    pub(super) start_limit: u32,
    /// Shards waiting for the identify queue.
    pub(super) identify_waiting: u32,
    pub(super) counters: Counters,
    /// Why shards stopped, by shard.
    pub(super) fatal: Vec<(u32, String)>,
}

impl World {
    pub(super) fn new(
        shards: u32,
        seed: u64,
        max_concurrency: u16,
        starts: SessionStarts,
        start_limit: u32,
    ) -> Self {
        Self {
            shards,
            seed,
            active: None,
            outage_until: None,
            connected: 0,
            affected: 0,
            hits: 0,
            stopped: 0,
            recovered_at: None,
            last_identify: vec![None; usize::from(max_concurrency.max(1))],
            demand: vec![0; usize::from(max_concurrency.max(1))],
            starts,
            discord_starts: 0,
            start_limit,
            identify_waiting: 0,
            counters: Counters::default(),
            fatal: Vec::new(),
        }
    }

    /// The identify bucket of `shard`.
    pub(super) fn bucket(&self, shard: u32) -> usize {
        // discord: discord-api-docs developers/events/gateway.mdx, "Max
        // Concurrency": the bucket of a shard is shard_id % max_concurrency.
        shard as usize % self.last_identify.len()
    }

    /// Starts `scenario` at `now`: shards it hits register themselves.
    pub(super) fn begin(&mut self, scenario: Scenario, epoch: u64, now: Mono) {
        self.active = Some(Active { scenario, epoch });
        self.recovered_at = None;
        self.hits = 0;
        self.demand.iter_mut().for_each(|demand| *demand = 0);
        if let Scenario::Outage { duration, .. } = scenario {
            self.outage_until = Some(now.saturating_add(duration));
        }
    }

    /// Whether connections fail at `now`.
    pub(super) fn outage(&self, now: Mono) -> bool {
        self.outage_until.is_some_and(|until| now < until)
    }

    /// Whether the shard `shard` is among the `per_mille` the current
    /// scenario hits: a fixed choice per seed, play and shard.
    pub(super) fn picks(&self, epoch: u64, shard: u32, salt: u64, per_mille: u16) -> bool {
        let mixed = splitmix(self.seed ^ splitmix(epoch ^ (salt << 32) ^ u64::from(shard)));
        mixed % 1000 < u64::from(per_mille)
    }

    pub(super) fn hit(&mut self, shard: u32, identifies: u32) {
        self.affected += 1;
        self.hits += 1;
        let bucket = self.bucket(shard);
        self.demand[bucket] += identifies;
    }

    pub(super) fn up(&mut self, now: Mono, was_affected: bool) {
        self.connected += 1;
        if was_affected {
            self.affected -= 1;
        }
        self.check_recovered(now);
    }

    pub(super) fn down(&mut self) {
        self.connected -= 1;
    }

    pub(super) fn stop(&mut self, shard: u32, reason: String, now: Mono, was_affected: bool) {
        self.stopped += 1;
        if was_affected {
            self.affected -= 1;
        }
        self.fatal.push((shard, reason));
        self.check_recovered(now);
    }

    fn check_recovered(&mut self, now: Mono) {
        if self.recovered_at.is_none()
            && self.affected == 0
            && self.connected + self.stopped == self.shards
        {
            self.recovered_at = Some(now);
        }
    }

    /// Records an IDENTIFY Discord received from `shard` at `now`.
    pub(super) fn identified(&mut self, shard: u32, now: Mono) {
        let bucket = self.bucket(shard);
        if let Some(last) = self.last_identify[bucket]
            && now.saturating_duration_since(last) < IDENTIFY_INTERVAL
        {
            self.counters.pacing_violations += 1;
        }
        self.last_identify[bucket] = Some(now);
        self.discord_starts += 1;
        if self.discord_starts > self.start_limit {
            self.counters.start_limit_breaches += 1;
        }
        self.counters.identifies += 1;
    }

    /// Takes a session start from the client's count, as the shard does
    /// before it sends IDENTIFY.
    pub(super) fn take_start(&mut self, now: Mono, mass: bool) -> Result<(), StartRefused> {
        let taken = self.starts.try_start(now, mass);
        if taken.is_err() {
            self.counters.refused_starts += 1;
        }
        taken
    }

    /// The longest the current scenario may take to recover: `base`
    /// plus one identify interval per identify its busiest bucket needs.
    pub(super) fn bound(&self, base: Duration) -> Duration {
        let busiest = self.demand.iter().copied().max().unwrap_or(0);
        base + IDENTIFY_INTERVAL * busiest
    }
}

/// A 64-bit mixer (splitmix64) for choices fixed by the seed.
pub(super) fn splitmix(value: u64) -> u64 {
    let mut z = value.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

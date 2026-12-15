//! The retry budget: a ceiling on how many requests the client sends again
//! after a failure, so that retries never multiply the load on a struggling
//! API.
//!
//! Each request is still sent at most three times; on top of that, the
//! retries of the whole client within the last ten seconds may make up at
//! most a tenth of its requests in that time, with a floor of five retries
//! per second so a quiet client can always retry.

use std::time::Duration;

use rda_base::time::Mono;

/// How far back requests and retries are counted.
const WINDOW: Duration = Duration::from_secs(10);
/// The window is counted in this many slots of one second.
const SLOTS: usize = 10;
/// Retries allowed in the window however few requests there are: five per
/// second.
const FLOOR: u32 = 5 * WINDOW.as_secs() as u32;
/// The share of requests that may be retries: one in this many.
const RATIO: u32 = 10;

#[derive(Clone, Copy, Debug, Default)]
struct Slot {
    /// Which second (`now / 1 s`) the counts belong to.
    second: u64,
    requests: u32,
    retries: u32,
}

/// Requests and retries over the last ten seconds.
#[derive(Debug, Default)]
pub(crate) struct RetryBudget {
    slots: [Slot; SLOTS],
}

impl RetryBudget {
    /// Counts a new request (its first attempt).
    pub(crate) fn request(&mut self, now: Mono) {
        self.slot(now).requests += 1;
    }

    /// Takes a retry from the budget if one is left; whether it was.
    pub(crate) fn try_retry(&mut self, now: Mono) -> bool {
        let (requests, retries) = self.counts(now);
        if retries >= FLOOR.max(requests / RATIO) {
            return false;
        }
        self.slot(now).retries += 1;
        true
    }

    fn slot(&mut self, now: Mono) -> &mut Slot {
        let second = second(now);
        let slot = &mut self.slots[(second % SLOTS as u64) as usize];
        if slot.second != second {
            *slot = Slot {
                second,
                ..Slot::default()
            };
        }
        slot
    }

    fn counts(&self, now: Mono) -> (u32, u32) {
        let current = second(now);
        self.slots
            .iter()
            .filter(|slot| current.saturating_sub(slot.second) < SLOTS as u64)
            .fold((0, 0), |(requests, retries), slot| {
                (requests + slot.requests, retries + slot.retries)
            })
    }
}

fn second(now: Mono) -> u64 {
    now.as_nanos() / 1_000_000_000
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: u64) -> Mono {
        Mono::from_nanos(seconds * 1_000_000_000)
    }

    #[test]
    fn a_quiet_client_gets_five_retries_a_second() {
        let mut budget = RetryBudget::default();
        budget.request(at(0));
        for _ in 0..50 {
            assert!(budget.try_retry(at(0)));
        }
        assert!(!budget.try_retry(at(5)), "the floor is spent");
        assert!(budget.try_retry(at(10)), "the first second left the window");
    }

    #[test]
    fn a_busy_client_may_retry_a_tenth_of_its_requests() {
        let mut budget = RetryBudget::default();
        for _ in 0..2_000 {
            budget.request(at(3));
        }
        for _ in 0..200 {
            assert!(budget.try_retry(at(3)));
        }
        assert!(!budget.try_retry(at(4)));
        for _ in 0..10 {
            budget.request(at(4));
        }
        assert!(budget.try_retry(at(4)), "ten more requests, one more retry");
    }
}

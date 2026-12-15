//! The coarse timer benchmark: a million timers in one
//! [`TimerService`] shard.
//!
//! Measures what the coarse timers are budgeted for: heap bytes per
//! timer (the service's own share, without the caller's handle and
//! callback), the cost of insert, reset and cancel per timer, and how late
//! timers fire. One shard on a current-thread runtime, so the numbers are
//! per core and the heap counter sees everything.
//!
//! Costs are measured end to end: the caller's send plus the shard
//! applying the command, timed until a barrier timer queued behind the
//! commands has fired.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_rt::timer::{Deadline, RESOLUTION, TimerHandle, TimerService};
use rda_rt::tokio::{RealClock, TaskTracker};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;

use crate::measure::{self, Stopwatch};
use crate::stats::Histogram;

/// Timers in the default run.
pub const DEFAULT_TIMERS: usize = 1_000_000;
/// Timers in the full run (about 1.5 GiB of heap).
pub const FULL_TIMERS: usize = 10_000_000;

/// The most heap one timer may cost the service before a timer wheel of
/// RDA's own is worth writing.
pub const BYTES_PER_TIMER_BUDGET: u64 = 100;
/// The most one insert, reset or cancel may cost.
pub const NANOS_PER_OP_BUDGET: f64 = 1000.0;
/// The latest a timer may fire after its deadline: the resolution plus
/// scheduling slack.
pub const LATENESS_BUDGET: Duration = Duration::from_millis(350);

/// What the benchmark measured.
#[derive(Clone, Debug)]
pub struct Report {
    /// Timers per phase.
    pub timers: usize,
    /// Heap the service keeps per waiting timer (the handles and the
    /// callbacks not counted).
    pub service_bytes_per_timer: u64,
    /// The caller's handle per timer.
    pub handle_bytes: u64,
    /// Nanoseconds per insert, reset and cancel.
    pub insert_ns: f64,
    /// Nanoseconds per reset.
    pub reset_ns: f64,
    /// Nanoseconds per cancel (dropping the handle).
    pub cancel_ns: f64,
    /// How late the timers fired.
    pub lateness: Histogram,
    /// Timers that fired before their deadline.
    pub early: u64,
    /// The most heap in use at one time.
    pub heap_peak: u64,
    /// Real time of the whole benchmark.
    pub real: Duration,
}

impl Report {
    /// The budgets broken; empty when the run passed.
    pub fn violations(&self) -> Vec<String> {
        let mut found = Vec::new();
        if self.service_bytes_per_timer > BYTES_PER_TIMER_BUDGET {
            found.push(format!(
                "a timer costs the service {} B (budget {BYTES_PER_TIMER_BUDGET} B)",
                self.service_bytes_per_timer
            ));
        }
        for (name, nanos) in [
            ("insert", self.insert_ns),
            ("reset", self.reset_ns),
            ("cancel", self.cancel_ns),
        ] {
            if nanos > NANOS_PER_OP_BUDGET {
                found.push(format!(
                    "{name} costs {nanos:.0} ns (budget {NANOS_PER_OP_BUDGET:.0} ns)"
                ));
            }
        }
        if self.early > 0 {
            found.push(format!("{} timers fired early", self.early));
        }
        if self.lateness.count() != self.timers as u64 {
            found.push(format!(
                "{} of {} timers fired",
                self.lateness.count(),
                self.timers
            ));
        }
        if self.lateness.quantile(0.99) > LATENESS_BUDGET {
            found.push(format!(
                "p99 lateness {:.0} ms (budget {} ms)",
                self.lateness.quantile(0.99).as_secs_f64() * 1e3,
                LATENESS_BUDGET.as_millis()
            ));
        }
        found
    }

    /// The report as JSON, for CI artifacts.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "benchmark": "timers",
            "timers": self.timers,
            "service_bytes_per_timer": self.service_bytes_per_timer,
            "handle_bytes": self.handle_bytes,
            "insert_ns": self.insert_ns,
            "reset_ns": self.reset_ns,
            "cancel_ns": self.cancel_ns,
            "lateness": self.lateness.to_json(),
            "early": self.early,
            "heap_peak_bytes": self.heap_peak,
            "real_s": self.real.as_secs_f64(),
            "violations": self.violations(),
        })
    }
}

/// Runs the benchmark with `timers` timers per phase.
///
/// # Panics
///
/// Panics when the runtime cannot be built.
pub fn run(timers: usize) -> Report {
    let stopwatch = Stopwatch::start();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("a current-thread runtime");
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let tracker = TaskTracker::new();
    let service = runtime.block_on(async {
        let service = TimerService::with_shards(Arc::clone(&clock), &tracker, 1);
        barrier(&service, &*clock).await;
        service
    });

    // Waiting timers: memory, then reset and cancel.
    let far = |offset| Deadline::Mono(clock.mono().saturating_add(offset));
    let ((handles, insert), heap) = measure::heap(|| {
        runtime.block_on(async {
            let stopwatch = Stopwatch::start();
            let mut handles = Vec::with_capacity(timers);
            let at = far(Duration::from_secs(3600));
            for _ in 0..timers {
                handles.push(service.insert(at, || {}));
            }
            barrier(&service, &*clock).await;
            (handles, stopwatch.elapsed())
        })
    });
    let handle_bytes = std::mem::size_of::<TimerHandle>() as u64;
    let held = (handles.capacity() * std::mem::size_of::<TimerHandle>()) as u64;
    let service_bytes = heap.retained().saturating_sub(held);
    let reset = runtime.block_on(async {
        let stopwatch = Stopwatch::start();
        let at = far(Duration::from_secs(7200));
        for handle in &handles {
            handle.reset(at);
        }
        barrier(&service, &*clock).await;
        stopwatch.elapsed()
    });
    let cancel = runtime.block_on(async {
        let stopwatch = Stopwatch::start();
        drop(handles);
        barrier(&service, &*clock).await;
        stopwatch.elapsed()
    });

    // Firing timers: deadlines spread over two seconds.
    let (fired, fire_heap) = measure::heap(|| fire(&runtime, &service, &clock, timers));
    let per_op = |elapsed: Duration| elapsed.as_secs_f64() * 1e9 / timers.max(1) as f64;
    tracker.cancellation().cancel();
    Report {
        timers,
        service_bytes_per_timer: service_bytes / timers.max(1) as u64,
        handle_bytes,
        insert_ns: per_op(insert),
        reset_ns: per_op(reset),
        cancel_ns: per_op(cancel),
        lateness: fired.lateness,
        early: fired.early,
        heap_peak: heap.peak.max(fire_heap.peak),
        real: stopwatch.elapsed(),
    }
}

/// What the firing timers recorded.
#[derive(Default)]
struct Fired {
    lateness: Histogram,
    early: u64,
}

fn fire(runtime: &Runtime, service: &TimerService, clock: &Arc<dyn Clock>, timers: usize) -> Fired {
    struct Shared {
        clock: Arc<dyn Clock>,
        fired: Mutex<Fired>,
        left: AtomicU64,
        done: Mutex<Option<oneshot::Sender<()>>>,
    }
    let (done, finished) = oneshot::channel();
    let shared = Arc::new(Shared {
        clock: Arc::clone(clock),
        fired: Mutex::new(Fired::default()),
        left: AtomicU64::new(timers as u64),
        done: Mutex::new(Some(done)),
    });
    runtime.block_on(async {
        let start = clock.mono().saturating_add(Duration::from_secs(1));
        let spread = Duration::from_secs(2);
        let mut handles = Vec::with_capacity(timers);
        for i in 0..timers {
            let at: Mono = start.saturating_add(spread.mul_f64(i as f64 / timers.max(1) as f64));
            let shared = Arc::clone(&shared);
            handles.push(service.insert(Deadline::Mono(at), move || {
                let now = shared.clock.mono();
                let mut fired = shared.fired.lock().unwrap_or_else(PoisonError::into_inner);
                if now < at {
                    fired.early += 1;
                }
                fired.lateness.record(now.saturating_duration_since(at));
                drop(fired);
                if shared.left.fetch_sub(1, Ordering::Relaxed) == 1
                    && let Some(done) = shared
                        .done
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .take()
                {
                    let _ = done.send(());
                }
            }));
        }
        if timers > 0 {
            let _ = finished.await;
        }
        drop(handles);
    });
    let mut fired = shared.fired.lock().unwrap_or_else(PoisonError::into_inner);
    std::mem::take(&mut *fired)
}

/// Waits until the shard applied every command sent before: a timer due
/// now, queued behind them, fires.
async fn barrier(service: &TimerService, clock: &dyn Clock) {
    let (fired, wait) = oneshot::channel();
    let _barrier = service.insert(Deadline::Mono(clock.mono()), move || {
        let _ = fired.send(());
    });
    let _ = wait.await;
}

/// The resolution the lateness is measured against, for reports.
pub fn resolution() -> Duration {
    RESOLUTION
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_timer_fires_and_is_counted() {
        let report = run(2000);
        assert_eq!(report.lateness.count(), 2000);
        assert_eq!(report.early, 0);
        assert!(report.service_bytes_per_timer > 0);
        assert!(report.insert_ns > 0.0 && report.reset_ns > 0.0 && report.cancel_ns > 0.0);
        let json = report.to_json();
        assert_eq!(json["timers"], 2000);
    }
}

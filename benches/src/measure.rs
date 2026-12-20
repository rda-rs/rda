//! Measuring real time and heap memory.
//!
//! Heap numbers come from a counting global allocator: [`heap`] counts
//! the bytes the measured closure allocates **on the calling thread**.
//! Run what you measure on a current-thread tokio runtime driven from that
//! thread, or the work of other threads is missed.

use std::time::{Duration, Instant};

/// The heap use of a measured closure, counted on the calling thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Heap {
    /// Bytes still allocated when the closure returned (negative when it
    /// freed more than it allocated).
    pub current: i64,
    /// The most bytes allocated at one time during the closure.
    pub peak: u64,
    /// Allocations still live when the closure returned (negative when it
    /// freed more than it allocated).
    pub live_allocations: i64,
    /// How many allocations the closure made.
    pub allocations: u64,
    /// The bytes of all those allocations together, freed or not.
    pub allocated: u64,
}

impl Heap {
    /// [`current`](Self::current) in bytes, zero when negative.
    pub fn retained(&self) -> u64 {
        u64::try_from(self.current).unwrap_or(0)
    }
}

/// Runs `f` and returns its result with the heap use it caused.
pub fn heap<T>(f: impl FnOnce() -> T) -> (T, Heap) {
    let mut output = None;
    let info = allocation_counter::measure(|| output = Some(f()));
    let heap = Heap {
        current: info.bytes_current,
        peak: info.bytes_max,
        live_allocations: info.count_current,
        allocations: info.count_total,
        allocated: info.bytes_total,
    };
    match output {
        Some(output) => (output, heap),
        // `measure` runs the closure exactly once.
        None => unreachable!("the measured closure did not run"),
    }
}

/// Measures real elapsed time.
#[derive(Clone, Copy, Debug)]
pub struct Stopwatch(Instant);

impl Stopwatch {
    /// Starts measuring now.
    // A benchmark measures real time by definition; this crate is not
    // library code and never runs inside a bot.
    #[allow(clippy::disallowed_methods)]
    pub fn start() -> Self {
        Self(Instant::now())
    }

    /// The real time since [`start`](Self::start).
    pub fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }
}

/// Formats a byte count for people: `512 B`, `3.2 KiB`, `41.0 MiB`.
pub fn bytes(value: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    #[allow(clippy::cast_precision_loss)]
    let mut scaled = value as f64;
    let mut unit = 0;
    while scaled >= 1024.0 && unit + 1 < UNITS.len() {
        scaled /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{value} B")
    } else {
        format!("{scaled:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_counts_what_the_closure_keeps() {
        let (kept, heap) = heap(|| vec![0_u8; 4096]);
        assert_eq!(kept.len(), 4096);
        assert!(heap.retained() >= 4096);
        assert!(heap.peak >= 4096);
        assert_eq!(heap.allocations, 1);
        assert!(heap.allocated >= 4096);
    }

    #[test]
    fn byte_counts_are_readable() {
        assert_eq!(bytes(512), "512 B");
        assert_eq!(bytes(3 * 1024 + 200), "3.2 KiB");
        assert_eq!(bytes(41 * 1024 * 1024), "41.0 MiB");
    }
}

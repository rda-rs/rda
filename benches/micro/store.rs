//! `micro-store`: instruction counts of the in-process store under
//! Valgrind's Callgrind (with gungraun): the key-value operations behind
//! View state and settings, and a job from its enqueue to its completion.
//!
//! `Memory` runs the same engine as `LocalStore`, without the file, so the
//! counts are the engine's own and those of the in-memory tables.
//!
//! Linux only (Valgrind); elsewhere this builds to a stub. Run it through
//! the gate, `cargo xtask bench-gate` (see `benches/README.md`).

#[cfg(target_os = "linux")]
mod linux {
    use std::future::Future;
    use std::hint::black_box;
    use std::pin::pin;
    use std::sync::Arc;
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use gungraun::{library_benchmark, library_benchmark_group};
    use rda_base::time::Wall;
    use rda_rt::test::TestClock;
    use rda_store::queue::{ClaimedJob, NewJob, QueueStore};
    use rda_store::{Expect, Kv, KvEntry, Memory};

    const NOW: i64 = 1_700_000_000_000;
    const QUEUE: &str = "reminders";

    /// The output of a store operation, which `Memory` finishes at once.
    fn done<T>(operation: impl Future<Output = T>) -> T {
        let mut cx = Context::from_waker(Waker::noop());
        match pin!(operation).poll(&mut cx) {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("the memory store never waits"),
        }
    }

    /// A store with 1,000 entries of 1 KB and 1,000 jobs for later.
    fn store() -> Memory {
        let store = Memory::new(Arc::new(TestClock::new(Wall::from_unix_millis(NOW))));
        for index in 0..1000 {
            let key = key(index);
            let entry = store.put(&key, vec![7; 1024], None, Expect::Any);
            done(entry).expect("stored");
            let later = Wall::from_unix_millis(NOW + 60_000 + index);
            done(store.enqueue(QUEUE, job().run_at(later))).expect("queued");
        }
        store
    }

    fn key(index: i64) -> String {
        format!("view:1150000000000{index:06}")
    }

    fn job() -> NewJob {
        NewJob::new(vec![b'x'; 200])
    }

    // Reading an entry of 1 KB.
    #[library_benchmark]
    #[bench::kb_1(args = (), setup = store)]
    fn kv_get(store: Memory) -> (Memory, Option<KvEntry>) {
        let entry = done(store.get(black_box(&key(500)))).expect("read");
        (store, entry)
    }

    // Replacing an entry of 1 KB by one with an expiry.
    #[library_benchmark]
    #[bench::kb_1(args = (), setup = store)]
    fn kv_put(store: Memory) -> Memory {
        let ttl = Some(Duration::from_secs(900));
        let key = key(500);
        let put = store.put(black_box(&key), vec![8; 1024], ttl, Expect::Any);
        done(put).expect("stored");
        store
    }

    // A worker's look at a queue with nothing due.
    #[library_benchmark]
    #[bench::nothing_due(args = (), setup = store)]
    fn claim(store: Memory) -> (Memory, Vec<ClaimedJob>) {
        let claimed = store.claim(black_box(QUEUE), "worker", 10, Duration::from_secs(30));
        let claimed = done(claimed).expect("claimed");
        (store, claimed)
    }

    // Ten jobs enqueued, claimed in one batch and completed one by one.
    #[library_benchmark]
    #[bench::jobs_10(args = (), setup = store)]
    fn job_cycle(store: Memory) -> Memory {
        for _ in 0..10 {
            done(store.enqueue(black_box(QUEUE), job())).expect("queued");
        }
        let claimed = store.claim(QUEUE, "worker", 10, Duration::from_secs(30));
        for job in done(claimed).expect("claimed") {
            done(store.complete(&job)).expect("completed");
        }
        store
    }

    library_benchmark_group!(
        name = memory;
        benchmarks = kv_get, kv_put, claim, job_cycle
    );
}

#[cfg(target_os = "linux")]
use linux::memory;

#[cfg(target_os = "linux")]
gungraun::main!(library_benchmark_groups = memory);

#[cfg(not(target_os = "linux"))]
fn main() {
    // Valgrind runs on Linux only; `cargo xtask bench-gate` runs these
    // benchmarks there (WSL works).
}

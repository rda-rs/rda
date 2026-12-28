//! Sets `cfg(rda_worker)` when the client can be a worker of a split
//! deployment: one of the features `redis-broker`, `nats`, `kafka` or
//! `unstable-event-source` is on, on a native target (workers do not run
//! on wasm32). The worker code needs any of them, and one short cfg reads
//! better than the four features at every use.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(rda_worker)");
    let worker = ["REDIS_BROKER", "NATS", "KAFKA", "UNSTABLE_EVENT_SOURCE"]
        .iter()
        .any(|feature| std::env::var_os(format!("CARGO_FEATURE_{feature}")).is_some());
    let wasm = std::env::var("CARGO_CFG_TARGET_ARCH").is_ok_and(|arch| arch == "wasm32");
    if worker && !wasm {
        println!("cargo::rustc-cfg=rda_worker");
    }
}

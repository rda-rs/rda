//! Messages of the gateway and of a broker.
#![no_main]

#[path = "../../crates/rda-gateway/tests/hostile/mod.rs"]
mod hostile;

libfuzzer_sys::fuzz_target!(|data: &[u8]| hostile::check(data));

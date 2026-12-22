//! Text that users write.
#![no_main]

#[path = "../../crates/rda-model/tests/hostile/mod.rs"]
mod hostile;

libfuzzer_sys::fuzz_target!(|data: &[u8]| hostile::check(data));

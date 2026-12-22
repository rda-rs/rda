//! Audio files. Run it with `--release`: the audio library checks its sums
//! only in debug builds, and a panic there is an error for `rda-voice`.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| rda_voice::fuzzing::file(data));

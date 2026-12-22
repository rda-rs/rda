//! Messages of a voice server and packets of the members of a call.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| {
    rda_voice::fuzzing::server(data);
    rda_voice::fuzzing::packets(data);
});

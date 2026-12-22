//! Compressed gateway connections, with the messages cut anywhere.
#![no_main]

use rda_gateway::shard::compress::{Decompressor, Inflated, Scheme};

const LIMIT: usize = 64 * 1024;

libfuzzer_sys::fuzz_target!(|messages: Vec<&[u8]>| {
    for scheme in [Scheme::Zlib, Scheme::Zstd] {
        let mut decompressor = Decompressor::new(scheme, LIMIT).unwrap();
        for message in &messages {
            match decompressor.push(message) {
                Ok(Inflated::Message(message)) => assert!(message.len() <= LIMIT),
                Ok(_) => {}
                Err(_) => break,
            }
        }
    }
});

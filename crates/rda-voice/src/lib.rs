//! Discord voice support: the voice gateway, UDP transport, transport encryption, DAVE, audio mixing, playback and receive.
//!
//! This crate is part of RDA and is in early development.

// Linked so the crate graph is built and checked from the start; these
// lines go away as real code uses the crates.
use rda_rt as _;

// The protocol pieces are used by the connection driver.
#[allow(dead_code)]
mod crypto;
pub mod error;
#[allow(dead_code)]
mod gateway;
#[allow(dead_code)]
mod pacer;
#[allow(dead_code)]
mod rtp;
#[allow(dead_code)]
mod udp;

pub use error::{DisconnectReason, VoiceError};

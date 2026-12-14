//! Discord voice support: the voice gateway, UDP transport, transport encryption, DAVE, audio mixing, playback and receive.
//!
//! This crate is part of RDA and is in early development.

// Linked for its features only: the TLS crypto provider of the websocket.
use rustls as _;

// The protocol pieces are used by the connection driver.
#[allow(dead_code)]
mod crypto;
pub mod error;
#[allow(dead_code)]
mod gateway;
pub mod input;
#[allow(dead_code)]
mod pacer;
#[allow(dead_code)]
mod rtp;
#[allow(dead_code)]
mod udp;

#[cfg(test)]
mod fake;

pub use error::{DisconnectReason, VoiceError};

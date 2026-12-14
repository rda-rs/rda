//! Discord voice for RDA bots: join voice channels and play Opus audio.
//!
//! [`Voice`] joins channels and keeps one [`Call`] per guild; a call
//! plays an [`OpusSource`](input::OpusSource), one 20 ms frame at a time.
//! [`Voice`] is a
//! [`VoiceConnector`](rda_model::gateway::voice::VoiceConnector): the
//! `rda` client hands it the bot's voice events and a way to send voice
//! states (`ClientBuilder::voice_connector`).
//!
//! The crate speaks voice gateway version 8 with resume and buffered
//! `seq_ack`, discovers the external UDP address, and encrypts packets
//! with `aead_aes256_gcm_rtpsize` or `aead_xchacha20_poly1305_rtpsize`.
//!
//! # Not supported yet
//!
//! - **End-to-end encryption (DAVE).** The bot announces no DAVE support.
//!   Discord requires DAVE for calls in voice channels, so the voice
//!   server may refuse the connection, and the call ends with
//!   [`DisconnectReason::DaveRequired`].
//! - Encoding and decoding: sources must deliver Opus frames.
//! - Receiving audio and mixing several sources.

// Linked for its features only: the TLS crypto provider of the websocket.
use rustls as _;

mod call;
mod crypto;
#[cfg(feature = "dave")]
#[allow(dead_code)] // Not used by the voice connection yet.
mod dave;
pub mod error;
mod gateway;
pub mod input;
mod pacer;
mod rtp;
mod udp;
mod voice;

pub use call::{Call, CallEvent, CallEvents, CallState, CallStats, TrackEnd};
pub use error::{DisconnectReason, VoiceError};
pub use voice::{Voice, VoiceBuilder};

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

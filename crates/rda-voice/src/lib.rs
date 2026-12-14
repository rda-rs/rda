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
//! # End-to-end encryption (DAVE)
//!
//! Discord requires end-to-end encryption with its DAVE protocol in voice
//! channels. With the `dave` feature (on by default) the bot announces
//! DAVE protocol version 1, joins the call's MLS group, and encrypts every
//! Opus frame for the other members before the transport encryption.
//! [`Voice::join`] returns once audio can be sent encrypted, or after about
//! two seconds without a key (a bot alone in a call gets one only when
//! someone joins); frames without a key are dropped, never sent in the
//! clear. Calls without end-to-end encryption, and downgrades to them,
//! send frames as they are.
//!
//! Without the `dave` feature the bot announces no DAVE support; channels
//! that require DAVE then refuse the connection and the join fails with
//! [`DisconnectReason::DaveRequired`].
//!
//! # Features
//!
//! - `dave` (default): DAVE end-to-end encryption.
//!
//! # Not supported yet
//!
//! - Encoding and decoding: sources must deliver Opus frames.
//! - Receiving audio and mixing several sources.

// Linked for its features only: the TLS crypto provider of the websocket.
use rustls as _;

mod call;
mod crypto;
#[cfg(feature = "dave")]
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

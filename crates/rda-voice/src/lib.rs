//! Discord voice for RDA bots: join voice channels and play audio.
//!
//! [`Voice`] joins channels and keeps one [`Call`] per guild. A call plays
//! tracks ([`Call::play`]), each with a [`TrackHandle`] to pause, seek,
//! change its volume or stop it. Several tracks play at once, mixed; a
//! single Opus track at volume 1.0 is sent as it is, without re-encoding.
//! The [`input`] module has the sources: audio files, Opus frames, raw PCM
//! and traits for your own. [`Call::queue`] plays songs one after the other
//! (the [`queue`] module).
//!
//! [`Voice`] is a
//! [`VoiceConnector`](rda_model::gateway::voice::VoiceConnector): the
//! `rda` client hands it the bot's voice events and a way to send voice
//! states. With the `voice` feature of `rda`, this crate is `rda::voice`,
//! and `ClientBuilder::voice(voice)` connects it.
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
//! - `decode` (default): MP3, AAC, FLAC and Ogg Vorbis files, and WAV files
//!   at any sample rate.
//! - `mixer` (default): PCM input, mixing of several tracks, per-track
//!   volume, and Opus encoding with libopus, which is built from source
//!   and linked statically (the build needs CMake and a C compiler). Without it a call sends Opus input as it is, one track at a
//!   time.
//! - `receive`: receiving the other members' audio, with their consent
//!   (the [`receive`] module); off by default. Also builds libopus.
//! - `url`: playing from links (`Input::url` and `Song::url`) and, with
//!   `decode`, radio streams (`Input::stream`, `Song::stream`); on when the
//!   crate is used through `rda`.
//! - `test-util`: a voice without a voice server, for tests (the
//!   [`testing`] module).
#![cfg_attr(not(feature = "test-util"), doc = "\n[`testing`]: crate")]
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod call;
#[cfg(any(feature = "mixer", feature = "receive"))]
mod codec;
mod crypto;
#[cfg(feature = "dave")]
mod dave;
#[cfg(feature = "mixer")]
mod equalizer;
pub mod error;
#[cfg(any(test, fuzzing))]
#[doc(hidden)]
pub mod fuzzing;
mod gateway;
pub mod input;
mod metrics;
mod mixer;
mod pacer;
mod player;
mod pool;
pub mod queue;
#[cfg(feature = "receive")]
pub mod receive;
mod rtp;
#[cfg(feature = "test-util")]
pub mod testing;
pub mod track;
mod udp;
mod voice;

pub use call::{Call, CallEvent, CallEvents, CallState, CallStats, PreparedTrack};
#[cfg(feature = "mixer")]
pub use equalizer::Equalizer;
#[cfg(feature = "dave")]
pub use error::VerificationError;
pub use error::{DisconnectReason, VoiceError};
pub use queue::{Queue, Repeat, Song};
pub use track::{TrackEnd, TrackHandle, TrackId};
pub use voice::{Joined, Voice, VoiceBuilder};

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

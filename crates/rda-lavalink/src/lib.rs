//! A Lavalink v4 client for RDA bots: play music on a Lavalink server
//! instead of running a voice stack in the bot.
//!
//! [Lavalink](https://lavalink.dev) is a standalone audio server: it loads
//! tracks from sources such as HTTP streams, decodes and encodes them and
//! sends the audio to Discord. The bot only tells it what to play, and hands
//! it the voice connection details Discord gives the bot.
//!
//! # Parts
//!
//! - [`Lavalink`]: the client. It keeps a pool of [nodes](node), one
//!   [`Player`] per guild, and implements
//!   [`VoiceConnector`](rda_model::gateway::voice::VoiceConnector), through
//!   which it receives the bot's voice events.
//! - [`Player`]: play, pause, seek, volume, [filters](model::filters), stop,
//!   and a built-in queue: [`Player::enqueue`] plays a track or queues it,
//!   the next one starts when a track finishes, [`Player::skip`] moves on.
//! - [`queue::Queue`]: what plays next, with repeat modes.
//! - [`model`]: the protocol types; [`rest::Rest`]: one node's REST API.
//!
//! # With the `rda` client
//!
//! Enable the `lavalink` feature of `rda` and add the client with
//! `ClientBuilder::lavalink`: the bot's voice events reach it before any
//! handler queue, it sends voice states on the right shard, and handlers
//! take it as `State<Lavalink>`. Nodes connect once the first shard is
//! ready (Lavalink needs the bot's user ID).
//!
//! ```no_run
//! # async fn example(
//! #     guild: rda_model::id::GuildId,
//! #     channel: rda_model::id::ChannelId,
//! # ) -> Result<(), rda_lavalink::Error> {
//! use rda_lavalink::Lavalink;
//! use rda_lavalink::node::NodeConfig;
//!
//! let lavalink = Lavalink::builder()
//!     .node(NodeConfig::new("main", "localhost:2333", "youshallnotpass"))
//!     .build()?;
//! // `Client::builder(token).lavalink(lavalink.clone())...run()`, then in a
//! // command:
//! let player = lavalink.join(guild, channel).await?;
//! if let Some(track) = lavalink.load("https://example.com/song.mp3").await?.first() {
//!     // Plays now, or after the tracks queued before it.
//!     player.enqueue(track.clone()).await?;
//! }
//! # Ok(()) }
//! ```
//!
//! # Reliability
//!
//! - Each node session is made resumable: after a short disconnect the
//!   node keeps playing and the client resumes the session.
//! - When a node goes down, its players move to the least loaded other
//!   node and continue at the estimated position; a node that restarted
//!   without its session gets its players back.
//! - New players go to the node with the lowest load
//!   ([`node::penalty`]).
//! - Parsing tolerates newer servers and plugins: unknown fields, load
//!   types, messages and events never cause errors.
//!
//! # Features
//!
//! - `tls-aws-lc` (default) or `tls-ring`: the TLS backend.
//! - `test-util`: a Lavalink server without a server, for tests (the
//!   [`testing`] module).
#![cfg_attr(not(feature = "test-util"), doc = "\n[`testing`]: crate")]
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

mod client;
pub mod error;
mod metrics;
pub mod model;
pub mod node;
pub mod player;
pub mod queue;
pub mod rest;
#[cfg(feature = "test-util")]
pub mod testing;

#[cfg(test)]
mod fake;
#[cfg(any(test, feature = "test-util"))]
mod fake_rest;
#[cfg(test)]
mod tests;

pub use client::{Events, Lavalink, LavalinkBuilder, LavalinkEvent};
pub use error::Error;
pub use player::{Enqueued, Play, Player, PlayerSnapshot};

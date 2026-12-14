//! A Lavalink v4 client for RDA bots: play music on a Lavalink server
//! instead of running a voice stack in the bot.
//!
//! [Lavalink](https://lavalink.dev) is a standalone audio server: it loads
//! tracks from sources such as HTTP streams, decodes and encodes them and
//! sends the audio to Discord. The bot only tells it what to play and hands
//! it the voice connection details Discord gives the bot.
//!
//! This crate is in development; see the modules for what exists.

// Linked for their features only: the TLS crypto provider of the websocket.
use rustls as _;

mod client;
pub mod error;
pub mod model;
pub mod node;
pub mod player;
pub mod rest;

#[cfg(test)]
mod fake;
#[cfg(test)]
mod tests;

pub use client::{Events, Lavalink, LavalinkBuilder, LavalinkEvent};
pub use error::Error;
pub use player::{Player, PlayerSnapshot};

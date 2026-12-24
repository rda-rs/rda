//! Testing toolkit for RDA bots: `TestBot`, a mock Discord REST server, a fake gateway and a test clock. Use it as a dev-dependency from integration tests.
//!
//! - [`mock::MockDiscord`]: a fake Discord REST API for testing code that
//!   uses `rda_http::client::Http`.
//! - `bot::TestBot` (`gateway` feature): runs a router against the mock
//!   and uses commands and components as a user would.
//! - `flow::FlowHarness` (`flows` feature): drives a flow end to end,
//!   across its prompts, its deadlines and restarts of the bot.
//! - [`sent::SentMessage`]: what a bot sent, read into typed fields
//!   (text, embeds, buttons) for assertions.
//! - [`commands`]: a test that keeps the command lock file current.
//! - `gateway::FakeGateway` (`gateway` feature): a local fake of the
//!   Discord gateway.
//! - [`web::MockWeb`]: answers a `Fetcher` in place of the internet.
//! - [`sim::Sim`]: a deterministic simulation harness that injects seeded
//!   faults and records a replayable trace.
//! - `replay::Replay` (`replay` feature): replays a recording of a
//!   production bot against a bot under test.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

// The `cache` feature only forwards to rda-cache's features; no code
// names the crate.
#[cfg(feature = "cache")]
use rda_cache as _;

#[cfg(feature = "gateway")]
pub mod bot;
pub mod commands;
#[cfg(feature = "flows")]
pub mod flow;
#[cfg(feature = "gateway")]
pub mod gateway;
pub mod mock;
#[cfg(feature = "replay")]
pub mod replay;
pub mod sent;
pub mod sim;
pub mod web;

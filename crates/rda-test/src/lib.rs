//! Testing toolkit for RDA bots: `TestBot`, a mock Discord REST server, a fake gateway and a test clock. Use it as a dev-dependency from integration tests.
//!
//! This crate is part of RDA and is in early development. So far it has
//! [`mock::MockDiscord`], a fake Discord REST API for testing code that uses
//! `rda_http::client::Http`, and (with the `gateway` feature)
//! [`gateway::FakeGateway`], a local fake of the Discord gateway, and
//! [`sim::Sim`], a deterministic simulation harness that injects seeded
//! faults and records a replayable trace, and (with the `replay` feature)
//! [`replay::Replay`], which replays a recording of a production bot
//! against a bot under test.
#![cfg_attr(docsrs, feature(doc_cfg))]

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda as _;
#[cfg(feature = "cache")]
use rda_cache as _;
use rda_rt as _;

#[cfg(feature = "gateway")]
pub mod bot;
pub mod commands;
#[cfg(feature = "gateway")]
pub mod gateway;
pub mod mock;
#[cfg(feature = "replay")]
pub mod replay;
pub mod sim;

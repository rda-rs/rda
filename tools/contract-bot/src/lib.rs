//! The RDA contract bot: checks RDA against the live Discord API from a
//! test guild, and as a canary keeps doing so for as long as it runs.
//!
//! An internal tool, never published. So far it has its configuration
//! ([`config`]), the drift scanner ([`drift`]), the recording transport
//! ([`recorder`]) and the report ([`report`]).

pub mod config;
pub mod drift;
pub mod recorder;
pub mod report;

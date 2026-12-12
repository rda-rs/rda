//! Discord voice support: the voice gateway, UDP transport, transport encryption, DAVE, audio mixing, playback and receive.
//!
//! This crate is part of RDA and is in early development: it has no public API yet.

// The skeleton links its planned dependencies so the crate graph is built and checked
// from the start; these lines go away as real code uses the crates.
use rda_base as _;
use rda_http as _;
use rda_model as _;
use rda_rt as _;

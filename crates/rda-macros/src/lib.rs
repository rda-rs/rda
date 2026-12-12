//! Procedural macros for RDA (`#[command]`, `#[component]`, `#[derive(Modal)]` and others). Use them through the `rda` crate.
//!
//! This crate is part of RDA and is in early development: it has no public API yet.

/// Discord limits the macros check at expansion time, generated from the same
/// source as `rda_model::limits` (a proc-macro cannot depend on the model
/// without compiling it twice).
#[allow(dead_code, reason = "the macros that check these limits come later")]
#[path = "generated/limits.rs"]
mod limits;

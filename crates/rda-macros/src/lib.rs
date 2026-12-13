//! Procedural macros for RDA (`#[command]`, `#[component]`, `#[derive(Modal)]` and others). Use them through the `rda` crate.
//!
//! This crate is part of RDA and is in early development. The macros are
//! documented where the `rda` crate re-exports them.

mod command;

/// Discord limits the macros check at expansion time, generated from the same
/// source as `rda_model::limits` (a proc-macro cannot depend on the model
/// without compiling it twice).
#[allow(dead_code, reason = "some limits are for macros that come later")]
#[path = "generated/limits.rs"]
mod limits;

/// Turns an async function into a command; see `rda::command` for the
/// documentation.
#[proc_macro_attribute]
pub fn command(
    attr: proc_macro::TokenStream,
    item: proc_macro::TokenStream,
) -> proc_macro::TokenStream {
    command::expand(attr.into(), item.into()).into()
}

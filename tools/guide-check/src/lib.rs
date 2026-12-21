//! Compiles the Rust code blocks of the guide (`docs/guide`), so the
//! examples on the site keep up with the API.
//!
//! `build.rs` turns every ```` ```rust ```` block into an `async fn`; this
//! crate only has to build. See `build.rs` for how a block is wrapped and
//! how hidden setup lines (`# `) work. Run it with
//! `cargo check -p rda-guide-check`.

#![allow(dead_code)]

/// A value of any type, for the hidden setup lines of a block (`# let ctx:
/// Ctx = any();`). Never called: the blocks are compiled, not run.
pub(crate) fn any<T>() -> T {
    unimplemented!("guide blocks are compiled, not run")
}

include!(concat!(env!("OUT_DIR"), "/guide.rs"));

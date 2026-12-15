//! An RDA bot that runs on Cloudflare Workers: `/ping`, and `/roll` with a
//! button that rolls again.
//!
//! The commands are the same as in a gateway bot; only the entry point
//! differs. Build and deploy it with the steps in `wrangler.toml`. On
//! targets other than wasm32 the crate is empty.

#[cfg(target_arch = "wasm32")]
mod bot;

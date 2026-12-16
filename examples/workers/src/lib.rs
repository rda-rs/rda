//! An RDA bot that runs on Cloudflare Workers: `/ping`, `/roll` with a
//! button that rolls again, and `/remindme`, a durable job run by a
//! Durable Object. A second Durable Object shares Discord's rate limits
//! between the Worker's isolates.
//!
//! The commands are the same as in a gateway bot; only the entry point
//! differs. Build and deploy it with the steps in `wrangler.toml`. On
//! targets other than wasm32 the crate is empty.

#[cfg(target_arch = "wasm32")]
mod bot;
#[cfg(target_arch = "wasm32")]
mod limits;
#[cfg(target_arch = "wasm32")]
mod reminders;

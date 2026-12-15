//! The cryptographic primitives behind the module, from one library per
//! target.
//!
//! - Native targets use aws-lc-rs, the library the default TLS stack uses.
//! - `wasm32` uses pure-Rust crates, because aws-lc-rs needs a C toolchain
//!   and does not build there: `ed25519-dalek` for signatures, `hmac` with
//!   `sha2` for MACs and `subtle` for constant-time comparison.
//!
//! Both offer the same three operations with the same results; the
//! pure-Rust one is also compiled into native tests, which check it
//! against the same known answers and against signatures made by
//! aws-lc-rs.

#[cfg(not(target_arch = "wasm32"))]
mod aws_lc;
#[cfg(any(target_arch = "wasm32", test))]
mod rust;

#[cfg(not(target_arch = "wasm32"))]
pub(super) use aws_lc::{HmacKey, constant_time_eq, verify_ed25519};
#[cfg(target_arch = "wasm32")]
pub(super) use rust::{HmacKey, constant_time_eq, verify_ed25519};

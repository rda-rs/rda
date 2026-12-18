//! The cryptographic primitives behind the module, from one library per
//! target.
//!
//! - Native targets use aws-lc-rs, the library of the default TLS
//!   backend, or ring when only the feature `tls-ring` selects a backend
//!   (the same precedence as `rda_rt::tls`).
//! - `wasm32` uses pure-Rust crates, because aws-lc-rs needs a C toolchain
//!   and does not build there: `ed25519-dalek` for signatures, `hmac` with
//!   `sha2` for MACs and `subtle` for constant-time comparison.
//!
//! Each offers the same three operations with the same results; the
//! pure-Rust one is also compiled into native tests, which check it
//! against the same known answers and against signatures made by
//! aws-lc-rs.

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "tls-aws-lc", not(feature = "tls-ring"))
))]
mod aws_lc;
#[cfg(all(
    not(target_arch = "wasm32"),
    feature = "tls-ring",
    not(feature = "tls-aws-lc")
))]
mod ring_lib;
#[cfg(any(target_arch = "wasm32", test))]
mod rust;

#[cfg(all(
    not(target_arch = "wasm32"),
    any(feature = "tls-aws-lc", not(feature = "tls-ring"))
))]
pub(super) use aws_lc::{HmacKey, constant_time_eq, verify_ed25519};
#[cfg(all(
    not(target_arch = "wasm32"),
    feature = "tls-ring",
    not(feature = "tls-aws-lc")
))]
pub(super) use ring_lib::{HmacKey, constant_time_eq, verify_ed25519};
#[cfg(target_arch = "wasm32")]
pub(super) use rust::{HmacKey, constant_time_eq, verify_ed25519};

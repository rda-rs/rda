//! The cryptographic primitives behind the module, from one library per
//! target.
//!
//! - Native targets use the library of the TLS backend: aws-lc-rs with
//!   the feature `tls-aws-lc`, ring with only `tls-ring` (the same
//!   precedence as `rda_rt::tls`). Without either, the module does not
//!   build on native targets.
//! - `wasm32` uses pure-Rust crates, because aws-lc-rs needs a C toolchain
//!   and does not build there: `ed25519-dalek` for signatures, `hmac` with
//!   `sha2` for MACs and `subtle` for constant-time comparison.
//!
//! Native targets also offer secure random bytes and AES-256-GCM, which
//! `wasm32` does not have yet.
//!
//! Each offers the same operations with the same results; the
//! pure-Rust one is also compiled into native tests, which check it
//! against the same known answers and against signatures made by
//! aws-lc-rs.

#[cfg(all(not(target_arch = "wasm32"), feature = "tls-aws-lc"))]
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
    not(any(feature = "tls-aws-lc", feature = "tls-ring"))
))]
compile_error!(
    "rda-rt's `crypto` needs a backend on native targets: enable the feature `tls-aws-lc` \
     (aws-lc-rs, the default of `rda`) or `tls-ring` (ring)"
);

#[cfg(all(not(target_arch = "wasm32"), feature = "tls-aws-lc"))]
pub(super) use aws_lc::{
    AesGcmKey, HmacKey, constant_time_eq, fill_random, sha256, verify_ed25519,
};
#[cfg(all(
    not(target_arch = "wasm32"),
    feature = "tls-ring",
    not(feature = "tls-aws-lc")
))]
pub(super) use ring_lib::{
    AesGcmKey, HmacKey, constant_time_eq, fill_random, sha256, verify_ed25519,
};
#[cfg(target_arch = "wasm32")]
pub(super) use rust::{HmacKey, constant_time_eq, sha256, verify_ed25519};

#[cfg(all(
    feature = "test-util",
    not(target_arch = "wasm32"),
    feature = "tls-aws-lc"
))]
pub(super) use aws_lc::sign_ed25519;
#[cfg(all(
    feature = "test-util",
    not(target_arch = "wasm32"),
    feature = "tls-ring",
    not(feature = "tls-aws-lc")
))]
pub(super) use ring_lib::sign_ed25519;
#[cfg(all(feature = "test-util", target_arch = "wasm32"))]
pub(super) use rust::sign_ed25519;

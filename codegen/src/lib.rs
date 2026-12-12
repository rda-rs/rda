//! The RDA code generator (internal tool, not published).
//!
//! RDA's model types, REST endpoints and gateway events are generated from
//! Discord's official OpenAPI schema. The generator runs on a maintainer's machine
//! and its output is committed; it never runs in a user's build.
//!
//! The pipeline is built in stages:
//!
//! 1. [`lock`]: the schema file is pinned by commit and SHA-256 hash.
//! 2. [`openapi`]: a tolerant reader for the OpenAPI 3.1 subset Discord uses.
//! 3. [`graph`]: the reference graph between schemas and a structural report.
//!
//! Code emission follows in later stages.

pub mod graph;
pub mod lock;
pub mod openapi;

use std::path::{Path, PathBuf};

/// The directory of this package, which contains `spec.lock` and `spec/`.
pub fn package_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Reads `spec.lock` from `dir`, verifies the pinned schema and parses it.
///
/// # Errors
///
/// Fails when the lock is missing or malformed, the schema does not match its
/// hash, or the schema cannot be read.
pub fn load_spec(dir: &Path) -> Result<(lock::SpecLock, openapi::Spec), String> {
    let text = std::fs::read_to_string(dir.join("spec.lock"))
        .map_err(|e| format!("cannot read spec.lock: {e}"))?;
    let lock = lock::SpecLock::parse(&text)?;
    let bytes = lock.read_verified(dir)?;
    let spec = openapi::Spec::read(&bytes)?;
    Ok((lock, spec))
}

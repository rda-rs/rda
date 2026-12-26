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
//!    [`fixes`] first replaces the schemas Discord publishes incomplete.
//! 3. [`graph`]: the reference graph between schemas and a structural report.
//! 4. [`overrides`] and [`naming`]: naming and placement decisions.
//! 5. [`emit`] and [`generate`]: Rust code for the model crate, written to
//!    `crates/rda-model/src/generated/` and committed.
//!
//! [`deprecations`] marks the API Discord has announced to remove.

pub mod deprecations;
pub mod emit;
pub mod endpoint_emit;
pub mod event_emit;
pub mod events;
pub mod fixes;
pub mod generate;
pub mod graph;
pub mod limits;
pub mod lock;
pub mod naming;
pub mod openapi;
pub mod overrides;
pub mod request_emit;
pub mod request_unions;
pub mod samples;
pub mod types;
pub mod unions;
pub mod wire;

use std::path::{Path, PathBuf};

/// The directory of this package, which contains `spec.lock` and `spec/`.
pub fn package_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The workspace root (the parent of this package's directory).
pub fn workspace_root() -> PathBuf {
    let dir = package_dir();
    dir.parent().map_or(dir.clone(), Path::to_path_buf)
}

/// Reads `spec.lock` from `dir`, verifies the pinned schema, applies
/// `schema_fixes.json` and `schema_additions.json`, and parses the result.
///
/// # Errors
///
/// Fails when the lock is missing or malformed, the schema does not match its
/// hash, a fix or an addition no longer applies (see
/// [`fixes::apply`] and [`fixes::add`]), or the schema cannot be
/// read.
pub fn load_spec(dir: &Path) -> Result<(lock::SpecLock, openapi::Spec), String> {
    let text = std::fs::read_to_string(dir.join("spec.lock"))
        .map_err(|e| format!("cannot read spec.lock: {e}"))?;
    let lock = lock::SpecLock::parse(&text)?;
    let bytes = lock.read_verified(dir)?;
    let mut document =
        serde_json::from_slice(&bytes).map_err(|e| format!("the schema is not valid JSON: {e}"))?;
    let fixes = std::fs::read_to_string(dir.join(fixes::FILE))
        .map_err(|e| format!("cannot read {}: {e}", fixes::FILE))?;
    fixes::apply(&mut document, &fixes)?;
    let additions = std::fs::read_to_string(dir.join(fixes::ADDITIONS))
        .map_err(|e| format!("cannot read {}: {e}", fixes::ADDITIONS))?;
    fixes::add(&mut document, &additions)?;
    let spec = openapi::Spec::read_document(&document)?;
    Ok((lock, spec))
}

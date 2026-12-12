//! The spec lock: which Discord OpenAPI schema the generator reads.
//!
//! `spec.lock` pins the vendored schema file to an upstream commit and a SHA-256
//! hash. Generation refuses to run when the file on disk does not match, so the
//! generated code always corresponds to a known, reviewable schema version.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

/// The parsed contents of `spec.lock`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpecLock {
    /// The upstream repository the schema comes from.
    pub source: String,
    /// The upstream commit the vendored file was taken from.
    pub commit: String,
    /// The schema file, relative to the directory that contains `spec.lock`.
    pub file: PathBuf,
    /// The expected SHA-256 hash of the file, as lowercase hex.
    pub sha256: String,
}

impl SpecLock {
    /// Parses the `key = "value"` lines of a lock file. Blank lines and lines
    /// starting with `#` are ignored; unknown keys are rejected so that typos do
    /// not go unnoticed.
    ///
    /// # Errors
    ///
    /// Returns a message naming the line when a line is malformed, a key is
    /// unknown, or a required key is missing.
    pub fn parse(text: &str) -> Result<Self, String> {
        let (mut source, mut commit, mut file, mut sha256) = (None, None, None, None);
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .map(|(k, v)| (k.trim(), v.trim()))
                .and_then(|(k, v)| Some((k, v.strip_prefix('"')?.strip_suffix('"')?)))
                .ok_or_else(|| {
                    format!("spec.lock line {}: expected `key = \"value\"`", number + 1)
                })?;
            let slot = match key {
                "source" => &mut source,
                "commit" => &mut commit,
                "file" => &mut file,
                "sha256" => &mut sha256,
                "date" => continue, // informational only
                other => {
                    return Err(format!(
                        "spec.lock line {}: unknown key `{other}`",
                        number + 1
                    ));
                }
            };
            *slot = Some(value.to_owned());
        }
        let require = |value: Option<String>, key: &str| {
            value.ok_or_else(|| format!("spec.lock: missing `{key}`"))
        };
        Ok(Self {
            source: require(source, "source")?,
            commit: require(commit, "commit")?,
            file: PathBuf::from(require(file, "file")?),
            sha256: require(sha256, "sha256")?.to_ascii_lowercase(),
        })
    }

    /// Reads the schema file named by the lock, relative to `base`, and checks its
    /// hash.
    ///
    /// # Errors
    ///
    /// Returns an error when the file cannot be read or its hash differs from the
    /// one recorded in the lock.
    pub fn read_verified(&self, base: &Path) -> Result<Vec<u8>, String> {
        let path = base.join(&self.file);
        let bytes = std::fs::read(&path)
            .map_err(|e| format!("cannot read the schema at {}: {e}", path.display()))?;
        let actual = sha256_hex(&bytes);
        if actual != self.sha256 {
            return Err(format!(
                "{} does not match spec.lock (expected sha256 {}, found {actual}); \
                 update spec.lock together with the schema",
                path.display(),
                self.sha256
            ));
        }
        Ok(bytes)
    }
}

/// Returns the SHA-256 hash of `bytes` as lowercase hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_lock_file() {
        let lock = SpecLock::parse(
            "# comment\nsource = \"s\"\ncommit = \"c\"\ndate = \"d\"\nfile = \"a/b.json\"\nsha256 = \"AB\"\n",
        )
        .expect("valid lock");
        assert_eq!(lock.file, PathBuf::from("a/b.json"));
        assert_eq!(lock.sha256, "ab");
    }

    #[test]
    fn rejects_unknown_keys_and_missing_fields() {
        assert!(
            SpecLock::parse("colour = \"red\"")
                .unwrap_err()
                .contains("unknown key")
        );
        assert!(
            SpecLock::parse("source = \"s\"")
                .unwrap_err()
                .contains("missing")
        );
    }

    #[test]
    fn hashes_like_sha256sum() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}

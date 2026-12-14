//! Change detection for `rda dev` by polling the project's files.
//!
//! A bot project is small, so listing its sources every half second costs
//! next to nothing, works the same on every platform and file system
//! (network drives and containers included, where change notifications
//! are unreliable), and needs no extra dependency. Only files that can
//! change the build or the bot's settings count: Rust sources, TOML
//! manifests and settings, `Cargo.lock`, Fluent translations and `.env`.
//! The build output (`target`) and hidden folders (`.git`) are skipped, so
//! the bot's own data files never trigger a restart.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The state of the watched files: path to (size, modification time).
pub(crate) type Snapshot = BTreeMap<PathBuf, (u64, Option<SystemTime>)>;

/// File extensions whose changes trigger a rebuild.
const EXTENSIONS: &[&str] = &["rs", "toml", "lock", "ftl"];

/// Folders that are never watched, besides hidden ones.
const SKIPPED_DIRS: &[&str] = &["target", "node_modules"];

/// Whether a change to the file `name` matters.
pub(crate) fn is_watched_file(name: &str) -> bool {
    name == ".env"
        || Path::new(name)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| EXTENSIONS.contains(&extension))
}

/// Whether the folder `name` is looked into.
pub(crate) fn is_watched_dir(name: &str) -> bool {
    !name.starts_with('.') && !SKIPPED_DIRS.contains(&name)
}

/// Lists the watched files under `root`. Entries that cannot be read
/// (removed while listing, no permission) are left out.
pub(crate) fn scan(root: &Path) -> Snapshot {
    let mut snapshot = Snapshot::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if is_watched_dir(&name) {
                    pending.push(entry.path());
                }
            } else if is_watched_file(&name)
                && let Ok(metadata) = entry.metadata()
            {
                snapshot.insert(entry.path(), (metadata.len(), metadata.modified().ok()));
            }
        }
    }
    snapshot
}

/// The files added, removed or modified between two snapshots, in path
/// order.
pub(crate) fn changes(old: &Snapshot, new: &Snapshot) -> Vec<PathBuf> {
    let mut changed: Vec<PathBuf> = new
        .iter()
        .filter(|(path, state)| old.get(*path) != Some(state))
        .map(|(path, _)| path.clone())
        .collect();
    changed.extend(old.keys().filter(|path| !new.contains_key(*path)).cloned());
    changed.sort();
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_build_inputs_are_watched() {
        for name in [
            "main.rs",
            "Cargo.toml",
            "Cargo.lock",
            "rda.toml",
            "main.ftl",
            ".env",
        ] {
            assert!(is_watched_file(name), "{name}");
        }
        for name in ["bot.redb", "notes.md", ".env.example", "README", "out.log"] {
            assert!(!is_watched_file(name), "{name}");
        }
        for name in ["src", "locales", "data", "commands"] {
            assert!(is_watched_dir(name), "{name}");
        }
        for name in ["target", ".git", ".github", "node_modules"] {
            assert!(!is_watched_dir(name), "{name}");
        }
    }

    #[test]
    fn changes_lists_added_removed_and_modified_files() {
        let entry = |path: &str, size| (PathBuf::from(path), (size, None));
        let old: Snapshot = [entry("a.rs", 1), entry("b.rs", 2), entry("c.rs", 3)].into();
        let new: Snapshot = [entry("a.rs", 1), entry("b.rs", 5), entry("d.rs", 4)].into();
        assert_eq!(
            changes(&old, &new),
            [PathBuf::from("b.rs"), "c.rs".into(), "d.rs".into()]
        );
        assert!(changes(&new, &new).is_empty());
    }
}

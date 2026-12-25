//! Change detection for `rda dev` by polling the project's files.
//!
//! A bot project is small, so listing its sources every half second costs
//! next to nothing, works the same on every platform and file system
//! (network drives and containers included, where change notifications
//! are unreliable), and needs no extra dependency. Only files that can
//! change the build or the bot's settings count: Rust sources, TOML
//! manifests and settings, `Cargo.lock`, Fluent translations, SQL files
//! (migrations and queries the bot embeds), `.env` and `.dev.vars`.
//! The build output (`target`) and hidden folders (`.git`) are skipped, so
//! the bot's own data files never trigger a restart. Kinds a bot may write
//! itself, such as JSON, are not watched for the same reason; the user
//! names those that matter with `--watch`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The state of the watched files: path to (size, modification time).
pub(crate) type Snapshot = BTreeMap<PathBuf, (u64, Option<SystemTime>)>;

/// File extensions whose changes trigger a rebuild.
const EXTENSIONS: &[&str] = &["rs", "toml", "lock", "ftl", "sql"];

/// The files with the bot's variables: `.env`, and `.dev.vars` in a
/// Cloudflare Workers project.
pub(crate) const ENV_FILES: &[&str] = &[".env", ".dev.vars"];

/// Folders that are never watched, besides hidden ones.
const SKIPPED_DIRS: &[&str] = &["target", "node_modules"];

/// Whether a change to the file `name` matters.
pub(crate) fn is_watched_file(name: &str) -> bool {
    ENV_FILES.contains(&name)
        || Path::new(name)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| EXTENSIONS.contains(&extension))
}

/// Whether the folder `name` is looked into.
pub(crate) fn is_watched_dir(name: &str) -> bool {
    !name.starts_with('.') && !SKIPPED_DIRS.contains(&name)
}

/// Lists the watched files under `root`, and those the user named: the
/// files of `extra`, and every file in its folders. Entries that cannot be
/// read (removed while listing, no permission) are left out.
pub(crate) fn scan(root: &Path, extra: &[PathBuf]) -> Snapshot {
    let mut snapshot = Snapshot::new();
    list(root, is_watched_file, &mut snapshot);
    for path in extra {
        match std::fs::metadata(path) {
            Ok(metadata) if metadata.is_dir() => list(path, |_| true, &mut snapshot),
            Ok(metadata) => {
                snapshot.insert(path.clone(), (metadata.len(), metadata.modified().ok()));
            }
            Err(_) => {}
        }
    }
    snapshot
}

/// Adds the files under `root` whose name `wanted` accepts.
fn list(root: &Path, wanted: impl Fn(&str) -> bool, snapshot: &mut Snapshot) {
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
            } else if wanted(&name)
                && let Ok(metadata) = entry.metadata()
            {
                snapshot.insert(entry.path(), (metadata.len(), metadata.modified().ok()));
            }
        }
    }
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
            ".dev.vars",
            "0001_init.sql",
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
    fn files_and_folders_named_by_the_user_are_watched_too() {
        let root = std::env::temp_dir().join(format!("rda-dev-watch-{}", std::process::id()));
        std::fs::create_dir_all(root.join("texts")).unwrap();
        for name in ["main.rs", "words.json", "other.json", "texts/help.md"] {
            std::fs::write(root.join(name), "").unwrap();
        }
        let names =
            |extra: &[PathBuf]| -> Vec<PathBuf> { scan(&root, extra).into_keys().collect() };
        assert_eq!(names(&[]), [root.join("main.rs")]);
        let extra = [root.join("words.json"), root.join("texts"), root.join("no")];
        assert_eq!(
            names(&extra),
            [
                root.join("main.rs"),
                root.join("texts").join("help.md"),
                root.join("words.json")
            ]
        );
        std::fs::remove_dir_all(&root).unwrap();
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

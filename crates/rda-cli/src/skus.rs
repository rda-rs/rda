//! `rda skus pull`: writes the application's SKUs into the lock file
//! `skus.lock`, which `rda::include_skus!` turns into named constants.
//!
//! The file's format is `rda_model::sku_lock`'s: `NAME = ID KIND` per
//! line. Pulling again keeps the names already in the file (they may have
//! been edited), adds new SKUs under a name made from their Discord name
//! and drops SKUs Discord no longer lists. `--check` writes nothing and
//! fails while the file names a SKU that no longer exists or changed its
//! kind, for CI.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use rda_http::client::Http;
use rda_model::id::ApplicationId;
use rda_model::monetization::{Sku, SkuKind};
use rda_model::sku_lock::{self, LockedSku};

use crate::args::Args;
use crate::{EXIT_DRIFT, EXIT_FAILED, EXIT_OK, Streams, rest, usage_error};

/// The help text of `rda skus`.
pub(crate) const USAGE: &str = "\
Usage: rda skus pull [OPTIONS]

Write the application's SKUs into skus.lock, one `NAME = ID KIND` line
each, for `rda::include_skus!`. Names already in the file are kept, so
they can be edited; new SKUs get a name made from their Discord name, and
SKUs Discord no longer lists are removed. Subscription groups are left
out: use the subscription SKU itself.

With --check nothing is written: the command fails while the file names
a SKU that no longer exists or changed its kind (run it in CI).

The token comes from RDA_TOKEN, RDA_TOKEN_FILE or DISCORD_TOKEN, in the
environment or .env; the application from RDA_APPLICATION_ID or the token.

Options:
  --file <FILE>   The lock file (default: skus.lock)
  --check         Compare the file with Discord's SKUs instead of writing
  -h, --help      Show this help

Exit codes: 0 when written or up to date, 1 when the request failed or the
file is missing or unreadable, 2 for a wrong command line, 3 when --check
found a stale file.";

/// The default lock file.
const FILE: &str = "skus.lock";

/// The first line of a written lock file.
const HEADER: &str = "# Written by `rda skus pull` from Discord's SKU list; edit names only.\n";

/// Runs `rda skus <args>` and returns the exit code.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    let args = match Args::parse(args, &["--check"], &["--file"]) {
        Ok(args) if args.help => {
            let _ = writeln!(streams.out, "{USAGE}");
            return EXIT_OK;
        }
        Ok(args) => args,
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    if let Err(message) = args.at_most(1) {
        return usage_error(streams, USAGE, &message);
    }
    match args.positionals.first().and_then(|arg| arg.to_str()) {
        Some("pull") => {}
        Some(other) => {
            return usage_error(streams, USAGE, &format!("unknown skus command `{other}`"));
        }
        None => return usage_error(streams, USAGE, "missing the skus command: pull"),
    }
    let path = PathBuf::from(args.value("--file").unwrap_or(FILE));
    // Read before asking Discord: a malformed file is reported (and never
    // overwritten) without a request.
    let lock = match read(&path) {
        Ok(lock) => lock,
        Err(message) => {
            let _ = writeln!(streams.err, "error: {message}");
            return EXIT_FAILED;
        }
    };
    let check = args.flag("--check");
    rest::run(streams, async |http, application, streams| {
        let skus = match list(&http, application).await {
            Ok(skus) => skus,
            Err(message) => {
                let _ = writeln!(streams.err, "error: {message}");
                return EXIT_FAILED;
            }
        };
        if check {
            check_lock(&path, lock.as_deref(), &skus, streams)
        } else {
            pull(&path, lock.as_deref().unwrap_or_default(), &skus, streams)
        }
    })
}

/// The lock file at `path`; `None` when there is none.
fn read(path: &Path) -> Result<Option<Vec<LockedSku>>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => sku_lock::parse(&text)
            .map(Some)
            .map_err(|error| format!("{}: {error}; fix or delete the file", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("cannot read {}: {error}", path.display())),
    }
}

/// The application's SKUs.
async fn list(http: &Http, application: ApplicationId) -> Result<Vec<Sku>, String> {
    http.api()
        .list_skus(application)
        .await
        .map_err(|error| format!("cannot read the SKUs: {error}"))
}

/// The lock file word for a kind the lock holds.
fn kind_word(kind: SkuKind) -> Option<&'static str> {
    match kind {
        SkuKind::Durable => Some("durable"),
        SkuKind::Consumable => Some("consumable"),
        SkuKind::Subscription => Some("subscription"),
        _ => None,
    }
}

/// The new lock: Discord's SKUs in the order `sku_lock::render` gives
/// them, with the names of `previous` kept for the SKUs it already has.
/// A new SKU whose generated name is taken gets the suffix `_2`, `_3`, ….
fn merge(previous: &[LockedSku], skus: &[Sku]) -> Result<Vec<(String, u64, SkuKind)>, String> {
    let fresh = sku_lock::parse(&sku_lock::render(skus))
        .map_err(|error| format!("cannot name Discord's SKUs: {error}"))?;
    let kept = |id| previous.iter().find(|locked| locked.id == id);
    let mut used: Vec<String> = fresh
        .iter()
        .filter_map(|sku| kept(sku.id).map(|locked| locked.name.clone()))
        .collect();
    let mut lines = Vec::with_capacity(fresh.len());
    for sku in &fresh {
        let name = match kept(sku.id) {
            Some(locked) => locked.name.clone(),
            None => {
                // `render` named it without knowing the kept names.
                let base = sku_lock::constant_name(
                    skus.iter()
                        .find(|discord| discord.id == sku.id)
                        .map_or("", |discord| discord.name.as_str()),
                );
                let mut name = base.clone();
                let mut n = 2;
                while used.contains(&name) {
                    name = format!("{base}_{n}");
                    n += 1;
                }
                used.push(name.clone());
                name
            }
        };
        lines.push((name, sku.id.get(), sku.kind));
    }
    Ok(lines)
}

/// Writes the merged lock to `path` and prints what changed.
fn pull(path: &Path, previous: &[LockedSku], skus: &[Sku], streams: &mut Streams<'_>) -> u8 {
    let lines = match merge(previous, skus) {
        Ok(lines) => lines,
        Err(message) => {
            let _ = writeln!(streams.err, "error: {message}");
            return EXIT_FAILED;
        }
    };
    let mut changes = Vec::new();
    for (name, id, kind) in &lines {
        match previous.iter().find(|locked| locked.id.get() == *id) {
            None => changes.push(format!("  + {name}  (SKU {id})")),
            Some(locked) if locked.kind != *kind => {
                changes.push(format!(
                    "  ~ {name}  (now {})",
                    kind_word(*kind).unwrap_or("?")
                ));
            }
            Some(_) => {}
        }
    }
    for locked in previous {
        if !lines.iter().any(|(_, id, _)| *id == locked.id.get()) {
            changes.push(format!(
                "  - {}  (SKU {}, no longer listed)",
                locked.name, locked.id
            ));
        }
    }
    let exists = path.exists();
    if exists && changes.is_empty() {
        let _ = writeln!(streams.out, "{} is up to date.", path.display());
        return EXIT_OK;
    }
    let mut text = String::from(HEADER);
    for (name, id, kind) in &lines {
        text.push_str(&format!(
            "{name} = {id} {}\n",
            kind_word(*kind).unwrap_or("?")
        ));
    }
    if let Err(error) = std::fs::write(path, text) {
        let _ = writeln!(
            streams.err,
            "error: cannot write {}: {error}",
            path.display()
        );
        return EXIT_FAILED;
    }
    let _ = writeln!(
        streams.out,
        "Wrote {} SKU(s) to {}.",
        lines.len(),
        path.display()
    );
    for change in changes {
        let _ = writeln!(streams.out, "{change}");
    }
    EXIT_OK
}

/// Compares the lock with Discord's SKUs; fails when it is missing or
/// stale. SKUs the lock does not name are listed but do not fail.
fn check_lock(
    path: &Path,
    lock: Option<&[LockedSku]>,
    skus: &[Sku],
    streams: &mut Streams<'_>,
) -> u8 {
    let Some(lock) = lock else {
        let _ = writeln!(
            streams.err,
            "error: {} does not exist; create it with `rda skus pull`",
            path.display()
        );
        return EXIT_FAILED;
    };
    let problems = sku_lock::check(lock, skus);
    let unnamed: Vec<&Sku> = skus
        .iter()
        .filter(|sku| kind_word(sku.kind).is_some())
        .filter(|sku| !lock.iter().any(|locked| locked.id == sku.id))
        .collect();
    for sku in &unnamed {
        let _ = writeln!(
            streams.out,
            "note: SKU {} (\"{}\") is not in {}",
            sku.id,
            sku.name,
            path.display()
        );
    }
    if problems.is_empty() {
        let _ = writeln!(streams.out, "{} matches Discord's SKUs.", path.display());
        return EXIT_OK;
    }
    for problem in &problems {
        let _ = writeln!(streams.err, "error: {}: {problem}", path.display());
    }
    let _ = writeln!(
        streams.err,
        "Update the file with `rda skus pull` and fix the code that uses the removed names."
    );
    EXIT_DRIFT
}

#[cfg(test)]
mod tests;

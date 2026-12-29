//! The layer order inside `rda-model`.
//!
//! `rda-model` is one crate, but its modules keep a layer order so the crate
//! can later be split into smaller crates without breaking anything:
//!
//! 1. **Core:** hand-written primitives (`id`, `str`, `timestamp`, ...).
//! 2. **Base:** the central entities and everything they reach (`user`,
//!    `guild`, `channel`, `message`, `component`, `interaction`,
//!    `application`). Base modules may use each other.
//! 3. **Domain groups:** independent areas that use only core and base
//!    (`automod`, `scheduled_event`, ...). A domain group never uses another
//!    domain group.
//! 4. **Glue:** modules that combine domain groups (`audit_log`, `invite`).
//! 5. **Events:** the gateway, whose events carry types of every layer.
//!
//! A module may use modules of lower layers; core, base and events modules may
//! also use modules of their own layer. The check scans each source file for
//! `crate::<module>` paths, which is how generated code refers to every type.

use std::collections::BTreeSet;
use std::path::Path;

/// A layer of the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Layer {
    Core,
    Base,
    Domain,
    Glue,
    Events,
}

/// Every module of `rda-model` and its layer. A new module must be added here.
pub(crate) const MODEL_LAYERS: &[(&str, Layer)] = &[
    ("cdn", Layer::Core),
    ("color", Layer::Core),
    ("de", Layer::Core),
    ("decode", Layer::Core),
    ("digits", Layer::Core),
    ("fill", Layer::Core),
    ("format", Layer::Core),
    ("id", Layer::Core),
    ("image_hash", Layer::Core),
    ("json", Layer::Core),
    ("limits", Layer::Core),
    ("flags", Layer::Core),
    ("patch", Layer::Core),
    ("permissions", Layer::Core),
    ("raw", Layer::Core),
    ("secret", Layer::Core),
    ("str", Layer::Core),
    ("timestamp", Layer::Core),
    // IDs, permissions and times in the queries of sqlx.
    ("sqlx_09", Layer::Core),
    ("unknown", Layer::Core),
    ("utils", Layer::Core),
    ("wire", Layer::Core),
    ("application", Layer::Base),
    ("channel", Layer::Base),
    ("component", Layer::Base),
    ("guild", Layer::Base),
    ("interaction", Layer::Base),
    ("message", Layer::Base),
    ("user", Layer::Base),
    ("automod", Layer::Domain),
    ("command", Layer::Domain),
    ("lobby", Layer::Domain),
    ("monetization", Layer::Domain),
    ("oauth", Layer::Domain),
    ("scheduled_event", Layer::Domain),
    ("voice", Layer::Domain),
    ("webhook", Layer::Domain),
    ("audit_log", Layer::Glue),
    ("command_lock", Layer::Glue),
    ("sku_lock", Layer::Glue),
    // Gateway events use every area, glue included (audit log entries,
    // invites, ...).
    ("gateway", Layer::Events),
    // Reads the lengths of time that Discord sends as numbers, of objects of
    // every area.
    ("durations", Layer::Events),
    // The generated part of `gateway`: events, intents and keys.
    ("gateway_events", Layer::Events),
    // `gateway::voice`, the voice backend traits (they carry voice states
    // and `VOICE_SERVER_UPDATE`).
    ("gateway_voice", Layer::Events),
    // `gateway::ActivityButton`, the buttons of presence activities.
    ("gateway_activity", Layer::Events),
    // `gateway::RateLimitMetadata`, the metadata of `RATE_LIMITED`.
    ("gateway_rate_limit", Layer::Events),
    // `gateway::GatewayCloseCode`, why Discord closed a connection.
    ("gateway_close", Layer::Events),
    // `gateway::DedupKey`, the key of a repeated event.
    ("gateway_dedup", Layer::Events),
    ("invite", Layer::Glue),
];

/// Files that tie the crate together and may use every module.
const CRATE_GLUE: &[&str] = &["lib", "generated/mod", "generated/from_json"];

/// Files that belong to a higher layer than their module: they would move there
/// if the crate were split, and nothing below may need them.
const FILE_LAYERS: &[(&str, Layer)] = &[
    // The channel's part of a permission computation.
    ("permissions/compute", Layer::Base),
    // Give the event the same readers as the entry.
    ("audit_log/changes", Layer::Events),
    ("audit_log/target", Layer::Events),
    // Gives the event the same parts as the message.
    ("message/parts", Layer::Events),
];

fn layer_of(module: &str) -> Option<Layer> {
    MODEL_LAYERS
        .iter()
        .find(|(name, _)| *name == module)
        .map(|(_, layer)| *layer)
}

/// The modules a source file refers to through `crate::<module>` paths.
pub(crate) fn referenced_modules(source: &str) -> BTreeSet<String> {
    source
        .match_indices("crate::")
        .map(|(index, prefix)| {
            source[index + prefix.len()..]
                .chars()
                .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
                .collect::<String>()
        })
        .filter(|module| !module.is_empty() && module != "generated")
        .collect()
}

/// Checks one module's references against the layer order. `module` is the
/// module the file belongs to.
pub(crate) fn check_module(module: &str, source: &str) -> Vec<String> {
    let Some(layer) = layer_of(module) else {
        return vec![format!(
            "rda-model module `{module}` has no layer; add it to MODEL_LAYERS in xtask"
        )];
    };
    check_at(module, layer, source)
}

/// [`check_module`] for a file of `module` in `layer`.
fn check_at(module: &str, layer: Layer, source: &str) -> Vec<String> {
    referenced_modules(source)
        .into_iter()
        .filter_map(|target| {
            let Some(target_layer) = layer_of(&target) else {
                return Some(format!(
                    "rda-model `{module}` refers to unknown module `{target}`"
                ));
            };
            let allowed = target == module
                || target_layer < layer
                || (target_layer == layer
                    && matches!(layer, Layer::Core | Layer::Base | Layer::Events));
            (!allowed).then(|| {
                format!(
                    "rda-model `{module}` ({layer:?}) must not use `{target}` ({target_layer:?}); \
                     move the type to a lower module or this one to a higher layer"
                )
            })
        })
        .collect()
}

/// The path of a source file without its extension, with `/`.
fn key_of(path: &Path) -> String {
    let path = path.with_extension("");
    let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
    parts.join("/")
}

/// The module that the file `key` belongs to: the files of a folder to the
/// module of that name, generated ones to that of their own name.
fn module_of(key: &str) -> &str {
    let key = key.strip_prefix("generated/").unwrap_or(key);
    key.split('/').next().unwrap_or(key)
}

/// Checks every source file of the crate at `src`.
pub(crate) fn check_model(src: &Path) -> Result<Vec<String>, String> {
    let mut violations = Vec::new();
    let mut directories = vec![src.to_path_buf()];
    while let Some(directory) = directories.pop() {
        let entries =
            std::fs::read_dir(&directory).map_err(|e| format!("{}: {e}", directory.display()))?;
        for entry in entries {
            let path = entry
                .map_err(|e| format!("{}: {e}", directory.display()))?
                .path();
            if path.is_dir() {
                directories.push(path);
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            let key = key_of(path.strip_prefix(src).unwrap_or(&path));
            // Tests may use what they like.
            if CRATE_GLUE.contains(&key.as_str()) || key.ends_with("/tests") {
                continue;
            }
            let source =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let source = source.split("#[cfg(test)]").next().unwrap_or_default();
            let module = module_of(&key);
            violations.extend(match FILE_LAYERS.iter().find(|(file, _)| *file == key) {
                Some((_, layer)) => check_at(module, *layer, source),
                None => check_module(module, source),
            });
        }
    }
    violations.sort();
    violations.dedup();
    Ok(violations)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_module_paths() {
        let source = "use crate::str::Str; fn f(x: crate::id::Id<crate::id::marker::UserMarker>) {} crate::generated::x";
        let modules: Vec<String> = referenced_modules(source).into_iter().collect();
        assert_eq!(modules, ["id", "str"]);
    }

    #[test]
    fn lower_and_same_base_layer_are_allowed() {
        assert!(
            check_module(
                "message",
                "crate::str::Str crate::user::User crate::message::X"
            )
            .is_empty()
        );
        assert!(check_module("automod", "crate::user::User").is_empty());
        assert!(check_module("invite", "crate::scheduled_event::ScheduledEvent").is_empty());
    }

    #[test]
    fn upward_and_cross_domain_uses_are_reported() {
        let violations = check_module("guild", "crate::automod::Rule");
        assert_eq!(violations.len(), 1, "{violations:?}");
        assert!(violations[0].contains("must not use `automod`"));
        assert_eq!(check_module("automod", "crate::webhook::Webhook").len(), 1);
        assert_eq!(check_module("str", "crate::user::User").len(), 1);
    }

    #[test]
    fn files_of_a_folder_belong_to_its_module() {
        for (path, module) in [
            ("user.rs", "user"),
            ("utils/args/value.rs", "utils"),
            ("generated/user.rs", "user"),
            ("raw/mod.rs", "raw"),
        ] {
            assert_eq!(module_of(&key_of(Path::new(path))), module);
        }
    }

    #[test]
    fn the_model_keeps_its_layers() {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/rda-model/src");
        assert_eq!(check_model(&src).unwrap(), Vec::<String>::new());
        for (file, _) in FILE_LAYERS {
            assert!(src.join(format!("{file}.rs")).is_file(), "{file}");
        }
    }

    #[test]
    fn unknown_modules_are_reported() {
        assert_eq!(check_module("new_area", "").len(), 1);
        assert_eq!(check_module("user", "crate::mystery::X").len(), 1);
    }
}

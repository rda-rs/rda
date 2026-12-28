//! `deprecations.toml`: Discord's deprecation schedule, turned into
//! `#[deprecated]` attributes on the generated API.
//!
//! The OpenAPI document carries no `deprecated` markers, so removals Discord
//! announces (in its changelog or the `@deprecated` markers of
//! discord-api-types) are written down by hand, one `[[deprecation]]` entry
//! each:
//!
//! ```toml
//! [[deprecation]]
//! item = "MessageCreateRequest.sticker_ids"   # or an operation ID
//! since = "2026-11-01"                        # optional: when Discord announced it
//! removal = "2027-03-01"                      # optional: when Discord removes it
//! link = "https://discord.com/developers/docs/change-log#..."
//! replacement = "stickers"                    # optional
//! ```
//!
//! An `item` is either an operation ID (the endpoint method of `Api` and its
//! request builder are marked) or `Schema.field` of a request body (its
//! setter is marked). Every item must exist in the pinned schema, so a stale
//! entry fails generation instead of being ignored.
//!
//! Besides the attribute, the generated code reports a use at runtime: a
//! deprecated endpoint method calls `Http::deprecated_use` when it is
//! called, and the endpoint whose body schema has deprecated fields asks
//! the body (`note_deprecated`) which of them are set before sending it.
//! The client logs a warning once per item and counts every use in the
//! `deprecated_usage_total{item}` metric. Fields of objects nested inside
//! a body are marked at compile time only.

use std::collections::BTreeMap;
use std::path::Path;

use proc_macro2::TokenStream;
use quote::quote;
use serde::Deserialize;

use crate::openapi::{Schema, Spec};

/// One announced removal.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deprecation {
    /// An operation ID or a request body's `Schema.field`.
    pub item: String,
    /// When Discord announced the deprecation (`YYYY-MM-DD`), if its
    /// changelog says so.
    #[serde(default)]
    pub since: Option<String>,
    /// When Discord removes the item (`YYYY-MM-DD`), if it has said so.
    #[serde(default)]
    pub removal: Option<String>,
    /// The announcement.
    pub link: String,
    /// What to use instead, if anything.
    #[serde(default)]
    pub replacement: Option<String>,
}

impl Deprecation {
    /// The note of the attribute: `Discord: removal <date> · use <X> · <link>`,
    /// or `deprecated by Discord · …` without a date.
    pub fn note(&self) -> String {
        let mut note = match &self.removal {
            Some(removal) => format!("Discord: removal {removal}"),
            None => "deprecated by Discord".to_owned(),
        };
        if let Some(replacement) = &self.replacement {
            note.push_str(&format!(" · use {replacement}"));
        }
        note.push_str(&format!(" · {}", self.link));
        note
    }
}

/// The contents of `deprecations.toml`, by item.
#[derive(Clone, Debug, Default)]
pub struct Deprecations {
    by_item: BTreeMap<String, Deprecation>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    deprecation: Vec<Deprecation>,
}

impl Deprecations {
    /// Reads `deprecations.toml` from `dir`; a missing file is empty.
    ///
    /// # Errors
    ///
    /// When the file cannot be read or parsed, or names an item twice.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = dir.join("deprecations.toml");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Parses the text of `deprecations.toml`.
    ///
    /// # Errors
    ///
    /// When the text is not valid or names an item twice.
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: File = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut by_item = BTreeMap::new();
        for entry in file.deprecation {
            let item = entry.item.clone();
            if by_item.insert(item.clone(), entry).is_some() {
                return Err(format!("`{item}` is listed twice"));
            }
        }
        Ok(Self { by_item })
    }

    /// Checks that every item names an operation or a request body field of
    /// `spec`.
    ///
    /// # Errors
    ///
    /// One line per item that does not exist.
    pub fn check(&self, spec: &Spec) -> Result<(), String> {
        let missing: Vec<String> = self
            .by_item
            .keys()
            .filter(|item| !exists(spec, item))
            .map(|item| format!("deprecations.toml: `{item}` is no operation ID or `Schema.field`"))
            .collect();
        if missing.is_empty() {
            Ok(())
        } else {
            Err(missing.join("\n"))
        }
    }

    /// The entry for `item`, if it is deprecated.
    pub fn get(&self, item: &str) -> Option<&Deprecation> {
        self.by_item.get(item)
    }

    /// The statement that reports a use of `item` to the client `http` (an
    /// expression of type `&Http`) at runtime, or nothing when `item` is not
    /// deprecated. The report names it `rust`, as it is called in the
    /// generated code.
    pub fn record(&self, item: &str, rust: &str, http: &TokenStream) -> TokenStream {
        let Some(entry) = self.by_item.get(item) else {
            return TokenStream::new();
        };
        let Deprecation {
            item: _,
            since,
            removal,
            link,
            replacement,
        } = entry;
        let replacement = match replacement {
            Some(replacement) => quote! { Some(#replacement) },
            None => quote! { None },
        };
        let since = match since {
            Some(since) => quote! { Some(#since) },
            None => quote! { None },
        };
        let removal = match removal {
            Some(removal) => quote! { Some(#removal) },
            None => quote! { None },
        };
        quote! {
            #http.deprecated_use(&crate::deprecation::Deprecated {
                item: #rust,
                since: #since,
                removal: #removal,
                replacement: #replacement,
                link: #link,
            });
        }
    }

    /// The `#[deprecated]` attribute for `item`, or nothing.
    ///
    /// The attribute has no `since`: Rust reads it as the version of the
    /// crate that deprecated the item (and Clippy requires a semver
    /// version), while `since` here is Discord's announcement date. The
    /// runtime warning reports that date.
    pub fn attribute(&self, item: &str) -> TokenStream {
        match self.by_item.get(item) {
            Some(entry) => {
                let note = entry.note();
                quote! { #[deprecated(note = #note)] }
            }
            None => TokenStream::new(),
        }
    }
}

/// Whether `item` is an operation ID or `Schema.field` of an object schema.
fn exists(spec: &Spec, item: &str) -> bool {
    if spec.operations.iter().any(|operation| operation.id == item) {
        return true;
    }
    let Some((schema, field)) = item.split_once('.') else {
        return false;
    };
    matches!(
        spec.schemas.get(schema),
        Some(Schema::Object { properties, .. }) if properties.iter().any(|(name, _)| name == field)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: &str = r#"
[[deprecation]]
item = "get_thing"
since = "2026-11-01"
removal = "2027-03-01"
link = "https://example.com/change"
replacement = "get_other_thing"
"#;

    #[test]
    fn makes_the_attribute_with_the_note() {
        let deprecations = Deprecations::parse(ENTRY).unwrap();
        let attribute = deprecations.attribute("get_thing").to_string();
        assert!(!attribute.contains("since"), "{attribute}");
        assert!(
            attribute.contains(
                "Discord: removal 2027-03-01 · use get_other_thing · https://example.com/change"
            ),
            "{attribute}"
        );
        assert!(deprecations.attribute("other").is_empty());
    }

    #[test]
    fn records_a_use_with_every_detail() {
        let deprecations = Deprecations::parse(ENTRY).unwrap();
        let http = quote! { self.http };
        let record = deprecations
            .record("get_thing", "get_one_thing", &http)
            .to_string();
        for part in [
            "self . http . deprecated_use",
            "item : \"get_one_thing\"",
            "since : Some (\"2026-11-01\")",
            "removal : Some (\"2027-03-01\")",
            "replacement : Some (\"get_other_thing\")",
            "link : \"https://example.com/change\"",
        ] {
            assert!(record.contains(part), "{part} in {record}");
        }
        assert!(deprecations.record("other", "other", &http).is_empty());

        let without =
            Deprecations::parse(&ENTRY.replace("replacement = \"get_other_thing\"", "")).unwrap();
        let record = without.record("get_thing", "get_thing", &http).to_string();
        assert!(record.contains("replacement : None"), "{record}");
    }

    #[test]
    fn rejects_duplicates_and_unknown_keys() {
        assert!(Deprecations::parse(&format!("{ENTRY}{ENTRY}")).is_err());
        assert!(Deprecations::parse("[[deprecation]]\nitem = \"a\"\nwhen = \"b\"\n").is_err());
        assert!(Deprecations::parse("").unwrap().by_item.is_empty());
    }
}

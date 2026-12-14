//! Known fields: unknown object keys that were already seen and accepted.
//!
//! Discord sends keys its published API description does not document. With
//! `retain-unknown` every one of them is drift, so a run could never pass.
//! The baseline in `known-fields.txt` (next to `Cargo.toml`) lists the keys
//! already seen as `Type.field`; a matching unknown field is reported as
//! information and does not fail the run. Only keys that are new since the
//! list was written still fail, which is what a contract check is for.
//!
//! Only [`DriftKind::UnknownField`] is matched: an unknown enum value, union
//! shape or event, and a parse failure, always fail.

use std::collections::BTreeSet;

use crate::drift::{Drift, DriftKind};

/// The baseline compiled into the binary.
const BUILTIN: &str = include_str!("../known-fields.txt");

/// A set of accepted unknown fields, keyed by model type and key.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KnownFields {
    fields: BTreeSet<(String, String)>,
}

impl KnownFields {
    /// The baseline shipped with the contract bot (`known-fields.txt`).
    ///
    /// # Panics
    ///
    /// When the shipped file does not parse; a unit test keeps it valid.
    pub fn builtin() -> Self {
        Self::parse(BUILTIN).unwrap_or_else(|error| panic!("known-fields.txt: {error}"))
    }

    /// Parses a baseline: one `Type.field` per line, by the model type that
    /// received the key and the key itself. Blank lines and lines starting
    /// with `#` are ignored; surrounding whitespace is trimmed.
    ///
    /// # Errors
    ///
    /// When a line is not `Type.field` (no dot, or an empty side), with the
    /// line number.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut fields = BTreeSet::new();
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            match line.split_once('.') {
                Some((type_name, field)) if !type_name.is_empty() && !field.is_empty() => {
                    fields.insert((type_name.to_owned(), field.to_owned()));
                }
                _ => {
                    return Err(format!(
                        "line {}: expected `Type.field`, found `{line}`",
                        index + 1
                    ));
                }
            }
        }
        Ok(Self { fields })
    }

    /// Whether `drift` is an unknown field listed in the baseline. The path
    /// where it was found does not matter: the same type can appear in many
    /// places (a `User` as an author, an owner, a bot).
    pub fn covers(&self, drift: &Drift) -> bool {
        drift.kind == DriftKind::UnknownField
            && self
                .fields
                .contains(&(drift.type_name.clone(), drift.name.clone()))
    }

    /// The number of listed fields.
    pub fn len(&self) -> usize {
        self.fields.len()
    }

    /// Whether nothing is listed.
    pub fn is_empty(&self) -> bool {
        self.fields.is_empty()
    }
}

/// The baseline line that would accept `drift`.
pub fn baseline_line(drift: &Drift) -> String {
    format!("{}.{}", drift.type_name, drift.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(type_name: &str, path: &str, name: &str) -> Drift {
        Drift {
            kind: DriftKind::UnknownField,
            source: "GET /users/@me".to_owned(),
            type_name: type_name.to_owned(),
            path: path.to_owned(),
            name: name.to_owned(),
            detail: "string".to_owned(),
        }
    }

    #[test]
    fn the_shipped_baseline_parses() {
        assert!(!KnownFields::builtin().is_empty());
    }

    #[test]
    fn a_listed_field_is_covered_wherever_it_appears() {
        let known = KnownFields::parse("# comment\n\nUser.clan\n").unwrap();
        assert_eq!(known.len(), 1);
        assert!(known.covers(&field("User", "", "clan")));
        assert!(known.covers(&field("User", "author", "clan")));
        assert!(!known.covers(&field("User", "", "banner_color")));
        assert!(!known.covers(&field("Member", "", "clan")));
    }

    #[test]
    fn only_unknown_fields_are_covered() {
        let known = KnownFields::parse("Message.type").unwrap();
        let mut value = field("Message", "", "type");
        value.kind = DriftKind::UnknownValue;
        assert!(!known.covers(&value));
    }

    #[test]
    fn a_malformed_line_is_rejected_with_its_number() {
        let error = KnownFields::parse("User.clan\nclan\n").unwrap_err();
        assert!(error.starts_with("line 2:"), "{error}");
        assert!(KnownFields::parse(".clan").is_err());
        assert!(KnownFields::parse("User.").is_err());
    }

    #[test]
    fn the_line_for_a_finding_round_trips() {
        let drift = field("User", "bot", "clan");
        let known = KnownFields::parse(&baseline_line(&drift)).unwrap();
        assert!(known.covers(&drift));
    }
}

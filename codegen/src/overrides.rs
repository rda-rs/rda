//! `overrides.toml`: naming and placement decisions layered on top of the schema.

use std::collections::BTreeMap;
use std::path::Path;

use serde::Deserialize;

/// The parsed contents of `overrides.toml`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overrides {
    /// Schema name to Rust type name, for names the automatic cleanup gets wrong.
    #[serde(default)]
    pub rename: BTreeMap<String, String>,
    /// Variant names keyed by `Schema.TITLE`, for titles that do not give a usable
    /// name (such as `UNKNOWN`, which is reserved).
    #[serde(default)]
    pub variant: BTreeMap<String, String>,
    /// Enum constants missing from the schema.
    #[serde(default)]
    pub extra_variant: Vec<ExtraVariant>,
    /// Which public module each schema belongs to.
    #[serde(default)]
    pub domain: Domains,
}

/// An enum constant the schema is missing.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtraVariant {
    /// The enum schema.
    pub schema: String,
    /// The constant's title, as Discord's documentation writes it.
    pub title: String,
    /// The constant's value.
    pub value: serde_json::Value,
    /// The description from the documentation.
    pub description: String,
    /// Where the constant is documented.
    pub source: String,
}

/// Placement rules for generated types.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Domains {
    /// Schema name to module, checked first.
    #[serde(default)]
    pub exact: BTreeMap<String, String>,
    /// Prefix rules, checked in order.
    #[serde(default)]
    pub rule: Vec<DomainRule>,
}

/// One prefix rule: schemas whose name starts with `prefix` go to `module`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainRule {
    /// The schema-name prefix.
    pub prefix: String,
    /// The target module.
    pub module: String,
}

impl Overrides {
    /// Reads `overrides.toml` from `dir`.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or is not valid for this schema of
    /// overrides (unknown keys are rejected).
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = dir.join("overrides.toml");
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The module a schema belongs to, or `None` when no entry or rule matches.
    pub fn domain_of(&self, schema: &str) -> Option<&str> {
        if let Some(module) = self.domain.exact.get(schema) {
            return Some(module);
        }
        self.domain
            .rule
            .iter()
            .find(|rule| schema.starts_with(&rule.prefix))
            .map(|rule| rule.module.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_entries_win_over_rules() {
        let overrides: Overrides = toml::from_str(
            "[domain.exact]\nMessageSpecial = \"channel\"\n\
             [[domain.rule]]\nprefix = \"Message\"\nmodule = \"message\"\n",
        )
        .unwrap();
        assert_eq!(overrides.domain_of("MessageSpecial"), Some("channel"));
        assert_eq!(overrides.domain_of("MessageType"), Some("message"));
        assert_eq!(overrides.domain_of("Other"), None);
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(toml::from_str::<Overrides>("[renames]\nA = \"B\"\n").is_err());
    }
}

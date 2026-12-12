//! `limits.toml`: Discord limits, emitted into `rda-model` and `rda-macros`.
//!
//! A limit either reads a constraint (`maxLength`, `maxItems`, `maximum`) of a
//! schema field in the OpenAPI document or gives its value and source. Both
//! crates get the same constants: a proc-macro that depended on `rda-model`
//! would compile the model a second time as a host dependency.

use std::collections::BTreeMap;
use std::path::Path;

use proc_macro2::{Literal, TokenStream};
use quote::{format_ident, quote};
use serde::Deserialize;
use serde_json::Value;

/// Where the model's limits are written, relative to the workspace.
pub const MODEL_OUTPUT: &str = "crates/rda-model/src/generated/limits.rs";

/// Where the macros' limits are written, relative to the workspace.
pub const MACROS_OUTPUT: &str = "crates/rda-macros/src/generated/limits.rs";

/// One limit of `limits.toml`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limit {
    /// `Schema.field.constraint` in the OpenAPI document.
    pub spec: Option<String>,
    /// The value, when the spec does not have it.
    pub value: Option<u64>,
    /// Where `value` comes from.
    pub source: Option<String>,
    /// Why the value is not settled yet.
    pub provisional: Option<String>,
    /// What is limited.
    pub doc: String,
}

/// Reads `limits.toml` from the codegen package directory.
///
/// # Errors
///
/// Fails when the file cannot be read or does not match the format.
pub fn load(dir: &Path) -> Result<BTreeMap<String, Limit>, String> {
    let path = dir.join("limits.toml");
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// The value of a limit and the text naming where it comes from.
///
/// # Errors
///
/// Fails when a limit has neither or both of `spec` and `value`, or when the
/// spec path does not lead to a number.
pub fn resolve(name: &str, limit: &Limit, document: &Value) -> Result<(u64, String), String> {
    match (&limit.spec, limit.value) {
        (Some(path), None) => {
            let parts: Vec<&str> = path.split('.').collect();
            let [schema, field, constraint] = parts.as_slice() else {
                return Err(format!(
                    "limits.toml: {name}: `spec` must be `Schema.field.constraint`"
                ));
            };
            let field = &document["components"]["schemas"][schema]["properties"][field];
            let value = constraint_of(field, constraint).ok_or_else(|| {
                format!("limits.toml: {name}: the spec has no number at `{path}`")
            })?;
            Ok((
                value,
                format!("OpenAPI `{schema}.{}` `{constraint}`", parts[1]),
            ))
        }
        (None, Some(value)) => {
            let source = limit
                .source
                .clone()
                .ok_or_else(|| format!("limits.toml: {name}: a `value` needs a `source`"))?;
            Ok((value, source))
        }
        _ => Err(format!(
            "limits.toml: {name}: give exactly one of `spec` and `value`"
        )),
    }
}

/// A numeric constraint of a field schema, looking inside `oneOf`/`anyOf`.
fn constraint_of(field: &Value, constraint: &str) -> Option<u64> {
    if let Some(value) = field.get(constraint).and_then(Value::as_u64) {
        return Some(value);
    }
    ["oneOf", "anyOf"]
        .iter()
        .filter_map(|key| field.get(key).and_then(Value::as_array))
        .flatten()
        .find_map(|item| constraint_of(item, constraint))
}

/// The constants of both outputs: `pub` for the model, `pub(crate)` for the
/// macros.
///
/// # Errors
///
/// Fails when a limit cannot be resolved.
pub fn emit(
    limits: &BTreeMap<String, Limit>,
    document: &Value,
) -> Result<(TokenStream, TokenStream), String> {
    let mut public = TokenStream::new();
    let mut internal = TokenStream::new();
    for (name, limit) in limits {
        let (value, source) = resolve(name, limit, document)?;
        let ident = format_ident!("{name}");
        let value =
            Literal::usize_unsuffixed(usize::try_from(value).map_err(|e| format!("{name}: {e}"))?);
        let mut doc = format!(" {}\n\n Source: {source}.", limit.doc);
        if let Some(reason) = &limit.provisional {
            doc.push_str(&format!(
                " Provisional: {reason}; a contract test settles it."
            ));
        }
        let lines: Vec<TokenStream> = doc.lines().map(|line| quote! { #[doc = #line] }).collect();
        public.extend(quote! { #( #lines )* pub const #ident: usize = #value; });
        internal.extend(quote! { #( #lines )* pub(crate) const #ident: usize = #value; });
    }
    Ok((public, internal))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn limit(spec: Option<&str>, value: Option<u64>, source: Option<&str>) -> Limit {
        Limit {
            spec: spec.map(str::to_owned),
            value,
            source: source.map(str::to_owned),
            provisional: None,
            doc: "x".to_owned(),
        }
    }

    #[test]
    fn limits_come_from_the_spec_or_a_source() {
        let document = json!({"components": {"schemas": {"A": {"properties": {
            "text": {"type": "string", "maxLength": 25},
            "either": {"oneOf": [{"type": "integer"}, {"type": "string", "maxLength": 7}]}
        }}}}});
        let read = |l: &Limit| resolve("L", l, &document);
        assert_eq!(
            read(&limit(Some("A.text.maxLength"), None, None))
                .unwrap()
                .0,
            25
        );
        assert_eq!(
            read(&limit(Some("A.either.maxLength"), None, None))
                .unwrap()
                .0,
            7
        );
        assert_eq!(
            read(&limit(None, Some(5), Some("docs"))).unwrap(),
            (5, "docs".to_owned())
        );
        assert!(read(&limit(Some("A.missing.maxLength"), None, None)).is_err());
        assert!(read(&limit(None, Some(5), None)).is_err());
        assert!(read(&limit(Some("A.text.maxLength"), Some(5), Some("docs"))).is_err());
    }
}

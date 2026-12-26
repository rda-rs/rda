//! `schema_additions.json`: documented endpoints the published document
//! leaves out, with the schemas only they use ([`add`]).
//!
//! `schema_fixes.json`: component schemas the published document gets wrong.
//!
//! Discord's schema sometimes ships a type without its fields, such as a
//! response that only lists `id`. `overrides.toml` can add a single field, but
//! not describe a whole object, so these schemas are replaced before the
//! document is read, by ones written from Discord's documentation.
//!
//! Each entry repeats what the published document says today. When that
//! changes, reading the schema fails, so a fix never hides a corrected or
//! extended schema.

use serde::Deserialize;
use serde_json::Value;

/// The file name of the fixes, next to `spec.lock`.
pub const FILE: &str = "schema_fixes.json";

/// The file name of the additions, next to `spec.lock`.
pub const ADDITIONS: &str = "schema_additions.json";

/// Endpoints and schemas the published document does not have.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Additions {
    /// Where Discord documents them.
    source: String,
    /// Paths, in the form of the document's `paths`.
    paths: serde_json::Map<String, Value>,
    /// Component schemas, by name.
    schemas: serde_json::Map<String, Value>,
}

/// One replaced or added component schema.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fix {
    /// The component schema's name.
    pub schema: String,
    /// Where Discord documents the right shape.
    pub source: String,
    /// The schema as published, or `null` when the document has none.
    pub published: Value,
    /// The schema to use instead. When it is only a `$ref`, the schema is
    /// another one under a second name, and everything refers to that one.
    pub replacement: Value,
}

/// Applies the fixes in `text` to the OpenAPI `document`.
///
/// # Errors
///
/// Fails when `text` is not a list of fixes, a fix names no source, or the
/// document no longer has the schema a fix expects.
pub fn apply(document: &mut Value, text: &str) -> Result<(), String> {
    let fixes: Vec<Fix> =
        serde_json::from_str(text).map_err(|e| format!("cannot read {FILE}: {e}"))?;
    for fix in fixes {
        let schemas = document["components"]["schemas"]
            .as_object_mut()
            .ok_or("the schema has no `components.schemas`")?;
        let name = &fix.schema;
        if fix.source.trim().is_empty() {
            return Err(format!("{FILE}: `{name}` names no source"));
        }
        if schemas.get(name).unwrap_or(&Value::Null) != &fix.published {
            return Err(format!(
                "{FILE}: Discord changed `{name}`; remove the fix if the published schema \
                 is right now, or update its `published` value"
            ));
        }
        // The same object under a second name: one type for both.
        if let Some(target) = fix.replacement.get("$ref").and_then(Value::as_str) {
            schemas.remove(name);
            redirect(document, &format!("#/components/schemas/{name}"), target);
        } else {
            schemas.insert(fix.schema, fix.replacement);
        }
    }
    Ok(())
}

/// Points every reference to `from` in `value` at `to`.
fn redirect(value: &mut Value, from: &str, to: &str) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                if key == "$ref" && value.as_str() == Some(from) {
                    *value = Value::from(to);
                } else {
                    redirect(value, from, to);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                redirect(item, from, to);
            }
        }
        _ => {}
    }
}

/// Adds the endpoints and schemas in `text` to the OpenAPI `document`.
///
/// # Errors
///
/// Fails when `text` is malformed or names no source, or when the document
/// has one of the paths or schemas by now: the published one is then used,
/// and the addition has to go.
pub fn add(document: &mut Value, text: &str) -> Result<(), String> {
    let additions: Additions =
        serde_json::from_str(text).map_err(|e| format!("cannot read {ADDITIONS}: {e}"))?;
    if additions.source.trim().is_empty() {
        return Err(format!("{ADDITIONS} names no source"));
    }
    let merge = |target: &mut Value, added: serde_json::Map<String, Value>| {
        let target = target
            .as_object_mut()
            .ok_or("the schema has no `paths` or `components.schemas`")?;
        for (name, value) in added {
            if target.contains_key(&name) {
                return Err(format!(
                    "{ADDITIONS}: Discord publishes `{name}` now; remove it from the additions"
                ));
            }
            target.insert(name, value);
        }
        Ok(())
    };
    merge(&mut document["paths"], additions.paths)?;
    merge(&mut document["components"]["schemas"], additions.schemas)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document() -> Value {
        json!({"components": {"schemas": {"A": {"type": "object"}}}})
    }

    fn fix(schema: &str, published: Value) -> String {
        json!([{
            "schema": schema,
            "source": "docs",
            "published": published,
            "replacement": {"type": "string"},
        }])
        .to_string()
    }

    #[test]
    fn replaces_and_adds_schemas() {
        let mut document = document();
        apply(&mut document, &fix("A", json!({"type": "object"}))).unwrap();
        apply(&mut document, &fix("B", Value::Null)).unwrap();
        let schemas = &document["components"]["schemas"];
        assert_eq!(schemas["A"], json!({"type": "string"}));
        assert_eq!(schemas["B"], json!({"type": "string"}));
    }

    #[test]
    fn one_schema_can_stand_for_two() {
        let mut document = document();
        document["components"]["schemas"]["B"] = json!({"type": "object"});
        document["paths"] = json!({"/b": [{"$ref": "#/components/schemas/B"}]});
        let text = json!([{
            "schema": "B",
            "source": "docs",
            "published": {"type": "object"},
            "replacement": {"$ref": "#/components/schemas/A"},
        }]);
        apply(&mut document, &text.to_string()).unwrap();
        assert!(document["components"]["schemas"].get("B").is_none());
        assert_eq!(document["paths"]["/b"][0]["$ref"], "#/components/schemas/A");
    }

    #[test]
    fn additions_go_once_discord_publishes_them() {
        let text = json!({"source": "docs", "paths": {"/a": {}}, "schemas": {"B": {}}}).to_string();
        let mut document = document();
        document["paths"] = json!({});
        add(&mut document, &text).unwrap();
        assert!(document["paths"]["/a"].is_object());
        assert!(document["components"]["schemas"]["B"].is_object());
        let error = add(&mut document, &text).unwrap_err();
        assert!(error.contains("Discord publishes `/a` now"), "{error}");
    }

    #[test]
    fn a_changed_schema_needs_a_new_decision() {
        let error = apply(&mut document(), &fix("A", Value::Null)).unwrap_err();
        assert!(error.contains("Discord changed `A`"), "{error}");
    }
}

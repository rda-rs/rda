//! Sample payloads built from the schema, for the round-trip test corpus.
//!
//! Every type an operation returns gets a sample with all fields and one with
//! only the required fields; unions get one per variant. The generated test
//! parses each sample, serializes it back and checks that nothing changed, so
//! every field of every response type is exercised under every JSON backend.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::openapi::{Schema, Spec};
use crate::overrides::{FieldType, Overrides};

/// How deep samples nest objects before falling back to required fields only
/// and empty lists, which keeps them small and ends any recursion.
const MAX_DEPTH: usize = 6;

/// Builds samples for one schema.
pub struct Sampler<'a> {
    /// The schema document.
    pub spec: &'a Spec,
    /// The overrides (for field types such as permissions).
    pub overrides: &'a Overrides,
}

impl Sampler<'_> {
    /// A sample of the object schema `name`, with every field (`full`) or only
    /// the required ones.
    pub fn object(&self, name: &str, full: bool) -> Value {
        self.named(name, full, 0)
    }

    fn named(&self, name: &str, full: bool, depth: usize) -> Value {
        match name {
            // discord: discord-api-docs developers/reference.mdx, Snowflakes
            // (IDs are strings on the wire).
            "SnowflakeType" => json!("175928847299117063"),
            "Int53Type" | "UInt32Type" => json!(1),
            _ => match self.spec.schemas.get(name) {
                Some(schema) => {
                    let mut sample = self.schema(schema, "", full, depth);
                    // IDs the schema only calls strings (`[custom_type]`).
                    for (field, value) in sample.as_object_mut().into_iter().flatten() {
                        let custom = self.overrides.custom_type.get(&format!("{name}.{field}"));
                        if custom.is_some_and(|path| path.starts_with("id::")) {
                            *value = json!("175928847299117063");
                        }
                    }
                    sample
                }
                None => Value::Null,
            },
        }
    }

    fn schema(&self, schema: &Schema, field: &str, full: bool, depth: usize) -> Value {
        let is_null =
            |s: &Schema| matches!(s, Schema::Primitive { types, .. } if types == &["null"]);
        match schema {
            Schema::Ref(name) => self.named(name, full, depth + 1),
            Schema::Fixed { values, .. } => values.first().cloned().unwrap_or(Value::Null),
            Schema::Enum { variants, .. } => {
                variants.first().map_or(Value::Null, |v| v.value.clone())
            }
            Schema::OneOf(items) | Schema::AnyOf(items) | Schema::AllOf(items) => items
                .iter()
                .find(|s| !is_null(s))
                .map_or(Value::Null, |s| self.schema(s, field, full, depth)),
            // The shard of a session and the size of a party are always two
            // numbers.
            Schema::Array(_) if matches!(field, "shard" | "size") => json!([0, 1]),
            Schema::Array(items) if depth < MAX_DEPTH => {
                json!([self.schema(items, field, full, depth + 1)])
            }
            Schema::Array(_) => json!([]),
            Schema::Object {
                properties,
                required,
                additional,
            } => {
                if properties.is_empty()
                    && let Some(values) = additional
                {
                    // Keys are languages, IDs, numbers of an enum or any text
                    // (`[map_key]`).
                    let key = match field {
                        "integration_types_config" => "0",
                        _ if field.ends_with("_localizations") => "de",
                        _ => "175928847299117063",
                    };
                    return json!({ key: self.schema(values, field, full, depth + 1) });
                }
                let full = full && depth < MAX_DEPTH;
                let object: Map<String, Value> = properties
                    .iter()
                    .filter(|(name, _)| full || required.contains(name))
                    .map(|(name, s)| (name.clone(), self.schema(s, name, full, depth + 1)))
                    .collect();
                Value::Object(object)
            }
            Schema::Primitive { types, format } => {
                let kind = types
                    .iter()
                    .find(|t| *t != "null")
                    .map_or("null", String::as_str);
                match (kind, format.as_deref()) {
                    // The model writes milliseconds; a sample in that form
                    // round-trips byte for byte.
                    ("string", Some("date-time")) => json!("2026-01-02T03:04:05.678+00:00"),
                    ("string", Some("uri")) => json!("https://example.com/"),
                    ("string", _) => match self.overrides.field_type.get(field) {
                        Some(FieldType::Permissions) => json!("8"),
                        Some(FieldType::ImageHash) => json!("a_0123456789abcdef0123456789abcdef"),
                        // A list of colors in the form each type has.
                        None if field == "burst_colors" => json!("#5865f2"),
                        None if field == "colors" => json!("5865F2"),
                        None => json!("text"),
                    },
                    ("integer", _) => json!(1),
                    ("number", _) => json!(1.5),
                    ("boolean", _) => json!(true),
                    ("object", _) => json!({}),
                    _ => Value::Null,
                }
            }
            Schema::Any | Schema::Invalid(_) => json!("text"),
        }
    }
}

/// The samples for one union: each variant's full sample.
pub fn union_samples(sampler: &Sampler<'_>, members: &[String]) -> Vec<Value> {
    members
        .iter()
        .map(|member| sampler.object(member, true))
        .collect()
}

/// Samples of every response root, keyed by Rust type path.
pub type Samples = BTreeMap<String, Vec<Value>>;

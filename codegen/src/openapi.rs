//! A minimal reader for the subset of OpenAPI 3.1 that Discord's schema uses.
//!
//! General-purpose OpenAPI crates either do not support 3.1 or model far more than
//! the generator needs, so this module reads the JSON document directly into a
//! small typed model: the component schemas and the operations with the schemas
//! of their request and response bodies.
//!
//! The reader is tolerant. Discord's schema occasionally contains fragments that
//! are not valid (an empty `enum` or an empty `anyOf`). Such a fragment becomes
//! [`Schema::Invalid`] and a warning is recorded, instead of failing the whole run.

use std::collections::BTreeMap;

use serde_json::Value;

/// The HTTP methods that can carry an operation in an OpenAPI path item.
const METHODS: &[&str] = &[
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

/// The parts of the OpenAPI document the generator works with.
#[derive(Debug, Default)]
pub struct Spec {
    /// The number of path templates (`/channels/{channel_id}/messages`, ...).
    pub path_count: usize,
    /// Every operation, in document order.
    pub operations: Vec<Operation>,
    /// The component schemas by name (`#/components/schemas/<name>`).
    pub schemas: BTreeMap<String, Schema>,
    /// Problems that were tolerated while reading, one message each.
    pub warnings: Vec<String>,
}

/// One HTTP operation, such as `POST /channels/{channel_id}/messages`.
#[derive(Clone, Debug)]
pub struct Operation {
    /// The `operationId` (for example `create_message`).
    pub id: String,
    /// The HTTP method in upper case.
    pub method: String,
    /// The path template.
    pub path: String,
    /// The schemas of the path, query and header parameters, including those
    /// declared once for the whole path.
    pub parameters: Vec<Schema>,
    /// The schemas of the request body, one per content type.
    pub request: Vec<Schema>,
    /// The schemas of all response bodies, for every status code and content type.
    pub responses: Vec<Schema>,
    /// The path and query parameters with their names, in declaration order
    /// (path-level parameters first).
    pub params: Vec<Param>,
    /// The JSON body of the first successful (2xx) response; `None` when the
    /// success response has no body (204).
    pub success: Option<Schema>,
    /// Whether a successful response may also come without a body (204)
    /// although [`success`](Self::success) describes one.
    pub may_be_empty: bool,
    /// The accepted security alternatives, each a list of scheme names
    /// (`BotToken`, `OAuth2`); an empty alternative means no authorization.
    pub security: Vec<Vec<String>>,
    /// The scopes an `OAuth2` alternative requires.
    pub scopes: Vec<String>,
    /// The request body's content types (`application/json`, ...).
    pub content_types: Vec<String>,
}

/// A path or query parameter of an operation.
#[derive(Clone, Debug)]
pub struct Param {
    /// The parameter's name (`channel_id`, `limit`).
    pub name: String,
    /// `path` or `query` (header parameters are skipped).
    pub location: String,
    /// Whether the parameter must be given.
    pub required: bool,
    /// The parameter's schema.
    pub schema: Schema,
    /// The smallest and largest value of a number, when the schema names
    /// them.
    pub range: (Option<i64>, Option<i64>),
}

/// A JSON schema, reduced to the shapes the generator distinguishes.
#[derive(Clone, Debug, PartialEq)]
pub enum Schema {
    /// A reference to a component schema, by name.
    Ref(String),
    /// An object with named properties.
    Object {
        /// The properties in document order, with their schemas.
        properties: Vec<(String, Schema)>,
        /// The names of the required properties.
        required: Vec<String>,
        /// The schema of extra keys (`additionalProperties`), when allowed.
        additional: Option<Box<Schema>>,
    },
    /// An array whose elements all follow one schema.
    Array(Box<Schema>),
    /// A closed set of named constants (`oneOf` made of `const` entries).
    Enum {
        /// The primitive type of the constants (`string` or `integer`).
        base: String,
        /// The constants with their names (`title`).
        variants: Vec<EnumVariant>,
    },
    /// Exactly one of the listed schemas.
    OneOf(Vec<Schema>),
    /// Any of the listed schemas; Discord uses this mostly for nullability.
    AnyOf(Vec<Schema>),
    /// All of the listed schemas at once (used to extend a referenced schema).
    AllOf(Vec<Schema>),
    /// A schema restricted to the listed values, such as a union variant's
    /// discriminator (`{"enum": [2], "allOf": [{"$ref": "MessageComponentTypes"}]}`).
    Fixed {
        /// The restricted schema.
        inner: Box<Schema>,
        /// The allowed values.
        values: Vec<Value>,
    },
    /// A primitive value: `string`, `integer`, `number`, `boolean` or `null`.
    Primitive {
        /// The JSON type names; more than one means a union such as `["string", "null"]`.
        types: Vec<String>,
        /// The `format`, for example `snowflake` or `date-time`.
        format: Option<String>,
    },
    /// A schema without constraints (`{}`): any JSON value.
    Any,
    /// A fragment that could not be read; the reason is also in [`Spec::warnings`].
    Invalid(String),
}

/// One constant of a [`Schema::Enum`].
#[derive(Clone, Debug, PartialEq)]
pub struct EnumVariant {
    /// The constant's name (`title`), when given.
    pub name: Option<String>,
    /// The constant value (a string or a number).
    pub value: Value,
    /// The description, when given.
    pub description: Option<String>,
}

impl Spec {
    /// Reads the parts of an OpenAPI 3.1 document that the generator uses.
    ///
    /// # Errors
    ///
    /// Returns an error when the bytes are not JSON, or for a document
    /// [`read_document`](Self::read_document) refuses.
    pub fn read(bytes: &[u8]) -> Result<Self, String> {
        let doc: Value = serde_json::from_slice(bytes)
            .map_err(|e| format!("the schema is not valid JSON: {e}"))?;
        Self::read_document(&doc)
    }

    /// Reads an already parsed document, as [`read`](Self::read) does.
    ///
    /// # Errors
    ///
    /// Returns an error when the document is not OpenAPI 3.1, or when `paths`
    /// or `components.schemas` is missing.
    pub fn read_document(doc: &Value) -> Result<Self, String> {
        let version = doc["openapi"].as_str().unwrap_or_default();
        if !version.starts_with("3.1") {
            return Err(format!(
                "expected an OpenAPI 3.1 document, found version `{version}`"
            ));
        }
        let paths = doc["paths"]
            .as_object()
            .ok_or("the schema has no `paths`")?;
        let schemas = doc["components"]["schemas"]
            .as_object()
            .ok_or("the schema has no `components.schemas`")?;

        let mut spec = Spec {
            path_count: paths.len(),
            ..Spec::default()
        };
        for (name, schema) in schemas {
            let parsed = read_schema(schema, &format!("schema {name}"), &mut spec.warnings);
            spec.schemas.insert(name.clone(), parsed);
        }
        for (path, item) in paths {
            for &method in METHODS {
                let Some(op) = item.get(method) else { continue };
                let id = op["operationId"].as_str().unwrap_or_default().to_owned();
                let context = format!("{} {path}", method.to_uppercase());
                let request = bodies(&op["requestBody"]["content"], &context, &mut spec.warnings);
                let parameters = item["parameters"]
                    .as_array()
                    .into_iter()
                    .chain(op["parameters"].as_array())
                    .flatten()
                    .map(|p| read_schema(&p["schema"], &context, &mut spec.warnings))
                    .collect();
                let mut responses = Vec::new();
                for response in op["responses"]
                    .as_object()
                    .into_iter()
                    .flat_map(|r| r.values())
                {
                    responses.extend(bodies(&response["content"], &context, &mut spec.warnings));
                }
                let params = item["parameters"]
                    .as_array()
                    .into_iter()
                    .chain(op["parameters"].as_array())
                    .flatten()
                    .filter(|p| matches!(p["in"].as_str(), Some("path" | "query")))
                    .map(|p| Param {
                        name: p["name"].as_str().unwrap_or_default().to_owned(),
                        location: p["in"].as_str().unwrap_or_default().to_owned(),
                        required: p["required"].as_bool().unwrap_or(false),
                        schema: read_schema(&p["schema"], &context, &mut spec.warnings),
                        range: (
                            p["schema"]["minimum"].as_i64(),
                            p["schema"]["maximum"].as_i64(),
                        ),
                    })
                    .collect();
                let mut success = None;
                let mut empty = false;
                if let Some(codes) = op["responses"].as_object() {
                    for (code, response) in codes {
                        if !code.starts_with('2') {
                            continue;
                        }
                        let body = bodies(&response["content"], &context, &mut spec.warnings)
                            .into_iter()
                            .next();
                        empty |= body.is_none();
                        success = success.or(body);
                    }
                }
                let mut scopes = Vec::new();
                let security = op["security"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|alternative| {
                        alternative
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|(scheme, required)| {
                                if scheme == "OAuth2" {
                                    scopes.extend(
                                        required
                                            .as_array()
                                            .into_iter()
                                            .flatten()
                                            .filter_map(|s| s.as_str().map(str::to_owned)),
                                    );
                                }
                                scheme.clone()
                            })
                            .collect()
                    })
                    .collect();
                let content_types = op["requestBody"]["content"]
                    .as_object()
                    .map(|content| content.keys().cloned().collect())
                    .unwrap_or_default();
                spec.operations.push(Operation {
                    id,
                    method: method.to_uppercase(),
                    path: path.clone(),
                    parameters,
                    request,
                    responses,
                    params,
                    may_be_empty: empty && success.is_some(),
                    success,
                    security,
                    scopes,
                    content_types,
                });
            }
        }
        Ok(spec)
    }
}

/// Reads the schemas of a `content` map (one per media type).
fn bodies(content: &Value, context: &str, warnings: &mut Vec<String>) -> Vec<Schema> {
    content
        .as_object()
        .into_iter()
        .flat_map(|media| media.values())
        .map(|media| read_schema(&media["schema"], context, warnings))
        .collect()
}

/// Converts one JSON schema value into a [`Schema`].
fn read_schema(value: &Value, context: &str, warnings: &mut Vec<String>) -> Schema {
    let Some(obj) = value.as_object() else {
        return invalid(format!("{context}: a schema must be an object"), warnings);
    };
    if let Some(reference) = obj.get("$ref").and_then(Value::as_str) {
        return match reference.strip_prefix("#/components/schemas/") {
            Some(name) => Schema::Ref(name.to_owned()),
            None => invalid(
                format!("{context}: unsupported reference `{reference}`"),
                warnings,
            ),
        };
    }
    let list = |key: &str, warnings: &mut Vec<String>| -> Option<Vec<Schema>> {
        obj.get(key).and_then(Value::as_array).map(|items| {
            items
                .iter()
                .map(|item| read_schema(item, context, warnings))
                .collect()
        })
    };
    if let Some(items) = obj.get("oneOf").and_then(Value::as_array)
        && !items.is_empty()
        && items.iter().all(|i| i.get("const").is_some())
    {
        let variants = items
            .iter()
            .map(|i| EnumVariant {
                name: i["title"].as_str().map(str::to_owned),
                value: i["const"].clone(),
                description: i["description"].as_str().map(str::to_owned),
            })
            .collect();
        let base = obj
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("string")
            .to_owned();
        return Schema::Enum { base, variants };
    }
    for (key, make) in [
        ("oneOf", Schema::OneOf as fn(Vec<Schema>) -> Schema),
        ("anyOf", Schema::AnyOf),
        ("allOf", Schema::AllOf),
    ] {
        if let Some(items) = list(key, warnings) {
            if items.is_empty() {
                return invalid(format!("{context}: empty `{key}`"), warnings);
            }
            let schema = make(items);
            // `{"enum": [2], "allOf": [{"$ref": ...}]}` pins a value of a shared
            // enum; union variants use it to name their discriminator value.
            return match obj.get("enum").and_then(Value::as_array) {
                Some(values) if !values.is_empty() => Schema::Fixed {
                    inner: Box::new(schema),
                    values: values.clone(),
                },
                _ => schema,
            };
        }
    }
    if obj
        .get("enum")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        return invalid(format!("{context}: empty `enum`"), warnings);
    }
    let types: Vec<String> = match obj.get("type") {
        Some(Value::String(t)) => vec![t.clone()],
        Some(Value::Array(ts)) => ts
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        _ => Vec::new(),
    };
    if types.iter().any(|t| t == "object") || obj.contains_key("properties") {
        let properties = obj
            .get("properties")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(name, s)| {
                (
                    name.clone(),
                    read_schema(s, &format!("{context}.{name}"), warnings),
                )
            })
            .collect();
        let required = obj
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let additional = match obj.get("additionalProperties") {
            Some(extra @ Value::Object(_)) => Some(Box::new(read_schema(extra, context, warnings))),
            _ => None,
        };
        return or_null(
            Schema::Object {
                properties,
                required,
                additional,
            },
            &types,
        );
    }
    if types.iter().any(|t| t == "array") {
        return or_null(
            Schema::Array(Box::new(read_schema(
                &obj["items"],
                &format!("{context}[]"),
                warnings,
            ))),
            &types,
        );
    }
    if types.is_empty() {
        return Schema::Any;
    }
    Schema::Primitive {
        types,
        format: obj.get("format").and_then(Value::as_str).map(str::to_owned),
    }
}

/// Wraps an object or array schema whose `type` list includes `null`, so the
/// nullability is not lost: `{"type": ["object", "null"]}` reads as
/// `anyOf: [object, null]`.
fn or_null(schema: Schema, types: &[String]) -> Schema {
    if types.iter().any(|t| t == "null") {
        Schema::AnyOf(vec![
            schema,
            Schema::Primitive {
                types: vec!["null".to_owned()],
                format: None,
            },
        ])
    } else {
        schema
    }
}

fn invalid(message: String, warnings: &mut Vec<String>) -> Schema {
    warnings.push(message.clone());
    Schema::Invalid(message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn read(value: Value) -> (Schema, Vec<String>) {
        let mut warnings = Vec::new();
        (read_schema(&value, "test", &mut warnings), warnings)
    }

    #[test]
    fn reads_shapes() {
        assert_eq!(
            read(json!({"$ref": "#/components/schemas/User"})).0,
            Schema::Ref("User".into())
        );
        let (enumeration, _) =
            read(json!({"type": "integer", "oneOf": [{"title": "A", "const": 1}]}));
        assert!(matches!(enumeration, Schema::Enum { ref base, .. } if base == "integer"));
        let (nullable, _) = read(json!({"type": ["string", "null"], "format": "snowflake"}));
        assert!(matches!(nullable, Schema::Primitive { ref types, .. } if types.len() == 2));
        let (array, _) = read(json!({"type": "array", "items": {"type": "string"}}));
        assert!(matches!(array, Schema::Array(_)));
        let (object, _) =
            read(json!({"type": "object", "properties": {"id": {}}, "required": ["id"]}));
        assert!(matches!(object, Schema::Object { ref required, .. } if required == &["id"]));
    }

    #[test]
    fn an_empty_enum_next_to_a_reference_is_ignored() {
        let (schema, warnings) = read(json!({
            "type": "string",
            "enum": [],
            "allOf": [{"$ref": "#/components/schemas/Status"}],
        }));
        assert_eq!(schema, Schema::AllOf(vec![Schema::Ref("Status".into())]));
        assert_eq!(warnings, Vec::<String>::new());
    }

    #[test]
    fn tolerates_invalid_fragments() {
        let (schema, warnings) = read(json!({"anyOf": []}));
        assert!(matches!(schema, Schema::Invalid(_)));
        assert_eq!(warnings.len(), 1);
        assert!(matches!(read(json!({"enum": []})).0, Schema::Invalid(_)));
    }
}

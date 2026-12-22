//! `events.toml`: gateway dispatch events, their payloads, intents and keys.
//!
//! The gateway is not part of the OpenAPI document. Its payload shapes are
//! written in `events.toml` in a short form and added to the [`Spec`] as
//! ordinary schemas ([`inject`]), so the struct, union, sample and `FromJson`
//! generators handle them like every other type. Each payload becomes a root
//! through a synthetic operation named `gateway <payload>`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use crate::openapi::{EnumVariant, Operation, Schema, Spec};
use crate::overrides::Overrides;

/// The module every gateway type is generated into.
pub const MODULE: &str = "gateway";

/// The prefix of the synthetic operations that make payloads roots.
pub const OPERATION_PREFIX: &str = "gateway ";

/// The contents of `events.toml`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Events {
    /// Intent bits by Discord name.
    pub intents: BTreeMap<String, Intent>,
    /// Old intent names and the intent each one means.
    #[serde(default)]
    pub intent_alias: BTreeMap<String, String>,
    /// Every dispatch event.
    pub event: Vec<Event>,
    /// Payload shapes only the gateway sends.
    #[serde(default)]
    pub schema: BTreeMap<String, SchemaDef>,
    /// Enums only the gateway uses.
    #[serde(default, rename = "enum")]
    pub enums: BTreeMap<String, EnumDef>,
}

/// One intent bit.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    /// The bit position.
    pub bit: u8,
    /// Whether the intent must be enabled in the Developer Portal.
    #[serde(default)]
    pub privileged: bool,
    /// What the intent delivers.
    pub doc: String,
}

/// One dispatch event.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    /// The `t` value, such as `MESSAGE_CREATE`.
    pub name: String,
    /// The payload type: a schema, `union:<name>`, `any` or `none`.
    pub payload: String,
    /// The intents that deliver the event (any one of them); empty when it is
    /// always sent.
    #[serde(default)]
    pub intents: Vec<String>,
    /// The ordering key alternatives, tried in order.
    pub key: Vec<String>,
    /// The field with the event's guild, when neither a guild key nor a
    /// top-level `guild_id` names it; `none` for an event with no guild.
    pub guild: Option<String>,
    /// For a `custom:` payload: the generated schema it is built on.
    pub schema: Option<String>,
    /// A key to fill into nested objects from a top-level field.
    pub context: Option<ContextFill>,
    /// What the event means.
    pub doc: String,
}

/// A key Discord leaves out of nested objects, filled from the payload.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextFill {
    /// The top-level field with the value (a snowflake).
    pub from: String,
    /// The key to add to objects that lack it.
    pub key: String,
    /// The list fields whose objects get the key.
    pub fields: Vec<String>,
}

/// A gateway payload shape.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchemaDef {
    /// What the type is.
    pub doc: String,
    /// A schema (or `union:<name>`) whose fields this one starts with.
    pub extends: Option<String>,
    /// Fields of `extends` this one does not have.
    #[serde(default)]
    pub exclude: Vec<String>,
    /// For a union `extends`: the prefix of the extended variant schemas.
    pub variant_prefix: Option<String>,
    /// The ID marker of the `id` field.
    pub id_marker: Option<String>,
    /// ID markers of other fields whose name alone is ambiguous.
    #[serde(default)]
    pub markers: BTreeMap<String, String>,
    /// Field types by name; a name ending in `?` may be missing.
    #[serde(default)]
    pub fields: BTreeMap<String, String>,
}

/// A gateway enum.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnumDef {
    /// `integer` or `string`.
    #[serde(rename = "type")]
    pub base: String,
    /// The known values.
    pub values: Vec<EnumValue>,
}

/// One known enum value.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnumValue {
    /// The upper-case name.
    pub name: String,
    /// The JSON value.
    pub value: Value,
    /// What the value means.
    pub doc: String,
}

impl Events {
    /// Reads `events.toml` from the codegen package directory.
    ///
    /// # Errors
    ///
    /// Fails when the file cannot be read or does not match the format.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = dir.join("events.toml");
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The intent bits by name, with aliases resolved.
    ///
    /// # Errors
    ///
    /// Fails when an alias names an unknown intent.
    pub fn intent_bit(&self, name: &str) -> Result<u8, String> {
        let name = self.intent_alias.get(name).map_or(name, String::as_str);
        self.intents
            .get(name)
            .map(|intent| intent.bit)
            .ok_or_else(|| format!("events.toml: unknown intent `{name}`"))
    }
}

/// Adds the gateway schemas, enums and payload roots to `spec`, and places
/// them in the gateway module through `overrides`.
///
/// # Errors
///
/// Fails on an unknown type, a union that is not named in overrides.toml, a
/// schema that cannot be extended, or an event naming an unknown intent.
pub fn inject(events: &Events, spec: &mut Spec, overrides: &mut Overrides) -> Result<(), String> {
    // Fields of OpenAPI schemas first, so gateway shapes that extend them
    // inherit the fields; fields of gateway shapes once those exist.
    let pending = add_extra_fields(spec, overrides, 0..overrides.extra_field.len())?;
    for entry in &overrides.extra_field {
        let key = format!("{}.{}", entry.schema, entry.field);
        if overrides
            .field_doc
            .insert(key.clone(), entry.doc())
            .is_some()
        {
            return Err(format!(
                "[field_doc] `{key}`: the field comes from [extra_field], which has its own doc"
            ));
        }
    }
    for (name, def) in &events.enums {
        let variants = def
            .values
            .iter()
            .map(|v| EnumVariant {
                name: Some(v.name.clone()),
                value: v.value.clone(),
                description: Some(v.doc.clone()),
            })
            .collect();
        insert(
            spec,
            overrides,
            name,
            Schema::Enum {
                base: def.base.clone(),
                variants,
            },
        )?;
    }

    // Extended unions first: other schemas may refer to them.
    let mut extended_unions: BTreeMap<String, Schema> = BTreeMap::new();
    for (name, def) in &events.schema {
        let Some(base) = def
            .extends
            .as_deref()
            .and_then(|e| e.strip_prefix("union:"))
        else {
            continue;
        };
        let prefix = def.variant_prefix.as_deref().ok_or_else(|| {
            format!("events.toml: `{name}` extends a union and needs `variant_prefix`")
        })?;
        let Schema::OneOf(members) = union_schema(spec, overrides, &extended_unions, base)? else {
            unreachable!("union_schema returns a oneOf");
        };
        // An excluded field needs to exist in one member at least: the
        // members of a union need not share every field.
        for excluded in &def.exclude {
            let present = members.iter().any(|member| {
                let Schema::Ref(member) = member else {
                    return false;
                };
                matches!(
                    spec.schemas.get(member),
                    Some(Schema::Object { properties, .. })
                        if properties.iter().any(|(field, _)| field == excluded)
                )
            });
            if !present {
                return Err(format!(
                    "events.toml: `{name}` excludes `{excluded}`, which no member of `{base}` has"
                ));
            }
        }
        let mut extended = Vec::new();
        for member in members {
            let Schema::Ref(member) = member else {
                return Err(format!(
                    "events.toml: `{base}` has a member that is not a reference"
                ));
            };
            let variant = format!("{prefix}{member}");
            let object = object(
                spec,
                overrides,
                &extended_unions,
                &variant,
                def,
                Some(&member),
                false,
            )?;
            insert(spec, overrides, &variant, object)?;
            inherit_markers(overrides, &variant, Some(&member), def);
            if let Some(marker) = overrides.id_marker.owner.get(&member).cloned() {
                overrides.id_marker.owner.insert(variant.clone(), marker);
            }
            extended.push(Schema::Ref(variant));
        }
        extended_unions.insert(name.clone(), Schema::OneOf(extended));
    }

    for (name, def) in &events.schema {
        if def
            .extends
            .as_deref()
            .is_some_and(|e| e.starts_with("union:"))
        {
            continue;
        }
        let object = object(
            spec,
            overrides,
            &extended_unions,
            name,
            def,
            def.extends.as_deref(),
            true,
        )?;
        insert(spec, overrides, name, object)?;
        // The shape's doc becomes its type doc; a [schema_doc] entry wins.
        overrides
            .schema_doc
            .entry(name.clone())
            .or_insert_with(|| def.doc.clone());
        inherit_markers(overrides, name, def.extends.as_deref(), def);
        if let Some(marker) = &def.id_marker {
            overrides
                .id_marker
                .owner
                .insert(name.clone(), marker.clone());
        }
    }

    if let Some(&index) = add_extra_fields(spec, overrides, pending)?.first() {
        let entry = &overrides.extra_field[index];
        return Err(format!(
            "[extra_field] `{}.{}`: `{}` is not a schema",
            entry.schema, entry.field, entry.schema
        ));
    }

    let mut payloads = BTreeSet::new();
    for event in &events.event {
        for intent in &event.intents {
            events.intent_bit(intent)?;
        }
        let root = match (event.payload.strip_prefix("custom:"), &event.schema) {
            (Some(_), Some(schema)) => schema,
            (Some(_), None) => {
                return Err(format!(
                    "events.toml: `{}` has a custom payload and needs `schema`",
                    event.name
                ));
            }
            (None, _) => &event.payload,
        };
        if matches!(root.as_str(), "any" | "none") || !payloads.insert(root.clone()) {
            continue;
        }
        let id = format!("{OPERATION_PREFIX}{root}");
        let response = match root.strip_prefix("union:") {
            Some(union) => {
                let schema = union_schema(spec, overrides, &extended_unions, union)?;
                if extended_unions.contains_key(union) {
                    overrides.union.insert(id.clone(), union.to_owned());
                }
                schema
            }
            None if spec.schemas.contains_key(root) => Schema::Ref(root.clone()),
            None => {
                return Err(format!(
                    "events.toml: `{}` has an unknown payload `{root}`",
                    event.name
                ));
            }
        };
        spec.operations.push(Operation {
            id,
            method: "GATEWAY".to_owned(),
            path: String::new(),
            parameters: Vec::new(),
            request: Vec::new(),
            may_be_empty: false,
            responses: vec![response],
            params: Vec::new(),
            success: None,
            security: Vec::new(),
            scopes: Vec::new(),
            content_types: Vec::new(),
        });
    }
    Ok(())
}

/// Adds the `[[extra_field]]` entries of overrides.toml (by index) whose
/// schema is in `spec` as optional fields, and returns the indices of the
/// entries whose schema does not exist yet.
fn add_extra_fields(
    spec: &mut Spec,
    overrides: &Overrides,
    entries: impl IntoIterator<Item = usize>,
) -> Result<Vec<usize>, String> {
    let mut pending = Vec::new();
    for index in entries {
        let entry = &overrides.extra_field[index];
        let key = format!("{}.{}", entry.schema, entry.field);
        if !spec.schemas.contains_key(&entry.schema) {
            pending.push(index);
            continue;
        }
        let schema = field_type(spec, overrides, &BTreeMap::new(), &entry.ty)
            .map_err(|e| format!("[extra_field] `{key}`: {e}"))?;
        let Some(Schema::Object { properties, .. }) = spec.schemas.get_mut(&entry.schema) else {
            return Err(format!(
                "[extra_field] `{key}`: `{}` is not an object schema",
                entry.schema
            ));
        };
        if properties.iter().any(|(name, _)| name == &entry.field) {
            return Err(format!(
                "[extra_field] `{key}`: the schema already has this field; remove the entry"
            ));
        }
        // Not added to `required`: the field is optional.
        properties.push((entry.field.clone(), schema));
    }
    Ok(pending)
}

/// Adds one schema in the gateway module.
fn insert(
    spec: &mut Spec,
    overrides: &mut Overrides,
    name: &str,
    schema: Schema,
) -> Result<(), String> {
    if spec.schemas.insert(name.to_owned(), schema).is_some() {
        return Err(format!(
            "events.toml: `{name}` is already a schema of the OpenAPI document"
        ));
    }
    overrides
        .domain
        .exact
        .insert(name.to_owned(), MODULE.to_owned());
    Ok(())
}

/// Gives `name` the field markers and tolerance of the schema it extends, and
/// its own markers.
fn inherit_markers(overrides: &mut Overrides, name: &str, base: Option<&str>, def: &SchemaDef) {
    if base.is_some_and(|base| overrides.tolerant.iter().any(|t| t == base)) {
        overrides.tolerant.push(name.to_owned());
    }
    if let Some(base) = base {
        let prefix = format!("{base}.");
        let docs: Vec<(String, String)> = overrides
            .field_doc
            .iter()
            .filter_map(|(key, doc)| {
                key.strip_prefix(&prefix)
                    .filter(|field| !def.exclude.iter().any(|e| e == field))
                    .map(|field| (format!("{name}.{field}"), doc.clone()))
            })
            .collect();
        // A doc written for the shape itself wins over the inherited one.
        for (key, doc) in docs {
            overrides.field_doc.entry(key).or_insert(doc);
        }
    }
    let markers = &mut overrides.id_marker.owner_field;
    if let Some(base) = base {
        let prefix = format!("{base}.");
        let inherited: Vec<(String, String)> = markers
            .iter()
            .filter_map(|(key, marker)| {
                key.strip_prefix(&prefix)
                    .map(|field| (format!("{name}.{field}"), marker.clone()))
            })
            .collect();
        markers.extend(inherited);
    }
    for (field, marker) in &def.markers {
        markers.insert(format!("{name}.{field}"), marker.clone());
    }
}

/// Builds the object schema of a gateway shape: the fields of `extends` (if
/// any) without `exclude`, then the shape's own fields, which replace
/// inherited ones of the same name.
///
/// With `strict_exclude`, an excluded field `extends` does not have is an
/// error; a union variant passes `false`, since the union checks that some
/// member has it.
fn object(
    spec: &Spec,
    overrides: &Overrides,
    extended: &BTreeMap<String, Schema>,
    name: &str,
    def: &SchemaDef,
    extends: Option<&str>,
    strict_exclude: bool,
) -> Result<Schema, String> {
    let (mut properties, mut required) = match extends {
        Some(base) => match spec.schemas.get(base) {
            Some(Schema::Object {
                properties,
                required,
                ..
            }) => (properties.clone(), required.clone()),
            _ => {
                return Err(format!(
                    "events.toml: `{name}` extends `{base}`, which is not an object schema"
                ));
            }
        },
        None => (Vec::new(), Vec::new()),
    };
    for excluded in &def.exclude {
        if strict_exclude && !properties.iter().any(|(field, _)| field == excluded) {
            return Err(format!(
                "events.toml: `{name}` excludes `{excluded}`, which it does not have"
            ));
        }
        properties.retain(|(field, _)| field != excluded);
        required.retain(|field| field != excluded);
    }
    for (field, ty) in &def.fields {
        let (field, optional) = match field.strip_suffix('?') {
            Some(field) => (field, true),
            None => (field.as_str(), false),
        };
        let schema = field_type(spec, overrides, extended, ty)
            .map_err(|e| format!("events.toml: {name}.{field}: {e}"))?;
        properties.retain(|(existing, _)| existing != field);
        properties.push((field.to_owned(), schema));
        required.retain(|existing| existing != field);
        if !optional {
            required.push(field.to_owned());
        }
    }
    Ok(Schema::Object {
        properties,
        required,
        additional: None,
    })
}

/// Reads a field type written in the short form of `events.toml`.
fn field_type(
    spec: &Spec,
    overrides: &Overrides,
    extended: &BTreeMap<String, Schema>,
    text: &str,
) -> Result<Schema, String> {
    let primitive = |ty: &str, format: Option<&str>| Schema::Primitive {
        types: vec![ty.to_owned()],
        format: format.map(str::to_owned),
    };
    if let Some(inner) = text.strip_suffix(" | null") {
        return Ok(match field_type(spec, overrides, extended, inner)? {
            Schema::Primitive { mut types, format } => {
                types.push("null".to_owned());
                Schema::Primitive { types, format }
            }
            other => Schema::OneOf(vec![other, primitive("null", None)]),
        });
    }
    if let Some(inner) = text.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        return Ok(Schema::Array(Box::new(field_type(
            spec, overrides, extended, inner,
        )?)));
    }
    if let Some(union) = text.strip_prefix("union:") {
        return union_schema(spec, overrides, extended, union);
    }
    Ok(match text {
        "snowflake" => Schema::Ref("SnowflakeType".to_owned()),
        "string" => primitive("string", None),
        "integer" => primitive("integer", None),
        "number" => primitive("number", None),
        "boolean" => primitive("boolean", None),
        "timestamp" => primitive("string", Some("date-time")),
        "any" => Schema::Any,
        "map of string" => Schema::Object {
            properties: Vec::new(),
            required: Vec::new(),
            additional: Some(Box::new(primitive("string", None))),
        },
        name if name.starts_with(char::is_uppercase) => Schema::Ref(name.to_owned()),
        other => return Err(format!("unknown type `{other}`")),
    })
}

/// The `oneOf` of a union named in overrides.toml (`[union]`), or of a union
/// extended in `events.toml`.
fn union_schema(
    spec: &Spec,
    overrides: &Overrides,
    extended: &BTreeMap<String, Schema>,
    name: &str,
) -> Result<Schema, String> {
    if let Some(schema) = extended.get(name) {
        return Ok(schema.clone());
    }
    let key = overrides
        .union
        .iter()
        .find(|(_, union)| *union == name)
        .map(|(key, _)| key.as_str())
        .ok_or_else(|| format!("no union is named `{name}` in overrides.toml"))?;
    let schema = match key.split_once('.') {
        Some((owner, field)) => match spec.schemas.get(owner) {
            Some(Schema::Object { properties, .. }) => {
                properties.iter().find(|(f, _)| f == field).map(|(_, s)| s)
            }
            _ => None,
        },
        None => spec
            .operations
            .iter()
            .find(|op| op.id == key)
            .and_then(|op| op.responses.first()),
    };
    let mut schema = schema
        .ok_or_else(|| format!("the union `{name}` comes from `{key}`, which was not found"))?;
    // Unwrap lists and nullable values down to the members.
    let is_null = |s: &Schema| matches!(s, Schema::Primitive { types, .. } if types == &["null"]);
    loop {
        schema = match schema {
            Schema::Array(items) => items,
            Schema::AnyOf(items) | Schema::OneOf(items) => {
                let rest: Vec<&Schema> = items.iter().filter(|s| !is_null(s)).collect();
                match rest.as_slice() {
                    [single] => single,
                    members if members.iter().all(|m| matches!(m, Schema::Ref(_))) => {
                        return Ok(Schema::OneOf(
                            members.iter().map(|m| (*m).clone()).collect(),
                        ));
                    }
                    _ => return Err(format!("`{key}` is not a union of schemas")),
                }
            }
            _ => return Err(format!("`{key}` is not a union")),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_types_are_read() {
        let spec = Spec::default();
        let overrides = Overrides::default();
        let none = BTreeMap::new();
        let read = |text| field_type(&spec, &overrides, &none, text).unwrap();
        assert_eq!(read("snowflake"), Schema::Ref("SnowflakeType".to_owned()));
        assert_eq!(
            read("[string] | null"),
            Schema::OneOf(vec![
                Schema::Array(Box::new(Schema::Primitive {
                    types: vec!["string".to_owned()],
                    format: None
                })),
                Schema::Primitive {
                    types: vec!["null".to_owned()],
                    format: None
                },
            ])
        );
        assert_eq!(
            read("timestamp | null"),
            Schema::Primitive {
                types: vec!["string".to_owned(), "null".to_owned()],
                format: Some("date-time".to_owned())
            }
        );
        assert!(field_type(&spec, &overrides, &none, "float").is_err());
        assert!(field_type(&spec, &overrides, &none, "union:Missing").is_err());
    }

    fn object(fields: &[&str]) -> Schema {
        Schema::Object {
            properties: fields
                .iter()
                .map(|f| ((*f).to_owned(), Schema::Any))
                .collect(),
            required: fields.iter().map(|f| (*f).to_owned()).collect(),
            additional: None,
        }
    }

    fn extra(entries: &[(&str, &str, &str)]) -> Overrides {
        let mut overrides = Overrides::default();
        for (schema, field, ty) in entries {
            overrides.extra_field.push(crate::overrides::ExtraField {
                schema: (*schema).to_owned(),
                field: (*field).to_owned(),
                ty: (*ty).to_owned(),
                description: "a field".to_owned(),
                source: "docs".to_owned(),
            });
        }
        overrides
    }

    #[test]
    fn extra_fields_reach_openapi_and_gateway_schemas() {
        let mut spec = Spec::default();
        spec.schemas
            .insert("UserResponse".to_owned(), object(&["id"]));
        let events: Events = toml::from_str(
            "event = []\n[intents]\n[schema.Shape]\ndoc = \"a shape\"\nfields.id = \"snowflake\"\n\
             [schema.Copy]\ndoc = \"a copy\"\nextends = \"UserResponse\"\n",
        )
        .unwrap();
        let mut overrides = extra(&[
            ("UserResponse", "verified", "boolean"),
            ("Shape", "flags_new", "string"),
        ]);
        inject(&events, &mut spec, &mut overrides).unwrap();
        let fields = |name: &str| match &spec.schemas[name] {
            Schema::Object {
                properties,
                required,
                ..
            } => (
                properties
                    .iter()
                    .map(|(f, _)| f.clone())
                    .collect::<Vec<_>>(),
                required.clone(),
            ),
            _ => panic!("{name} is not an object"),
        };
        assert_eq!(
            fields("UserResponse"),
            (vec!["id".into(), "verified".into()], vec!["id".into()])
        );
        // A gateway shape extending the schema inherits the field and its doc.
        assert_eq!(fields("Copy").0, ["id", "verified"]);
        assert_eq!(
            overrides.field_doc["Copy.verified"],
            "a field (source: docs)"
        );
        assert!(overrides.field_doc.contains_key("Shape.flags_new"));
        assert_eq!(
            fields("Shape"),
            (vec!["id".into(), "flags_new".into()], vec!["id".into()])
        );
    }

    #[test]
    fn field_docs_are_inherited_unless_overridden_or_excluded() {
        let mut spec = Spec::default();
        spec.schemas
            .insert("UserResponse".to_owned(), object(&["id", "name", "bot"]));
        let events: Events = toml::from_str(
            "event = []\n[intents]\n[schema.Copy]\ndoc = \"a copy\"\n\
             extends = \"UserResponse\"\nexclude = [\"bot\"]\n",
        )
        .unwrap();
        let mut overrides: Overrides = toml::from_str(
            "[field_doc]\n\"UserResponse.id\" = \"base id\"\n\
             \"UserResponse.name\" = \"base name\"\n\"UserResponse.bot\" = \"base bot\"\n\
             \"Copy.name\" = \"own name\"\n",
        )
        .unwrap();
        inject(&events, &mut spec, &mut overrides).unwrap();
        assert_eq!(overrides.field_doc["Copy.id"], "base id");
        assert_eq!(overrides.field_doc["Copy.name"], "own name");
        assert!(!overrides.field_doc.contains_key("Copy.bot"));
    }

    #[test]
    fn shape_docs_become_type_docs_unless_a_schema_doc_is_set() {
        let mut spec = Spec::default();
        let events: Events = toml::from_str(
            "event = []\n[intents]\n[schema.Plain]\ndoc = \"a plain shape\"\n\
             fields.id = \"snowflake\"\n[schema.Named]\ndoc = \"a named shape\"\n\
             fields.id = \"snowflake\"\n",
        )
        .unwrap();
        let mut overrides: Overrides =
            toml::from_str("[schema_doc]\nNamed = \"its own doc\"\n").unwrap();
        inject(&events, &mut spec, &mut overrides).unwrap();
        assert_eq!(overrides.schema_doc["Plain"], "a plain shape");
        assert_eq!(overrides.schema_doc["Named"], "its own doc");
    }

    #[test]
    fn a_field_doc_cannot_replace_an_extra_field_doc() {
        let mut spec = Spec::default();
        spec.schemas
            .insert("UserResponse".to_owned(), object(&["id"]));
        let mut overrides = extra(&[("UserResponse", "verified", "boolean")]);
        overrides
            .field_doc
            .insert("UserResponse.verified".to_owned(), "other".to_owned());
        let error = inject(&Events::default(), &mut spec, &mut overrides).unwrap_err();
        assert!(
            error.contains("[field_doc] `UserResponse.verified`"),
            "{error}"
        );
    }

    #[test]
    fn extra_fields_are_validated() {
        let events = Events::default();
        let run = |overrides: &mut Overrides| {
            let mut spec = Spec::default();
            spec.schemas
                .insert("UserResponse".to_owned(), object(&["id"]));
            spec.schemas.insert(
                "Kind".to_owned(),
                Schema::Enum {
                    base: "integer".to_owned(),
                    variants: Vec::new(),
                },
            );
            inject(&events, &mut spec, overrides).unwrap_err()
        };
        let unknown = run(&mut extra(&[("Missing", "email", "string")]));
        assert!(unknown.contains("`Missing` is not a schema"), "{unknown}");
        let present = run(&mut extra(&[("UserResponse", "id", "string")]));
        assert!(present.contains("already has this field"), "{present}");
        let not_object = run(&mut extra(&[("Kind", "email", "string")]));
        assert!(not_object.contains("not an object schema"), "{not_object}");
        let bad_type = run(&mut extra(&[("UserResponse", "email", "float")]));
        assert!(bad_type.contains("unknown type"), "{bad_type}");
    }

    #[test]
    fn the_events_file_is_consistent() {
        let events = Events::load(&crate::package_dir()).unwrap();
        let mut names = BTreeSet::new();
        for event in &events.event {
            assert!(names.insert(&event.name), "{} is listed twice", event.name);
            for intent in &event.intents {
                events.intent_bit(intent).unwrap();
            }
        }
        // discord: 79 dispatch events and 21 intent bits (gateway.mdx).
        assert_eq!(events.event.len(), 79);
        assert_eq!(events.intents.len(), 21);
    }
}

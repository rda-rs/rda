//! `overrides.toml`: naming and placement decisions layered on top of the schema.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Deserialize;

/// The parsed contents of `overrides.toml`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overrides {
    /// Schema name to Rust type name, for names the automatic cleanup gets wrong.
    #[serde(default)]
    pub rename: BTreeMap<String, String>,
    /// Operation ID to the name of the generated method, where Discord's
    /// name does not follow the pattern of the others.
    #[serde(default)]
    pub method: BTreeMap<String, String>,
    /// Variant names keyed by `Schema.TITLE`, for titles that do not give a usable
    /// name (such as `UNKNOWN`, which is reserved).
    #[serde(default)]
    pub variant: BTreeMap<String, String>,
    /// Rust field names for JSON keys that cannot be used as they are.
    #[serde(default)]
    pub field_rename: BTreeMap<String, String>,
    /// Names of property unions, keyed by one `Schema.field` that uses them.
    #[serde(default)]
    pub union: BTreeMap<String, String>,
    /// Union variants that hold their struct in a `Box`, as
    /// `Union.Variant` (Rust names), so a large rare variant does not set
    /// the size of every value of the union.
    #[serde(default)]
    pub boxed_variant: Vec<String>,
    /// Fields that hold their value in a `Box`, as `Schema.field` or
    /// `{A,B}.field`, so a large part that is rarely there does not set the
    /// size of every value of the struct.
    #[serde(default, deserialize_with = "field_list")]
    pub boxed_field: BTreeSet<String>,
    /// Request unions, keyed by one `Schema.field` that uses them (or an
    /// operation ID for a whole request body). The value is either the name
    /// of the enum to generate in `rda_http::api`, or a path starting with
    /// `crate::` to a hand-written type in `rda-http` that takes the
    /// union's place.
    #[serde(default)]
    pub request_union: BTreeMap<String, String>,
    /// Operations `rda-http` implements by hand, by operation ID; no method
    /// is generated for them.
    #[serde(default)]
    pub hand_written_endpoints: Vec<String>,
    /// Request schemas that hand-written code of `rda-http` takes. Of the
    /// others, only those that the body of a generated method holds are
    /// generated.
    #[serde(default)]
    pub request_used: Vec<String>,
    /// Modules for unions that should not live with their first variant, by
    /// union name.
    #[serde(default)]
    pub union_module: BTreeMap<String, String>,
    /// Discriminator values a union variant accepts beyond what the schema
    /// lists, by variant schema name.
    #[serde(default)]
    pub extra_discriminator: BTreeMap<String, Vec<serde_json::Value>>,
    /// Hand-written types for fields, by field name (`nonce` =
    /// `message::Nonce`) or by `Schema.field` for one schema only; see
    /// [`Overrides::custom_type`]. `[module::Type]` is a list of the type.
    #[serde(default)]
    pub custom_type: BTreeMap<String, String>,
    /// Hand-written bit set types for integer fields, by `Schema.field`
    /// (`"MessageResponse.flags"` = `message::MessageFlags`). Unlike
    /// [`custom_type`](Self::custom_type), these types default to the empty
    /// set, so a missing field in a tolerant schema falls back to it.
    #[serde(default)]
    pub flags_type: BTreeMap<String, String>,
    /// Forms of fields whose JSON does not suggest their type, by
    /// `Schema.field` (or `{A,B}.field`): `color`, `role_color`,
    /// `hex_colors`, `bare_hex_colors`, `shard`, `unix_secs`, `unix_millis`, `u32` or `u64`;
    /// see [`crate::wire`].
    #[serde(default, deserialize_with = "expanded_wire_types")]
    pub wire_type: BTreeMap<String, String>,
    /// What the keys of an object used as a map are, by field name or
    /// `Schema.field`: an ID marker such as `User`, or `Locale`. Keys of
    /// other maps are text.
    #[serde(default)]
    pub map_key: BTreeMap<String, String>,
    /// Fields and responses that are raw JSON on purpose, with the reason:
    /// `Schema.field` (an operation ID for inline bodies) or, for a response
    /// without a generated type, the operation ID. Anything else the
    /// generator has no type for fails generation, so a schema update
    /// cannot turn a typed field into raw JSON unnoticed.
    #[serde(default)]
    pub raw_json: BTreeMap<String, String>,
    /// The raw JSON items this run met.
    #[serde(skip)]
    raw_seen: std::cell::RefCell<std::collections::BTreeSet<String>>,
    /// Types of request fields whose schema allows more than one JSON type,
    /// by `Schema.field`: `ids:Marker` for a list of IDs, `text` for a
    /// string.
    #[serde(default)]
    pub request_field_type: BTreeMap<String, String>,
    /// Query parameters that are a comma-separated list of IDs, by
    /// `operation_id.parameter`, with the marker of the IDs. Their setter
    /// takes the IDs.
    #[serde(default)]
    pub query_ids: BTreeMap<String, String>,
    /// What the ID a query parameter takes belongs to, by
    /// `operation_id.parameter`, for a name that `[id_marker.field]` does
    /// not decide, such as `before`.
    #[serde(default, deserialize_with = "expanded_query_markers")]
    pub query_marker: BTreeMap<String, String>,
    /// Values sent for a query parameter that was not set, by
    /// `operation_id.parameter`, where Discord's own default does not fit
    /// the method's return type.
    #[serde(default)]
    pub query_default: BTreeMap<String, String>,
    /// The endpoints that answer with a count for each ID, by operation ID,
    /// with the marker of the IDs.
    #[serde(default)]
    pub answer_counts: BTreeMap<String, String>,
    /// The model enum a path parameter takes, by `operation_id.parameter`.
    #[serde(default)]
    pub path_type: BTreeMap<String, String>,
    /// Request fields that are required although the schema says otherwise
    /// (`true`), or the other way round.
    #[serde(default)]
    pub request_required: BTreeMap<String, bool>,
    /// Request fields that Discord takes and ignores, with the reason: the
    /// body has no setter for them.
    #[serde(default)]
    pub request_ignored: BTreeMap<String, String>,
    /// Whether an endpoint really answers without a body (204), by
    /// operation ID, where its schema lists that next to an answer.
    #[serde(default)]
    pub empty_answer: BTreeMap<String, EmptyAnswer>,
    /// What each operation does, by operation ID: the docs of the
    /// generated methods, read from `endpoint_docs.toml`.
    #[serde(skip)]
    pub endpoint_doc: BTreeMap<String, String>,
    /// What each optional query parameter does, by `operation.parameter`: the
    /// docs of its setter, read from `endpoint_docs.toml`.
    #[serde(skip)]
    pub query_doc: BTreeMap<String, String>,
    /// Discord's deprecation schedule, read from `deprecations.toml` (not
    /// from `overrides.toml`).
    #[serde(skip)]
    pub deprecations: crate::deprecations::Deprecations,
    /// Optional ID fields where Discord sends `"0"` for none (`Schema.field`).
    #[serde(default)]
    pub zero_is_none: Vec<String>,
    /// Fields that are required in Discord's schema, but that its
    /// documentation says may be missing, with the Rust expression for what
    /// they then hold, also when they are `null` (`Schema.field` or
    /// `{A,B}.field`). For a field whose published type cannot become an
    /// `Option` without breaking code.
    #[serde(default, deserialize_with = "missing_values")]
    pub missing_value: BTreeMap<String, String>,
    /// Credential fields whose value `Debug` must not print
    /// (`Schema.field`).
    #[serde(default)]
    pub secret: Vec<String>,
    /// Fields the spec calls required and non-null that Discord sometimes
    /// sends as `null`; they become `Option` (`Schema.field`).
    #[serde(default)]
    pub nullable: Vec<String>,
    /// Schemas where a missing required field falls back to its default
    /// instead of failing the object (frequently received types).
    #[serde(default)]
    pub tolerant: Vec<String>,
    /// Generated types, by their Rust name, whose lists drop an element
    /// that does not parse instead of failing the payload around it. Unlike
    /// the schemas in [`tolerant`](Self::tolerant), whose lists do the same,
    /// their missing fields do not fall back to a default.
    #[serde(default)]
    pub droppable: Vec<String>,
    /// Request schemas that are edit (`PATCH`) bodies although no `PATCH`
    /// operation refers to them directly, such as the variants of a union
    /// body. Like a direct `PATCH` body, their nullable optional fields
    /// become `rda_model::patch::Patch<T>` with a `clear_` method.
    #[serde(default)]
    pub patch_body: Vec<String>,
    /// Special types for string fields, by field name or `Schema.field`.
    #[serde(default)]
    pub field_type: BTreeMap<String, FieldType>,
    /// Fields (`Schema.field`) that stay plain strings although their name
    /// is in `field_type`.
    #[serde(default)]
    pub plain_string: Vec<String>,
    /// Marker types for snowflake fields.
    #[serde(default)]
    pub id_marker: IdMarkers,
    /// Enum constants missing from the schema.
    #[serde(default)]
    pub extra_variant: Vec<ExtraVariant>,
    /// Object fields missing from the schema; each becomes an optional field.
    #[serde(default)]
    pub extra_field: Vec<ExtraField>,
    /// Which public module each schema belongs to.
    #[serde(default)]
    pub domain: Domains,
    /// Field docs, by `Schema.field`: the `[field_doc]` table of
    /// overrides.toml (for OpenAPI schemas and gateway shapes alike), plus
    /// the docs of the fields added by [`extra_field`](Self::extra_field),
    /// which [`crate::events::inject`] fills in. Gateway shapes that extend
    /// a schema inherit the docs of its fields unless they have their own.
    ///
    /// A key may name several schemas that share a field of the same
    /// meaning, as `{MessageResponse,BasicMessageResponse}.content`; it is
    /// expanded into one entry per schema when the file is read.
    #[serde(default, deserialize_with = "field_docs")]
    pub field_doc: BTreeMap<String, String>,
    /// Type docs, by schema name: the `[schema_doc]` table of overrides.toml.
    /// They replace the generic "Discord's `X` object." (or "values.") doc
    /// of a generated struct or enum, or the generic "One of several object
    /// shapes" doc of a union or a generated request union (keyed by the
    /// union's Rust name). Every entry must name a generated schema or a
    /// union. Gateway shapes of
    /// events.toml without an entry get their `doc` from there.
    #[serde(default)]
    pub schema_doc: BTreeMap<String, String>,
    /// Enum value docs, by `Schema.TITLE` (the schema name and the value's
    /// upper-case title): the `[variant_doc]` table of overrides.toml. They
    /// replace the value's description, or the generic "The `X` value." doc
    /// when it has none; every entry must name a value of a generated enum
    /// that does not come from [`extra_variant`](Self::extra_variant).
    #[serde(default)]
    pub variant_doc: BTreeMap<String, String>,
    /// The Rust type names pinned in `names.lock`, by schema name. Not part of
    /// overrides.toml: loaded from the lock file with [`Overrides::load_lock`].
    #[serde(skip)]
    pub locked: BTreeMap<String, String>,
    /// The names of the request types pinned in `names.lock`, by schema
    /// name; loaded like [`locked`](Self::locked).
    #[serde(skip)]
    pub locked_requests: BTreeMap<String, String>,
    /// The method names pinned in `names.lock`, by `METHOD /path`; loaded
    /// like [`locked`](Self::locked).
    #[serde(skip)]
    pub locked_methods: BTreeMap<String, String>,
}

/// Reads the `[field_doc]` table, expanding `{A,B}.field` keys.
fn field_docs<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = BTreeMap::<String, String>::deserialize(deserializer)?;
    expand_fields("field_doc", "doc", raw).map_err(serde::de::Error::custom)
}

/// Reads the `[wire_type]` table, expanding `{A,B}.field` keys.
fn expanded_wire_types<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = BTreeMap::deserialize(deserializer)?;
    expand_fields("wire_type", "form", raw).map_err(serde::de::Error::custom)
}

/// Reads the `[query_marker]` table, expanding `{A,B}.parameter` keys.
fn expanded_query_markers<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = BTreeMap::deserialize(deserializer)?;
    expand_fields("query_marker", "marker", raw).map_err(serde::de::Error::custom)
}

/// Reads a list of fields, expanding `{A,B}.field` entries.
fn field_list<'de, D>(deserializer: D) -> Result<BTreeSet<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let entries = Vec::<String>::deserialize(deserializer)?;
    let mut fields = BTreeSet::new();
    for entry in entries {
        for field in expand_key("boxed_field", &entry).map_err(serde::de::Error::custom)? {
            if !fields.insert(field.clone()) {
                return Err(serde::de::Error::custom(format!(
                    "[boxed_field] `{field}` is listed twice"
                )));
            }
        }
    }
    Ok(fields)
}

/// Reads the `[missing_value]` table, expanding `{A,B}.field` keys.
fn missing_values<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = BTreeMap::<String, String>::deserialize(deserializer)?;
    expand_fields("missing_value", "value", raw).map_err(serde::de::Error::custom)
}

/// Expands every `{A,B}.field` key of `table` into `A.field` and `B.field`,
/// rejecting an empty schema name and a field that ends up with two entries
/// (each a `what`).
fn expand_fields(
    table: &str,
    what: &str,
    raw: BTreeMap<String, String>,
) -> Result<BTreeMap<String, String>, String> {
    let mut docs = BTreeMap::new();
    for (key, doc) in raw {
        for expanded in expand_key(table, &key)? {
            if docs.insert(expanded.clone(), doc.clone()).is_some() {
                return Err(format!("[{table}] `{expanded}` has more than one {what}"));
            }
        }
    }
    Ok(docs)
}

/// The `Schema.field` keys that `{A,B}.field` stands for.
fn expand_key(table: &str, key: &str) -> Result<Vec<String>, String> {
    match key.strip_prefix('{').and_then(|k| k.split_once("}.")) {
        Some((schemas, field)) => schemas
            .split(',')
            .map(|schema| match schema.trim() {
                "" => Err(format!("[{table}] `{key}` names an empty schema")),
                schema => Ok(format!("{schema}.{field}")),
            })
            .collect(),
        None => Ok(vec![key.to_owned()]),
    }
}

/// A special type for a string field.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    /// A CDN image hash (`ImageHash`).
    ImageHash,
    /// A permission set (`Permissions`).
    Permissions,
}

/// Marker types for snowflake fields (`Guild` for `Id<GuildMarker>`).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdMarkers {
    /// Schema name to the marker of its own `id` field.
    #[serde(default)]
    pub owner: BTreeMap<String, String>,
    /// Field name to marker, for that field in any schema.
    #[serde(default)]
    pub field: BTreeMap<String, String>,
    /// Markers for one field of one schema (`"Schema.field"`), taking
    /// precedence over `owner` and `field`.
    #[serde(default)]
    pub owner_field: BTreeMap<String, String>,
    /// Fields (`"Schema.field"`) and path parameters that stay `GenericId`:
    /// the ID of one of several things, or of something without a marker.
    #[serde(default)]
    pub generic: Vec<String>,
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

/// An object field the schema is missing, added as an optional field.
///
/// Generation fails when the schema is unknown, is not an object, or already
/// has the field, so an entry is removed once Discord fixes the schema.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtraField {
    /// The object schema that gets the field (an OpenAPI schema or one from
    /// `events.toml`).
    pub schema: String,
    /// The JSON key.
    pub field: String,
    /// The type, in the short form of `events.toml` (`string`, `boolean`,
    /// `snowflake`, `[integer]`, `string | null`, a schema name, ...).
    #[serde(rename = "type")]
    pub ty: String,
    /// The description from the documentation; becomes the field's doc.
    pub description: String,
    /// Where the field is documented.
    pub source: String,
}

impl ExtraField {
    /// The doc text of the generated field. The source is for the readers of
    /// `overrides.toml`.
    pub fn doc(&self) -> String {
        self.description.clone()
    }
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

/// One placement rule: schemas whose name starts with `prefix`, or contains
/// `contains`, go to `module`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainRule {
    /// Matches names starting with this text.
    pub prefix: Option<String>,
    /// Matches names containing this text.
    pub contains: Option<String>,
    /// The target module.
    pub module: String,
}

impl DomainRule {
    fn matches(&self, schema: &str) -> bool {
        self.prefix
            .as_deref()
            .is_some_and(|p| schema.starts_with(p))
            || self.contains.as_deref().is_some_and(|c| schema.contains(c))
    }
}

/// The file of request field docs, next to `overrides.toml`.
pub const REQUEST_DOCS: &str = "request_docs.toml";

/// The contents of `request_docs.toml`: field docs for request bodies,
/// kept apart from `overrides.toml` because request bodies have many
/// fields. Keys work as in the `[field_doc]` table of `overrides.toml`; a
/// field of an inline request body is keyed by the operation ID.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestDocs {
    #[serde(default, deserialize_with = "field_docs")]
    field_doc: BTreeMap<String, String>,
}

/// The file of endpoint docs, next to `overrides.toml`.
pub const ENDPOINT_DOCS: &str = "endpoint_docs.toml";

/// The contents of `endpoint_docs.toml`: what each operation does.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EndpointDocs {
    #[serde(default)]
    endpoint: BTreeMap<String, String>,
    #[serde(default)]
    query: BTreeMap<String, String>,
}

/// The path of the names lock, relative to the workspace.
pub const NAMES_LOCK: &str = "codegen/names.lock";

/// The format of `names.lock`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct NamesLock {
    #[serde(default)]
    types: BTreeMap<String, String>,
    #[serde(default)]
    requests: BTreeMap<String, String>,
    #[serde(default)]
    methods: BTreeMap<String, String>,
}

/// An entry of `[empty_answer]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmptyAnswer {
    /// Discord answers either way: the method returns an `Option`.
    Expected,
    /// Discord documents that it does not, or the type reads it.
    Never,
}

impl Overrides {
    /// The hand-written type of field `json` of schema `owner`: a
    /// `Schema.field` entry wins over a field-name entry.
    pub fn custom_type(&self, owner: &str, json: &str) -> Option<&String> {
        self.custom_type
            .get(&format!("{owner}.{json}"))
            .or_else(|| self.custom_type.get(json))
    }

    /// Notes field `json` of `owner` if its type holds raw JSON.
    pub fn note_raw(&self, ty: &crate::types::RustType, owner: &str, json: &str) {
        if ty.holds_raw() {
            self.note_raw_item(format!("{owner}.{json}"));
        }
    }

    /// Notes that `item` is raw JSON; [`check_raw`](Self::check_raw) looks
    /// at all of them.
    pub fn note_raw_item(&self, item: String) {
        self.raw_seen.borrow_mut().insert(item);
    }

    /// Compares the raw JSON items this run met with
    /// [`raw_json`](Self::raw_json).
    ///
    /// # Errors
    ///
    /// Names every item that is raw but not listed, and every listed one
    /// that is typed or gone.
    pub fn check_raw(&self) -> Result<(), String> {
        let seen = self.raw_seen.borrow();
        let mut problems: Vec<String> = seen
            .iter()
            .filter(|item| !self.raw_json.contains_key(*item))
            .map(|item| format!("`{item}` has no type and would be raw JSON: give it one, or list it in [raw_json] of overrides.toml with the reason"))
            .collect();
        problems.extend(
            self.raw_json
                .keys()
                .filter(|item| !seen.contains(*item))
                .map(|item| format!("[raw_json] `{item}` is typed now, or gone: remove it")),
        );
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems.join("\n"))
        }
    }

    /// The hand-written bit set type of field `json` of schema `owner`, as
    /// a `(module, name)` pair.
    ///
    /// # Errors
    ///
    /// An entry that is not written as `module::Type`.
    pub fn flags_type(&self, owner: &str, json: &str) -> Result<Option<(String, String)>, String> {
        let Some(path) = self.flags_type.get(&format!("{owner}.{json}")) else {
            return Ok(None);
        };
        path.split_once("::")
            .map(|(module, name)| Some((module.to_owned(), name.to_owned())))
            .ok_or_else(|| format!("[flags_type] {owner}.{json}: write the type as `module::Type`"))
    }

    /// The type of field `json` of schema `owner` in `[wire_type]`.
    ///
    /// # Errors
    ///
    /// An entry that names no form.
    pub fn wire_type(
        &self,
        owner: &str,
        json: &str,
    ) -> Result<Option<crate::types::RustType>, String> {
        let form = self.wire_type.get(&format!("{owner}.{json}"));
        form.map(|name| crate::wire::named(name)).transpose()
    }

    /// The special type of the string field `json` of schema `owner`: the
    /// entry for `Schema.field`, or the one for the field's name.
    pub fn string_type(&self, owner: &str, json: &str) -> Option<FieldType> {
        let named = self.field_type.get(&format!("{owner}.{json}"));
        named.or_else(|| self.field_type.get(json)).copied()
    }

    /// The marker of the ID that the query parameter `name` of `operation`
    /// takes; `None` for one that may be the ID of anything (listed in
    /// [`IdMarkers::generic`]).
    ///
    /// # Errors
    ///
    /// An ID of an unknown kind.
    pub fn query_marker(&self, operation: &str, name: &str) -> Result<Option<&str>, String> {
        let key = format!("{operation}.{name}");
        if let Some(marker) = self.query_marker.get(&key) {
            return Ok(Some(marker));
        }
        if self.id_marker.generic.contains(&key) {
            return Ok(None);
        }
        match self.id_marker.field.get(name) {
            Some(marker) => Ok(Some(marker)),
            None => Err(format!(
                "the query parameter `{key}` is an ID of an unknown kind; give it a marker \
                 under [query_marker], or list it in `generic`"
            )),
        }
    }

    /// Checks that no ID is both listed in [`IdMarkers::generic`] and given
    /// a marker of its own, so that no entry is silently without effect.
    ///
    /// # Errors
    ///
    /// The first entry that is.
    pub fn check_generic(&self) -> Result<(), String> {
        let markers = &self.id_marker;
        for entry in &markers.generic {
            let table = match entry.split_once('.') {
                _ if markers.owner_field.contains_key(entry) => "id_marker.owner_field",
                _ if self.query_marker.contains_key(entry) => "query_marker",
                Some((owner, "id")) if markers.owner.contains_key(owner) => "id_marker.owner",
                None if markers.field.contains_key(entry) => "id_marker.field",
                _ => continue,
            };
            return Err(format!(
                "[id_marker] `{entry}` is listed in `generic` and has a marker in [{table}]; \
                 remove one of the two"
            ));
        }
        Ok(())
    }

    /// The type of the keys of the map field `json` of schema `owner`.
    pub fn map_key(&self, owner: &str, json: &str) -> crate::types::RustType {
        use crate::types::RustType;
        let named = self.map_key.get(&format!("{owner}.{json}"));
        match named.or_else(|| self.map_key.get(json)).map(String::as_str) {
            None => RustType::Str,
            Some("Locale") => RustType::Named {
                module: "user".to_owned(),
                name: "Locale".to_owned(),
            },
            Some(path) if path.contains("::") => {
                let (module, name) = path.split_once("::").unwrap_or_default();
                RustType::Named {
                    module: module.to_owned(),
                    name: name.to_owned(),
                }
            }
            Some(marker) => RustType::Id(marker.to_owned()),
        }
    }

    /// The name of the method for `operation`: the one of `[method]`, then
    /// the pinned one, then the operation ID.
    pub fn method_name(&self, operation: &crate::openapi::Operation) -> String {
        let route = format!("{} {}", operation.method, operation.path);
        self.method
            .get(&operation.id)
            .or_else(|| self.locked_methods.get(&route))
            .unwrap_or(&operation.id)
            .clone()
    }

    /// The name of the request type for `schema`: the one of `[rename]`,
    /// then the pinned one, then the one its name gives.
    pub fn request_name(&self, schema: &str) -> String {
        self.rename
            .get(schema)
            .or_else(|| self.locked_requests.get(schema))
            .cloned()
            .unwrap_or_else(|| crate::naming::type_name(schema))
    }

    /// Reads `names.lock` from the codegen package directory into
    /// [`locked`](Self::locked) and its siblings. A missing lock is empty (the first run
    /// creates it).
    ///
    /// # Errors
    ///
    /// Fails when the lock exists but cannot be read or parsed.
    pub fn load_lock(&mut self, dir: &Path) -> Result<(), String> {
        let path = dir.join("names.lock");
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        let lock: NamesLock =
            toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        self.locked = lock.types;
        self.locked_requests = lock.requests;
        self.locked_methods = lock.methods;
        Ok(())
    }

    /// Reads `overrides.toml` from `dir`, adding the field docs of
    /// `request_docs.toml` when that file exists.
    ///
    /// # Errors
    ///
    /// Fails when a file cannot be read or is not valid for this schema of
    /// overrides (unknown keys are rejected), or when both files document
    /// the same field.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = dir.join("overrides.toml");
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let mut overrides: Self =
            toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        let path = dir.join(REQUEST_DOCS);
        match std::fs::read_to_string(&path) {
            Ok(text) => overrides.add_request_docs(&text)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
        }
        let path = dir.join(ENDPOINT_DOCS);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let docs: EndpointDocs =
            toml::from_str(&text).map_err(|e| format!("{ENDPOINT_DOCS}: {e}"))?;
        overrides.endpoint_doc = docs.endpoint;
        overrides.query_doc = expand_fields("query", "doc", docs.query)
            .map_err(|e| format!("{ENDPOINT_DOCS}: {e}"))?;
        Ok(overrides)
    }

    /// Adds the `[field_doc]` table of `request_docs.toml` (given as `text`)
    /// to [`field_doc`](Self::field_doc).
    ///
    /// # Errors
    ///
    /// Fails when the text is not valid or documents a field that already
    /// has a doc.
    pub fn add_request_docs(&mut self, text: &str) -> Result<(), String> {
        let docs: RequestDocs = toml::from_str(text).map_err(|e| format!("{REQUEST_DOCS}: {e}"))?;
        for (key, doc) in docs.field_doc {
            if self.field_doc.insert(key.clone(), doc).is_some() {
                return Err(format!(
                    "{REQUEST_DOCS}: `{key}` is documented in overrides.toml too"
                ));
            }
        }
        Ok(())
    }

    /// The module a schema belongs to, or `None` when no entry or rule matches.
    pub fn domain_of(&self, schema: &str) -> Option<&str> {
        if let Some(module) = self.domain.exact.get(schema) {
            return Some(module);
        }
        self.domain
            .rule
            .iter()
            .find(|rule| rule.matches(schema))
            .map(|rule| rule.module.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_docs_add_to_the_field_docs() {
        let mut overrides: Overrides =
            toml::from_str("[field_doc]\n\"One.id\" = \"an id\"\n").unwrap();
        overrides
            .add_request_docs("[field_doc]\n\"{make_one, Two}.name\" = \"a name\"\n")
            .unwrap();
        assert_eq!(overrides.field_doc["make_one.name"], "a name");
        assert_eq!(overrides.field_doc["Two.name"], "a name");
        let error = overrides
            .add_request_docs("[field_doc]\n\"One.id\" = \"again\"\n")
            .unwrap_err();
        assert!(error.contains("`One.id`"), "{error}");
        assert!(overrides.add_request_docs("[other]\n").is_err());
    }

    #[test]
    fn field_doc_keys_may_name_several_schemas() {
        let overrides: Overrides = toml::from_str(
            "[field_doc]\n\"{One, Two}.id\" = \"shared id\"\n\"One.name\" = \"a name\"\n",
        )
        .unwrap();
        assert_eq!(overrides.field_doc["One.id"], "shared id");
        assert_eq!(overrides.field_doc["Two.id"], "shared id");
        assert_eq!(overrides.field_doc["One.name"], "a name");
        assert_eq!(overrides.field_doc.len(), 3);
    }

    #[test]
    fn a_field_cannot_get_two_docs() {
        let error = toml::from_str::<Overrides>(
            "[field_doc]\n\"{One,Two}.id\" = \"shared\"\n\"Two.id\" = \"own\"\n",
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("`Two.id` has more than one doc"), "{error}");
        let error = toml::from_str::<Overrides>("[field_doc]\n\"{One,}.id\" = \"x\"\n")
            .unwrap_err()
            .to_string();
        assert!(error.contains("names an empty schema"), "{error}");
    }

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
        let contains: Overrides =
            toml::from_str("[[domain.rule]]\ncontains = \"Emoji\"\nmodule = \"guild\"\n").unwrap();
        assert_eq!(contains.domain_of("SettingsEmojiResponse"), Some("guild"));
    }

    #[test]
    fn an_id_is_generic_or_has_a_marker() {
        let check = |tables: &str| toml::from_str::<Overrides>(tables).unwrap().check_generic();
        // An entry for a field name leaves room for exceptions.
        let field =
            "[id_marker]\ngeneric = [\"A.owner_id\"]\n[id_marker.field]\nowner_id = \"User\"\n";
        assert_eq!(check(field), Ok(()));
        for (entry, table, line) in [
            ("A.owner_id", "id_marker.owner_field", "\"A.owner_id\""),
            ("list.before", "query_marker", "\"list.before\""),
            ("A.id", "id_marker.owner", "A"),
            ("overwrite_id", "id_marker.field", "overwrite_id"),
        ] {
            let error = check(&format!(
                "[id_marker]\ngeneric = [\"{entry}\"]\n[{table}]\n{line} = \"User\"\n"
            ))
            .unwrap_err();
            assert!(
                error.contains(entry) && error.contains(&format!("[{table}]")),
                "{error}"
            );
        }
    }

    #[test]
    fn reads_extra_fields() {
        let overrides: Overrides = toml::from_str(
            "[[extra_field]]\nschema = \"UserResponse\"\nfield = \"email\"\n\
             type = \"string | null\"\ndescription = \"the user's email\"\n\
             source = \"user.mdx\"\n",
        )
        .unwrap();
        let [field] = overrides.extra_field.as_slice() else {
            panic!("one entry expected");
        };
        assert_eq!(
            (field.schema.as_str(), field.ty.as_str()),
            ("UserResponse", "string | null")
        );
        assert_eq!(field.doc(), "the user's email");
        // Every key is required.
        assert!(
            toml::from_str::<Overrides>("[[extra_field]]\nschema = \"A\"\nfield = \"b\"\n")
                .is_err()
        );
    }

    #[test]
    fn schema_field_custom_types_win_over_field_names() {
        let overrides: Overrides = toml::from_str(
            "[custom_type]\ncolor = \"a::Any\"\n\"RichEmbed.color\" = \"color::Color\"\n",
        )
        .unwrap();
        let ty = |owner| overrides.custom_type(owner, "color").map(String::as_str);
        assert_eq!(ty("RichEmbed"), Some("color::Color"));
        assert_eq!(ty("Role"), Some("a::Any"));
        assert_eq!(overrides.custom_type("Role", "name"), None);
    }

    #[test]
    fn flags_types_apply_to_one_schema_field() {
        let overrides: Overrides = toml::from_str(
            "[flags_type]\n\"MessageResponse.flags\" = \"message::MessageFlags\"\n\"A.b\" = \"bad\"\n",
        )
        .unwrap();
        assert_eq!(
            overrides.flags_type("MessageResponse", "flags"),
            Ok(Some(("message".to_owned(), "MessageFlags".to_owned())))
        );
        assert_eq!(overrides.flags_type("UserResponse", "flags"), Ok(None));
        assert!(overrides.flags_type("A", "b").is_err());
    }

    #[test]
    fn rejects_unknown_keys() {
        assert!(toml::from_str::<Overrides>("[renames]\nA = \"B\"\n").is_err());
    }
}

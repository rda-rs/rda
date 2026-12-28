//! Request body types for `rda-http`.
//!
//! Every object schema that only request bodies use, and every inline object
//! body, becomes a struct with private fields: a `new` constructor takes the
//! required fields and a setter sets each optional one. A body with a
//! required field that has only one legal value (its `type`, mostly) also gets
//! a `typed` constructor, which fills that field in. Fields that can be
//! cleared in an edit (`PATCH`) request are `rda_model::patch::Patch<T>` and
//! get a `clear_` method. Only `Serialize` is generated.
//!
//! Schemas shared with responses are not generated again: their model type
//! (which also serializes) is used.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use crate::emit::{docs, sentence};
use crate::naming;
use crate::openapi::{Schema, Spec};
use crate::overrides::Overrides;
use crate::request_unions::{self, RequestUnions};
use crate::types::{self, Context, Location, RustType};
use crate::unions::{self, Unions};

/// The module name request types are placed in (inside `rda-http`).
pub const MODULE: &str = "api";

/// A request body struct.
#[derive(Debug)]
pub struct RequestDef {
    /// The Rust type name.
    pub name: String,
    /// The schema name, or the operation for inline bodies.
    pub source: String,
    /// The description, if any.
    pub description: Option<String>,
    /// The properties, in schema order.
    pub properties: Vec<(String, Schema)>,
    /// The required property names.
    pub required: Vec<String>,
    /// Whether this is the body of an edit (`PATCH`) request.
    pub patch: bool,
}

/// What the request body for an operation is.
#[derive(Debug)]
pub enum BodyType {
    /// A generated request struct or a model type, as tokens.
    Typed(TokenStream),
    /// An object with no properties and no free keys: the endpoint takes no
    /// body, so none is sent (Discord's spec declares such bodies, for
    /// example for `unban_user_from_guild`).
    Empty,
    /// Not supported yet, with the reason.
    Unsupported(String),
}

/// The request types of a spec and how operations map to them.
pub struct Requests {
    /// The struct definitions, by Rust name.
    pub defs: BTreeMap<String, RequestDef>,
    /// The JSON body type of every operation that has one, by operation id.
    pub bodies: BTreeMap<String, BodyType>,
    /// The unions request fields use, by sorted variant schema names.
    pub unions: RequestUnions,
    /// Locations of model and request types, for resolving fields.
    locations: BTreeMap<String, Location>,
}

impl Requests {
    /// The Rust name of every request type that is a schema of `spec`, by
    /// the name of the schema.
    pub fn schema_names(&self, spec: &Spec) -> BTreeMap<String, String> {
        self.defs
            .values()
            .filter(|def| spec.schemas.contains_key(&def.source))
            .map(|def| (def.source.clone(), def.name.clone()))
            .collect()
    }

    /// The Rust path of the model or request type generated for the
    /// component schema `name`, if there is one.
    pub fn type_of(&self, name: &str) -> Option<TokenStream> {
        self.locations.get(name).map(type_path)
    }
}

/// Collects the request types of `spec`. `model` holds the locations of the
/// generated model types; `taken` the names already used in the `api` module.
///
/// # Errors
///
/// Fails when two request types map to the same Rust name, or a request
/// union cannot be named (see [`request_unions::discover`]).
pub fn collect(
    spec: &Spec,
    model: &BTreeMap<String, Location>,
    taken: &BTreeSet<String>,
    overrides: &Overrides,
) -> Result<Requests, String> {
    let mut locations = model.clone();
    let mut defs = BTreeMap::new();
    let mut patch_schemas = BTreeSet::new();
    let mut bodies = BTreeMap::new();
    let mut names = taken.clone();
    let add = |name: String,
               def: RequestDef,
               defs: &mut BTreeMap<String, RequestDef>,
               names: &mut BTreeSet<String>|
     -> Result<(), String> {
        if !names.insert(name.clone()) {
            return Err(format!(
                "request type `{name}` ({}) clashes with another name in `api`",
                def.source
            ));
        }
        defs.insert(name, def);
        Ok(())
    };

    // Named object schemas used only by requests.
    let mut stack = Vec::new();
    for operation in &spec.operations {
        if let Some(Schema::Ref(name)) = json_body(operation)
            && operation.method == "PATCH"
        {
            patch_schemas.insert(name.clone());
        }
        for schema in &operation.request {
            refs(schema, &mut stack);
        }
    }
    let mut seen = BTreeSet::new();
    while let Some(name) = stack.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(schema) = spec.schemas.get(&name) else {
            continue;
        };
        refs(schema, &mut stack);
        if model.contains_key(&name) {
            continue;
        }
        if let Schema::Object {
            properties,
            required,
            ..
        } = schema
            && !properties.is_empty()
        {
            let rust = overrides.request_name(&name);
            locations.insert(
                name.clone(),
                Location {
                    module: MODULE.to_owned(),
                    name: rust.clone(),
                },
            );
            add(
                rust.clone(),
                RequestDef {
                    name: rust,
                    source: name.clone(),
                    description: None,
                    properties: properties.clone(),
                    required: required.clone(),
                    patch: patch_schemas.contains(&name) || overrides.patch_body.contains(&name),
                },
                &mut defs,
                &mut names,
            )?;
        }
    }

    // Each operation's JSON body.
    for operation in &spec.operations {
        let Some(schema) = json_body(operation) else {
            continue;
        };
        let body = match schema {
            Schema::Ref(name) => match locations.get(name) {
                Some(location) => BodyType::Typed(type_path(location)),
                None => match spec.schemas.get(name) {
                    Some(Schema::Object {
                        properties,
                        additional,
                        ..
                    }) if properties.is_empty() => map_body(additional.as_deref()),
                    _ => BodyType::Unsupported(format!("body schema `{name}` is not an object")),
                },
            },
            Schema::Object {
                properties,
                required,
                ..
            } if !properties.is_empty() => {
                let rust = format!(
                    "{}Request",
                    naming::pascal_case(&overrides.method_name(operation))
                );
                let location = Location {
                    module: MODULE.to_owned(),
                    name: rust.clone(),
                };
                let path = type_path(&location);
                add(
                    rust.clone(),
                    RequestDef {
                        name: rust,
                        source: operation.id.clone(),
                        description: None,
                        properties: properties.clone(),
                        required: required.clone(),
                        patch: operation.method == "PATCH"
                            || overrides.patch_body.contains(&operation.id),
                    },
                    &mut defs,
                    &mut names,
                )?;
                BodyType::Typed(path)
            }
            Schema::Object {
                properties,
                additional,
                ..
            } if properties.is_empty() => map_body(additional.as_deref()),
            other => match array_items(other) {
                // A list of objects: bulk edits such as role positions.
                Some(Schema::Ref(name)) => match locations.get(name) {
                    Some(location) => {
                        let item = type_path(location);
                        BodyType::Typed(quote! { Vec<#item> })
                    }
                    None => BodyType::Unsupported(format!("list item `{name}` is not an object")),
                },
                Some(Schema::Object {
                    properties,
                    required,
                    ..
                }) if !properties.is_empty() => {
                    let rust = format!(
                        "{}RequestItem",
                        naming::pascal_case(&overrides.method_name(operation))
                    );
                    let item = type_path(&Location {
                        module: MODULE.to_owned(),
                        name: rust.clone(),
                    });
                    add(
                        rust.clone(),
                        RequestDef {
                            name: rust,
                            source: operation.id.clone(),
                            description: Some(format!(
                                "One entry of the `{}` request body, which is a list",
                                overrides.method_name(operation)
                            )),
                            properties: properties.clone(),
                            required: required.clone(),
                            patch: operation.method == "PATCH",
                        },
                        &mut defs,
                        &mut names,
                    )?;
                    BodyType::Typed(quote! { Vec<#item> })
                }
                _ => BodyType::Unsupported("the body is not an object".to_owned()),
            },
        };
        bodies.insert(operation.id.clone(), body);
    }
    // The request structs named after a schema are the possible variants.
    let objects: BTreeMap<String, Location> = locations
        .iter()
        .filter(|(name, location)| location.module == MODULE && !model.contains_key(*name))
        .map(|(name, location)| (name.clone(), location.clone()))
        .collect();
    let properties = defs.values().flat_map(|def| {
        def.properties
            .iter()
            .map(|(field, schema)| (format!("{}.{field}", def.source), schema))
    });
    let whole_bodies = spec
        .operations
        .iter()
        .filter_map(|operation| Some((operation.id.clone(), json_body(operation)?)));
    let unions = request_unions::discover(
        properties.chain(whole_bodies),
        &objects,
        overrides,
        &mut names,
    )?;
    // A body that is a union of request objects takes the union.
    for union in unions.values() {
        for user in &union.users {
            if let Some(body) = bodies.get_mut(user) {
                *body = BodyType::Typed(type_path(&union.location));
            }
        }
    }
    let mut requests = Requests {
        defs,
        bodies,
        unions,
        locations,
    };
    requests.keep_reachable(&objects, spec, overrides)?;
    let Requests {
        defs,
        bodies,
        unions,
        locations,
    } = &mut requests;
    describe(defs, locations, bodies, unions, spec, overrides);
    Ok(requests)
}

impl Requests {
    /// Checks that every doc of a field is one of a generated type, so that
    /// none stays behind when its type goes.
    ///
    /// # Errors
    ///
    /// Names the docs that are not.
    pub fn check_docs(&self, overrides: &Overrides) -> Result<(), String> {
        let sources: BTreeSet<&str> = self.defs.values().map(|def| def.source.as_str()).collect();
        let unused: Vec<&str> = overrides
            .field_doc
            .keys()
            .filter(|key| {
                let owner = key.split_once('.').map_or(key.as_str(), |(owner, _)| owner);
                !self.locations.contains_key(owner) && !sources.contains(owner)
            })
            .map(String::as_str)
            .collect();
        if unused.is_empty() {
            return Ok(());
        }
        Err(format!(
            "[field_doc] these fields are of types that are not generated; remove their docs: {}",
            unused.join(", ")
        ))
    }

    /// Drops the request types nothing can send: those that no body of a
    /// generated method leads to, nor a schema of `request_used`. A union
    /// that a hand-written builder stands in for ends the search, because
    /// the builder writes the JSON of its variants itself.
    ///
    /// # Errors
    ///
    /// Fails for an entry of `request_used` that is no request schema or is
    /// reached without it.
    fn keep_reachable(
        &mut self,
        objects: &BTreeMap<String, Location>,
        spec: &Spec,
        overrides: &Overrides,
    ) -> Result<(), String> {
        let mut search = Reachable {
            requests: self,
            objects,
            spec,
            overrides,
            sources: BTreeSet::new(),
            unions: BTreeSet::new(),
        };
        for operation in &spec.operations {
            if crate::endpoint_emit::has_method(operation, overrides)
                && let Some(body) = json_body(operation)
            {
                search.operation(&operation.id, body);
            }
        }
        for name in &overrides.request_used {
            if !objects.contains_key(name) {
                return Err(format!("[request_used] `{name}` is no request schema"));
            }
            if !search.schema(name) {
                return Err(format!(
                    "[request_used] `{name}` is part of a generated method's body; remove the \
                     entry"
                ));
            }
        }
        let Reachable {
            sources, unions, ..
        } = search;
        self.defs.retain(|_, def| sources.contains(&def.source));
        self.unions
            .retain(|members, union| union.hand_written() || unions.contains(members));
        self.locations.retain(|name, location| {
            location.module != MODULE || !objects.contains_key(name) || sources.contains(name)
        });
        Ok(())
    }
}

/// The search for the request types a request can hold.
struct Reachable<'a> {
    requests: &'a Requests,
    objects: &'a BTreeMap<String, Location>,
    spec: &'a Spec,
    overrides: &'a Overrides,
    /// The schemas reached, and the operations with an inline body.
    sources: BTreeSet<String>,
    /// The generated unions reached, by their variant schema names.
    unions: BTreeSet<Vec<String>>,
}

impl Reachable<'_> {
    /// Follows the request body of the operation `id`.
    fn operation(&mut self, id: &str, body: &Schema) {
        self.sources.insert(id.to_owned());
        self.follow(body);
    }

    /// Follows the component schema `name`; `false` when it was reached
    /// before.
    fn schema(&mut self, name: &str) -> bool {
        if !self.sources.insert(name.to_owned()) {
            return false;
        }
        let spec = self.spec;
        match spec.schemas.get(name) {
            // A model type, which is not generated here.
            Some(Schema::Object { properties, .. })
                if !properties.is_empty() && !self.objects.contains_key(name) => {}
            Some(Schema::Object { properties, .. }) => {
                for (json, property) in properties {
                    let item = format!("{name}.{json}");
                    if !self.overrides.request_ignored.contains_key(&item) {
                        self.follow(property);
                    }
                }
            }
            Some(other) => self.follow(other),
            None => {}
        }
        true
    }

    /// Follows what `schema` refers to.
    fn follow(&mut self, schema: &Schema) {
        if let Some(members) = unions::union_members(schema, self.objects)
            && let Some(union) = self.requests.unions.get(&members)
        {
            if union.hand_written() || !self.unions.insert(members.clone()) {
                return;
            }
            for member in &members {
                self.schema(member);
            }
            return;
        }
        match schema {
            Schema::Ref(name) => {
                self.schema(name);
            }
            Schema::Object {
                properties,
                additional,
                ..
            } => {
                for (_, property) in properties {
                    self.follow(property);
                }
                if let Some(additional) = additional {
                    self.follow(additional);
                }
            }
            Schema::Array(items) | Schema::Fixed { inner: items, .. } => self.follow(items),
            Schema::OneOf(items) | Schema::AnyOf(items) | Schema::AllOf(items) => {
                for item in items {
                    self.follow(item);
                }
            }
            _ => {}
        }
    }
}

/// The body of an endpoint whose schema names no properties: a map when the
/// schema says what the values of its free keys are, otherwise none.
fn map_body(values: Option<&Schema>) -> BodyType {
    match values {
        None => BodyType::Empty,
        Some(Schema::Primitive { types, .. }) if types.iter().eq(["string"]) => {
            BodyType::Typed(quote! {
                std::collections::BTreeMap<rda_model::str::Str, rda_model::str::Str>
            })
        }
        Some(_) => {
            BodyType::Unsupported("the body is a map of something else than text".to_owned())
        }
    }
}

/// Writes the summary of each request type without a description: the
/// methods that take it as their body, or else the types it is part of.
fn describe(
    defs: &mut BTreeMap<String, RequestDef>,
    locations: &BTreeMap<String, Location>,
    bodies: &BTreeMap<String, BodyType>,
    unions: &RequestUnions,
    spec: &Spec,
    overrides: &Overrides,
) {
    // The methods and the types that use each type, by Rust name.
    let mut methods: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut parents: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for operation in &spec.operations {
        let Some(BodyType::Typed(body)) = bodies.get(&operation.id) else {
            continue;
        };
        let method = naming::value_name(&overrides.method_name(operation));
        let link = if crate::endpoint_emit::has_method(operation, overrides) {
            format!("[`Api::{method}`](crate::client::Api::{method})")
        } else {
            format!("`{method}`")
        };
        let body = body.to_string();
        let mut note = |name: &str| {
            methods
                .entry(name.to_owned())
                .or_default()
                .insert(link.clone());
        };
        for def in defs.values() {
            let path = type_path(&Location {
                module: MODULE.to_owned(),
                name: def.name.clone(),
            });
            if path.to_string() == body {
                note(&def.name);
            }
        }
        for union in unions.values() {
            if type_path(&union.location).to_string() == body {
                for (_, variant) in &union.variants {
                    note(variant);
                }
            }
        }
    }
    for def in defs.values() {
        let mut names = Vec::new();
        for (_, schema) in &def.properties {
            refs(schema, &mut names);
        }
        for name in names {
            if let Some(location) = locations.get(&name)
                && location.name != def.name
            {
                parents
                    .entry(location.name.clone())
                    .or_default()
                    .insert(format!("[`{0}`](crate::api::{0})", def.name));
            }
        }
    }
    for def in defs.values_mut().filter(|def| def.description.is_none()) {
        let text = if let Some(doc) = overrides.schema_doc.get(&def.source) {
            doc.clone()
        } else if let Some(methods) = methods.get(&def.name) {
            format!("The body of {}", list(methods))
        } else if let Some(parents) = parents.get(&def.name) {
            format!("Part of a request body: used in {}", list(parents))
        } else {
            continue;
        };
        def.description = Some(text);
    }
}

/// `a, b and c`, with at most four of `items` written out.
fn list(items: &BTreeSet<String>) -> String {
    const SHOWN: usize = 4;
    let mut shown: Vec<String> = items.iter().take(SHOWN).cloned().collect();
    if items.len() > SHOWN {
        shown.push("others".to_owned());
    }
    match shown.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
}

/// The item schema of an array, or of a nullable array (which reads as
/// `anyOf: [array, null]`).
fn array_items(schema: &Schema) -> Option<&Schema> {
    match schema {
        Schema::Array(items) => Some(items),
        Schema::AnyOf(items) | Schema::OneOf(items) => match items.as_slice() {
            [Schema::Array(items), Schema::Primitive { types, .. }]
            | [Schema::Primitive { types, .. }, Schema::Array(items)]
                if types == &["null"] =>
            {
                Some(items)
            }
            _ => None,
        },
        _ => None,
    }
}

impl Requests {
    /// The request struct an operation takes directly as its body, when
    /// the body is a named schema with a struct of its own (not a list or a
    /// union of objects).
    pub fn body_def(&self, operation: &crate::openapi::Operation) -> Option<&RequestDef> {
        let Some(Schema::Ref(name)) = json_body(operation) else {
            return None;
        };
        let location = self.locations.get(name)?;
        let direct = matches!(
            self.bodies.get(&operation.id),
            Some(BodyType::Typed(ty)) if ty.to_string() == type_path(location).to_string()
        );
        if !direct {
            return None;
        }
        self.defs
            .get(&location.name)
            .filter(|def| def.source == *name && location.module == MODULE)
    }
}

/// Whether `def` gets a `note_deprecated` method: it has an optional field
/// that `deprecations.toml` lists.
pub fn notes_deprecated(def: &RequestDef, overrides: &Overrides) -> bool {
    def.properties.iter().any(|(json, _)| {
        !def.required.iter().any(|r| r == json)
            && overrides
                .deprecations
                .get(&format!("{}.{json}", def.source))
                .is_some()
    })
}

/// The JSON request body schema of an operation, if it accepts JSON.
pub fn json_body(operation: &crate::openapi::Operation) -> Option<&Schema> {
    let index = operation
        .content_types
        .iter()
        .position(|c| c == "application/json")?;
    operation.request.get(index)
}

/// Emits the request structs.
///
/// # Errors
///
/// Fails when a field cannot be resolved or has no `[field_doc]` entry.
pub fn emit(
    requests: &Requests,
    spec: &Spec,
    unions: &Unions,
    overrides: &Overrides,
) -> Result<TokenStream, String> {
    let unions = request_unions::merged(unions, &requests.unions);
    let mut out = Vec::new();
    for def in requests.defs.values() {
        out.push(emit_one(def, requests, spec, &unions, overrides)?);
    }
    for union in requests.unions.values() {
        if !union.hand_written() {
            out.push(request_unions::emit(union, overrides));
        }
    }
    Ok(quote! { #( #out )* })
}

/// The bodies whose fields the crate reads back: `Reply::validate` measures
/// the texts of its embeds before every send.
const READ_BACK: [&str; 6] = [
    "RichEmbed",
    "RichEmbedAuthor",
    "RichEmbedField",
    "RichEmbedFooter",
    "RichEmbedImage",
    "RichEmbedThumbnail",
];

fn emit_one(
    def: &RequestDef,
    requests: &Requests,
    spec: &Spec,
    unions: &Unions,
    overrides: &Overrides,
) -> Result<TokenStream, String> {
    let name = format_ident!("{}", def.name);
    let summary = match &def.description {
        Some(text) => sentence(text),
        None => {
            return Err(format!(
                "[schema_doc] has no doc for the request type `{}`, and no method or other type \
                 says what it is for",
                def.source
            ));
        }
    };
    let visibility = READ_BACK
        .contains(&def.name.as_str())
        .then(|| quote! { pub(crate) });
    let mut fields = Vec::new();
    // The required fields `new` takes: where each stands among the
    // arguments, its parameter, and its list item in the docs.
    let mut arguments = Vec::new();
    // The fields with one legal value, which `new` fills in by itself.
    let mut filled = Vec::new();
    let mut inits = Vec::new();
    let mut setters = Vec::new();
    let mut writes = Vec::new();
    // Runtime reports of the deprecated optional fields this body sets.
    let mut notes = Vec::new();
    let http = quote! { http };
    let mut idents = BTreeSet::new();
    // The `Debug` output, field by field, with credentials left out.
    let mut debug_fields = Vec::new();
    let mut has_secret = false;
    for (json, schema) in &def.properties {
        if overrides
            .request_ignored
            .contains_key(&format!("{}.{json}", def.source))
        {
            continue;
        }
        let schema = deref_aliases(schema, spec, 0);
        let ctx = Context {
            locations: &requests.locations,
            unions,
            overrides,
            owner: &def.source,
            field: json,
        };
        let (ty, nullable) = types::resolve(&schema, &ctx)?;
        let ty = request_type(ty, &def.source, json, overrides)?;
        let ty = field_type(ty, &format!("{}.{json}", def.source), overrides)?;
        overrides.note_raw(&ty, &def.source, json);
        let rust = naming::value_name(json);
        if !idents.insert(rust.clone()) {
            return Err(format!("{}: two fields map to `{rust}`", def.source));
        }
        let field = format_ident!("{rust}");
        if is_secret_field(json) {
            has_secret = true;
            debug_fields.push(quote! { .field(#rust, &format_args!("<redacted>")) });
        } else {
            debug_fields.push(quote! { .field(#rust, &self.#field) });
        }
        let inner = http_tokens(&ty);
        let item = format!("{}.{json}", def.source);
        let Some(text) = overrides.field_doc.get(&item).map(|text| text.trim()) else {
            return Err(format!(
                "request field `{item}` has no documentation: add it to \
                 [field_doc] in {}",
                crate::overrides::REQUEST_DOCS
            ));
        };
        let doc = docs(text);
        let deprecated = overrides.deprecations.attribute(&item);
        let record = overrides
            .deprecations
            .record(&item, &format!("{}.{json}", def.name), &http);
        let fixed = overrides.request_required.get(&item).copied();
        let required = fixed.unwrap_or_else(|| def.required.iter().any(|r| r == json));
        let nullable = nullable && fixed != Some(true);
        let (arg, convert) = argument(&ty, &field, &requests.unions);
        if required {
            let full = if nullable {
                quote! { Option<#inner> }
            } else {
                inner.clone()
            };
            let (arg, convert) = if nullable {
                (full.clone(), quote! { #field })
            } else {
                (arg, convert)
            };
            fields.push(quote! { #visibility #field: #full, });
            let fixed = if nullable {
                None
            } else {
                only_value(&schema, spec, overrides)
                    .map_err(|error| format!("request field `{item}`: {error}"))?
            };
            if let Some(variant) = fixed {
                filled.push(filled_doc(json, &inner, &variant));
                let variant = format_ident!("{variant}");
                inits.push(quote! { #field: #inner::#variant, });
            } else {
                arguments.push((
                    argument_place(&rust, &ty),
                    quote! { #field: #arg },
                    argument_doc(&rust, text),
                ));
                if field == convert.to_string() {
                    inits.push(quote! { #field, });
                } else {
                    inits.push(quote! { #field: #convert, });
                }
            }
            let value = match ty {
                RustType::Wire(_) => quote! { crate::request::bare_hex(&self.#field) },
                _ => quote! { self.#field },
            };
            writes.push(quote! { state.serialize_entry(#json, &#value)?; });
        } else if def.patch && nullable {
            let clear = format_ident!("clear_{rust}");
            let clear_doc = docs(&format!(
                "Sends `{json}` as `null`, which clears it.\n\
                 See [`{rust}`](Self::{rust}) for what the field holds."
            ));
            fields.push(quote! { #visibility #field: rda_model::patch::Patch<#inner>, });
            inits.push(quote! { #field: rda_model::patch::Patch::Absent, });
            setters.push(quote! {
                #doc
                #deprecated
                pub fn #field(mut self, #field: #arg) -> Self {
                    self.#field = rda_model::patch::Patch::Set(#convert);
                    self
                }
                #clear_doc
                pub fn #clear(mut self) -> Self {
                    self.#field = rda_model::patch::Patch::Null;
                    self
                }
            });
            writes.push(quote! {
                if !self.#field.is_absent() {
                    state.serialize_entry(#json, &self.#field)?;
                }
            });
            if !record.is_empty() {
                notes.push(quote! {
                    if !self.#field.is_absent() {
                        #record
                    }
                });
            }
        } else {
            fields.push(quote! { #visibility #field: Option<#inner>, });
            inits.push(quote! { #field: None, });
            setters.push(quote! {
                #doc
                #deprecated
                pub fn #field(mut self, #field: #arg) -> Self {
                    self.#field = Some(#convert);
                    self
                }
            });
            writes.push(quote! {
                if let Some(value) = &self.#field {
                    state.serialize_entry(#json, value)?;
                }
            });
            if !record.is_empty() {
                notes.push(quote! {
                    if self.#field.is_some() {
                        #record
                    }
                });
            }
        }
    }
    arguments.sort_by(|(a, ..), (b, ..)| a.cmp(b));
    let (params, arguments): (Vec<_>, Vec<_>) = arguments
        .into_iter()
        .map(|(_, param, doc)| (param, doc))
        .unzip();
    let mut new_doc = if params.is_empty() {
        "An empty body; set fields with the setters.".to_owned()
    } else {
        "A body with the required fields; set the others with the setters.".to_owned()
    };
    if !filled.is_empty() {
        write!(
            new_doc,
            "\n\nAlready filled in, with the only value Discord takes here: {}.",
            filled.join(" and ")
        )
        .expect("writing to a string cannot fail");
    }
    if !arguments.is_empty() {
        write!(new_doc, "\n\n# Arguments\n\n{}", arguments.join("\n"))
            .expect("writing to a string cannot fail");
    }
    let new_doc = docs(&new_doc);
    // Only the endpoints that take this body directly call it, so a body
    // used only inside another one leaves it unused.
    let note = (!notes.is_empty()).then(|| {
        quote! {
            impl #name {
                /// Reports each deprecated field this body sets to `http`,
                /// which warns once per field and counts every use.
                #[allow(dead_code)]
                pub(crate) fn note_deprecated(&self, http: &crate::client::Http) {
                    #( #notes )*
                }
            }
        }
    });
    let default = params.is_empty().then(|| {
        quote! {
            impl Default for #name {
                fn default() -> Self {
                    Self::new()
                }
            }
        }
    });
    // A body carrying a credential (an OAuth2 access token, a client
    // secret) gets a `Debug` that leaves it out, so logging a request
    // never logs the credential.
    let (derives, debug_impl) = if has_secret {
        let label = name.to_string();
        (
            quote! { #[derive(Clone, PartialEq)] },
            quote! {
                impl core::fmt::Debug for #name {
                    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                        f.debug_struct(#label)
                            #( #debug_fields )*
                            .finish()
                    }
                }
            },
        )
    } else {
        (quote! { #[derive(Clone, Debug, PartialEq)] }, quote! {})
    };
    Ok(quote! {
        #[doc = #summary]
        #derives
        #[must_use]
        pub struct #name {
            #( #fields )*
        }

        #debug_impl

        impl #name {
            #new_doc
            #[allow(clippy::new_without_default, clippy::too_many_arguments)]
            pub fn new(#( #params ),*) -> Self {
                Self { #( #inits )* }
            }

            #( #setters )*
        }

        #default

        #note

        impl serde_core::Serialize for #name {
            fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde_core::ser::SerializeMap as _;
                let mut state = serializer.serialize_map(None)?;
                #( #writes )*
                state.end()
            }
        }
    })
}

/// What the docs of `new` say about the field `json` that it fills in with
/// `variant` of the enum `ty`.
fn filled_doc(json: &str, ty: &TokenStream, variant: &str) -> String {
    let path = ty.to_string().replace(' ', "");
    let name = path.rsplit("::").next().unwrap_or(&path);
    format!("`{json}` is\n[`{name}::{variant}`]({path}::{variant})")
}

/// The variant a field must have, when its schema allows one value of a
/// shared enum (`{"enum": [1], "allOf": [{"$ref": "AutomodActionType"}]}`).
///
/// An enum that has only one value so far does not count: Discord may add
/// another one, and the constructor would then have to change.
fn only_value(
    schema: &Schema,
    spec: &Spec,
    overrides: &Overrides,
) -> Result<Option<String>, String> {
    let Schema::Fixed { values, .. } = schema else {
        return Ok(None);
    };
    let ([value], Some(name)) = (values.as_slice(), unions::fixed_enum(schema)) else {
        return Ok(None);
    };
    unions::enum_variant_name(spec, &name, value, overrides)?
        .map(Some)
        .ok_or_else(|| format!("its only value {value} is not a named value of `{name}`"))
}

/// The type of the request field `item`: `ty`, or what `[request_field_type]`
/// names for a field whose schema allows more than one JSON type.
fn field_type(ty: RustType, item: &str, overrides: &Overrides) -> Result<RustType, String> {
    let Some(kind) = overrides.request_field_type.get(item) else {
        return Ok(ty);
    };
    if !matches!(ty, RustType::Raw) {
        return Err(format!(
            "[request_field_type] `{item}` already has a type in the schema"
        ));
    }
    match kind.strip_prefix("ids:") {
        Some(marker) => Ok(RustType::Vec(Box::new(RustType::Id(marker.to_owned())))),
        None if kind == "text" => Ok(RustType::Str),
        None => Err(format!(
            "[request_field_type] `{item}`: `{kind}` is neither `ids:Marker` nor `text`"
        )),
    }
}

/// Where the field `rust` of the type `ty` stands among the arguments of
/// `new`, as a sort key. Every constructor takes its arguments in the same
/// order: IDs (`id` before the others, and a `custom_id` among them), the
/// kind, the key, the name, the title, the description, then the rest by
/// name, a start before its end. Several of them take text, so only a common
/// order tells a caller which is which.
fn argument_place(rust: &str, ty: &RustType) -> (usize, String) {
    let place = match rust {
        "id" => 0,
        "custom_id" => 1,
        _ if matches!(ty, RustType::Id(_)) => 1,
        "kind" => 2,
        _ if rust.ends_with("_type") => 2,
        "key" => 3,
        "name" => 4,
        "title" => 5,
        "description" => 6,
        // A start and an end time are two times of the same type.
        _ if rust.ends_with("_start_time") => 8,
        _ if rust.ends_with("_end_time") => 9,
        _ => 7,
    };
    (place, rust.to_owned())
}

/// A list item for the `# Arguments` section of `new`: the argument name
/// and the first paragraph of its field doc, with continuation lines
/// indented so they stay in the item.
fn argument_doc(rust: &str, text: &str) -> String {
    let first = text.split("\n\n").next().unwrap_or_default();
    let mut lines = first.lines();
    let mut item = format!("- `{rust}`: {}", lines.next().unwrap_or_default());
    for line in lines {
        item.push_str("\n  ");
        item.push_str(line);
    }
    item
}

/// Whether a request body field holds a credential, by its JSON name:
/// `token`, `*_token`, `*_tokens` or anything with `secret` in it.
fn is_secret_field(json: &str) -> bool {
    json == "token"
        || json.ends_with("_token")
        || json.ends_with("_tokens")
        || json.contains("secret")
}

/// The properties of an operation's inline JSON body, or of one entry when
/// the body is a list of inline objects; `None` when the body is a named
/// schema or there is no JSON body. Their `[field_doc]` entries are keyed
/// by the operation ID.
pub fn inline_properties(operation: &crate::openapi::Operation) -> Option<&[(String, Schema)]> {
    let body = json_body(operation)?;
    match body {
        Schema::Object { properties, .. } => Some(properties),
        other => match array_items(other)? {
            Schema::Object { properties, .. } => Some(properties),
            _ => None,
        },
    }
}

/// Adjusts a resolved type for a request: images are uploaded as files
/// (`ImageData`), not hashes, permission sets are sent as strings even where
/// the spec says integer (discord-api-spec#11), and fields with a
/// hand-written model type (`[custom_type]`, such as the nonce, or
/// `[flags_type]`, such as message flags) use it.
fn request_type(
    ty: RustType,
    owner: &str,
    json: &str,
    overrides: &Overrides,
) -> Result<RustType, String> {
    if let Some(path) = overrides.custom_type(owner, json) {
        let list = path.strip_prefix('[').and_then(|p| p.strip_suffix(']'));
        let (module, name) = list
            .unwrap_or(path)
            .rsplit_once("::")
            .ok_or_else(|| format!("[custom_type] {json}: write the type as `module::Type`"))?;
        let ty = RustType::Named {
            module: module.to_owned(),
            name: name.to_owned(),
        };
        return Ok(match list {
            Some(_) => RustType::Vec(Box::new(ty)),
            None => ty,
        });
    }
    if let Some((module, name)) = overrides.flags_type(owner, json)? {
        return Ok(RustType::Flags { module, name });
    }
    if let Some(ty) = overrides.wire_type(owner, json)? {
        return Ok(match ty {
            // A color in a request is written as its number anyway.
            RustType::Wire(crate::wire::Form::ColorNumber) => RustType::Named {
                module: "color".to_owned(),
                name: "Color".to_owned(),
            },
            colors @ RustType::Wire(crate::wire::Form::BareHexColors) => colors,
            RustType::Wire(_) => {
                return Err(format!(
                    "[wire_type] {owner}.{json}: a request writes only `color`, \
                     `bare_hex_colors`, `u32` and `u64`"
                ));
            }
            other => other,
        });
    }
    let permissions = matches!(
        overrides.field_type.get(json),
        Some(crate::overrides::FieldType::Permissions)
    );
    Ok(match ty {
        RustType::ImageHash => RustType::Named {
            module: "crate::builders".to_owned(),
            name: "ImageData".to_owned(),
        },
        RustType::Presence => RustType::Raw,
        RustType::Int if permissions => RustType::Permissions,
        // The schema lets lists and maps hold `null`, which means nothing.
        RustType::Vec(inner) => RustType::Vec(Box::new(not_null(*inner))),
        RustType::Map { key, value } => RustType::Map {
            key,
            value: Box::new(not_null(*value)),
        },
        other => other,
    })
}

/// `T` for an `Option<T>`, and any other type as it is.
fn not_null(ty: RustType) -> RustType {
    match ty {
        RustType::Option(inner) => *inner,
        other => other,
    }
}

/// Whether `ty` is a request union (generated or hand-written), whose
/// setters take anything that converts into it.
fn is_union(ty: &RustType, unions: &RequestUnions) -> bool {
    matches!(ty, RustType::Named { module, name }
        if unions.values().any(|u| &u.location.module == module && &u.location.name == name))
}

/// A setter's argument type and the expression that converts it.
fn argument(
    ty: &RustType,
    field: &proc_macro2::Ident,
    unions: &RequestUnions,
) -> (TokenStream, TokenStream) {
    match ty {
        RustType::Str => (
            quote! { impl Into<rda_model::str::Str> },
            quote! { #field.into() },
        ),
        RustType::Wire(crate::wire::Form::BareHexColors) => (
            quote! { impl IntoIterator<Item = impl Into<rda_model::color::Color>> },
            quote! { #field.into_iter().map(Into::into).collect() },
        ),
        // Value types that something simpler converts into: a number, the
        // checked colors of `rda_model::guild::RoleColors`, or an ID.
        RustType::Named { module, name }
            if module == "color" && name == "Color"
                || name == "RoleColors"
                || name == "AttachmentRef" =>
        {
            let named = http_tokens(ty);
            (quote! { impl Into<#named> }, quote! { #field.into() })
        }
        named if is_union(named, unions) => {
            let named = http_tokens(named);
            (quote! { impl Into<#named> }, quote! { #field.into() })
        }
        RustType::Vec(inner) if is_union(inner, unions) => {
            let inner = http_tokens(inner);
            (
                quote! { impl IntoIterator<Item = impl Into<#inner>> },
                quote! { #field.into_iter().map(Into::into).collect() },
            )
        }
        RustType::Vec(inner) if **inner == RustType::Str => (
            quote! { impl IntoIterator<Item = impl Into<rda_model::str::Str>> },
            quote! { #field.into_iter().map(Into::into).collect() },
        ),
        RustType::Vec(inner) => {
            let inner = http_tokens(inner);
            (
                quote! { impl IntoIterator<Item = #inner> },
                quote! { #field.into_iter().collect() },
            )
        }
        other => (http_tokens(other), quote! { #field }),
    }
}

/// The path of a generated type, seen from inside `rda-http`. A module
/// starting with `crate::` is a hand-written `rda-http` module.
fn type_path(location: &Location) -> TokenStream {
    let name = format_ident!("{}", location.name);
    if location.module == MODULE {
        quote! { crate::api::#name }
    } else if location.module.starts_with("crate::") {
        let segments = location
            .module
            .split("::")
            .skip(1)
            .map(|s| format_ident!("{s}"));
        quote! { crate #( :: #segments )* :: #name }
    } else {
        let module = format_ident!("{}", location.module);
        quote! { rda_model::#module::#name }
    }
}

/// A type's tokens, seen from inside `rda-http`.
pub fn http_tokens(ty: &RustType) -> TokenStream {
    match ty {
        RustType::Id(marker) => {
            let marker = format_ident!("{marker}Marker");
            quote! { rda_model::id::Id<rda_model::id::marker::#marker> }
        }
        RustType::Str => quote! { rda_model::str::Str },
        RustType::Timestamp => quote! { rda_model::timestamp::Timestamp },
        RustType::ImageHash => quote! { rda_model::image_hash::ImageHash },
        RustType::Permissions => quote! { rda_model::permissions::Permissions },
        RustType::Bool | RustType::Presence => quote! { bool },
        RustType::Int => quote! { i64 },
        RustType::UInt32 => quote! { u32 },
        RustType::UInt64 => quote! { u64 },
        RustType::Float => quote! { f64 },
        RustType::Raw => quote! { rda_model::raw::RawValue },
        RustType::Wire(crate::wire::Form::BareHexColors) => {
            quote! { Vec<rda_model::color::Color> }
        }
        RustType::Wire(form) => unreachable!("no request writes {form:?}"),
        RustType::Flags { module, name } => {
            let module = format_ident!("{module}");
            let name = format_ident!("{name}");
            quote! { rda_model::#module::#name }
        }
        RustType::Named { module, name } => type_path(&Location {
            module: module.clone(),
            name: name.clone(),
        }),
        RustType::Option(inner) => {
            let inner = http_tokens(inner);
            quote! { Option<#inner> }
        }
        RustType::Vec(inner) => {
            let inner = http_tokens(inner);
            quote! { Vec<#inner> }
        }
        RustType::Map { key, value } => {
            let (key, value) = (http_tokens(key), http_tokens(value));
            quote! { std::collections::BTreeMap<#key, #value> }
        }
        RustType::Boxed(inner) => {
            let inner = http_tokens(inner);
            quote! { Box<#inner> }
        }
    }
}

/// Replaces references to schemas that are not generated types (aliases such
/// as a constrained string, or a map) by the schema itself.
fn deref_aliases(schema: &Schema, spec: &Spec, depth: u8) -> Schema {
    let again = |s: &Schema| deref_aliases(s, spec, depth + 1);
    if depth > 8 {
        return schema.clone();
    }
    match schema {
        Schema::Ref(name)
            if !matches!(name.as_str(), "SnowflakeType" | "Int53Type" | "UInt32Type") =>
        {
            match spec.schemas.get(name) {
                Some(Schema::Object { properties, .. }) if !properties.is_empty() => schema.clone(),
                Some(Schema::Enum { .. }) | None => schema.clone(),
                Some(other) => again(other),
            }
        }
        Schema::Array(items) => Schema::Array(Box::new(again(items))),
        Schema::OneOf(items) => Schema::OneOf(items.iter().map(again).collect()),
        Schema::AnyOf(items) => Schema::AnyOf(items.iter().map(again).collect()),
        Schema::AllOf(items) => Schema::AllOf(items.iter().map(again).collect()),
        other => other.clone(),
    }
}

/// Pushes the names of all schemas `schema` refers to.
fn refs(schema: &Schema, out: &mut Vec<String>) {
    match schema {
        Schema::Ref(name) => out.push(name.clone()),
        Schema::Object {
            properties,
            additional,
            ..
        } => {
            for (_, property) in properties {
                refs(property, out);
            }
            if let Some(additional) = additional {
                refs(additional, out);
            }
        }
        Schema::Array(items) => refs(items, out),
        Schema::OneOf(items) | Schema::AnyOf(items) | Schema::AllOf(items) => {
            for item in items {
                refs(item, out);
            }
        }
        Schema::Fixed { inner, .. } => refs(inner, out),
        _ => {}
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::openapi::Operation;

    fn text(nullable: bool) -> Schema {
        let mut types = vec!["string".to_owned()];
        if nullable {
            types.push("null".to_owned());
        }
        Schema::Primitive {
            types,
            format: None,
        }
    }

    /// A spec with one `PATCH /shapes` operation for bots, whose inline body has a
    /// required `name`, a clearable `color` and an optional `label`.
    pub(crate) fn shape_spec() -> Spec {
        let body = Schema::Object {
            properties: vec![
                ("name".to_owned(), text(false)),
                ("color".to_owned(), text(true)),
                ("label".to_owned(), text(false)),
            ],
            required: vec!["name".to_owned()],
            additional: None,
        };
        let mut spec = Spec::default();
        spec.operations.push(Operation {
            id: "update_shape".to_owned(),
            method: "PATCH".to_owned(),
            path: "/shapes".to_owned(),
            parameters: Vec::new(),
            request: vec![body],
            responses: Vec::new(),
            params: Vec::new(),
            success: None,
            may_be_empty: false,
            security: vec![vec!["BotToken".to_owned()]],
            scopes: Vec::new(),
            content_types: vec!["application/json".to_owned()],
        });
        spec
    }

    /// The shape operation, whose body also has the required `fields`.
    fn shape_spec_with(fields: &[(&str, Schema)]) -> Spec {
        let mut spec = shape_spec();
        let operation = &mut spec.operations[0];
        let Schema::Object {
            properties,
            required,
            ..
        } = &mut operation.request[0]
        else {
            unreachable!("the body is an object");
        };
        for (name, schema) in fields {
            properties.push(((*name).to_owned(), schema.clone()));
            required.push((*name).to_owned());
        }
        spec
    }

    /// Overrides with a doc for each of `fields`.
    fn documented(fields: &[&str], more: &str) -> Overrides {
        let docs: String = fields
            .iter()
            .map(|field| format!("\"{field}\" = \"A doc.\"\n"))
            .collect();
        toml::from_str(&format!("{more}\n[field_doc]\n{docs}")).unwrap()
    }

    #[test]
    fn constructors_take_their_arguments_in_one_order() {
        let id = Schema::Ref("SnowflakeType".to_owned());
        let spec = shape_spec_with(&[
            ("a_end_time", text(false)),
            ("a_start_time", text(false)),
            ("about", text(false)),
            ("description", text(false)),
            ("key", text(false)),
            ("title", text(false)),
            ("type", text(false)),
            ("a_guild_id", id.clone()),
            ("id", id),
        ]);
        let order = [
            "id",
            "a_guild_id",
            "kind",
            "key",
            "name",
            "title",
            "description",
            "about",
            "a_start_time",
            "a_end_time",
        ];
        let docs: Vec<String> = ["type", "color", "label"]
            .iter()
            .chain(&order)
            .filter(|name| **name != "kind")
            .map(|name| format!("update_shape.{name}"))
            .collect();
        let docs: Vec<&str> = docs.iter().map(String::as_str).collect();
        let markers = "[id_marker.owner_field]\n\"update_shape.id\" = \"Role\"\n\
                       \"update_shape.a_guild_id\" = \"Guild\"\n";
        let overrides = documented(&docs, markers);
        let requests = collect(&spec, &BTreeMap::new(), &BTreeSet::new(), &overrides).unwrap();
        let code = emit(&requests, &spec, &Unions::new(), &overrides)
            .unwrap()
            .to_string();
        let new = code.split("pub fn new (").nth(1).unwrap();
        let new = new.split("-> Self").next().unwrap();
        let places: Vec<usize> = order
            .iter()
            .map(|name| {
                new.find(&format!("{name} :"))
                    .unwrap_or_else(|| panic!("{name}: {new}"))
            })
            .collect();
        assert!(places.is_sorted(), "{new}");
    }

    #[test]
    fn only_what_a_method_takes_is_generated() {
        let object = |field: &str, schema: Schema| Schema::Object {
            properties: vec![(field.to_owned(), schema)],
            required: Vec::new(),
            additional: None,
        };
        let reference = |name: &str| Schema::Ref(name.to_owned());
        let mut spec = shape_spec_with(&[("part", reference("Part"))]);
        spec.schemas = [
            ("Part", object("inner", reference("Inner"))),
            ("Inner", object("text", text(false))),
            ("Used", object("text", text(false))),
            ("Unused", object("text", text(false))),
        ]
        .into_iter()
        .map(|(name, schema)| (name.to_owned(), schema))
        .collect();
        // An operation without a bot token gets no method.
        let mut other = spec.operations[0].clone();
        other.id = "other".to_owned();
        other.security = Vec::new();
        other.request = vec![object(
            "list",
            Schema::Array(Box::new(Schema::OneOf(vec![reference("Used")]))),
        )];
        let mut more = other.clone();
        more.id = "more".to_owned();
        more.request = vec![reference("Unused")];
        spec.operations.extend([other, more]);

        let names = |tables: &str| -> Result<Vec<String>, String> {
            let overrides: Overrides = toml::from_str(tables).unwrap();
            let requests = collect(&spec, &BTreeMap::new(), &BTreeSet::new(), &overrides)?;
            Ok(requests.defs.into_keys().collect())
        };
        assert_eq!(names("").unwrap(), ["Inner", "Part", "UpdateShapeRequest"]);
        assert_eq!(
            names("request_used = [\"Used\"]").unwrap(),
            ["Inner", "Part", "UpdateShapeRequest", "Used"]
        );
        // A field no setter offers needs no type either.
        assert_eq!(
            names("[request_ignored]\n\"Part.inner\" = \"ignored\"").unwrap(),
            ["Part", "UpdateShapeRequest"]
        );
        let error = names("request_used = [\"Inner\"]").unwrap_err();
        assert!(error.contains("remove the entry"), "{error}");
        let error = names("request_used = [\"Missing\"]").unwrap_err();
        assert!(error.contains("no request schema"), "{error}");

        let docs = |field: &str| {
            let overrides = documented(&["Part.inner", "update_shape.name", field], "");
            let requests = collect(&spec, &BTreeMap::new(), &BTreeSet::new(), &overrides).unwrap();
            requests.check_docs(&overrides)
        };
        assert_eq!(docs("Inner.text"), Ok(()));
        let error = docs("Unused.text").unwrap_err();
        assert!(error.contains("remove their docs: Unused.text"), "{error}");
    }

    #[test]
    fn field_docs_document_setters_and_constructor_arguments() {
        let spec = shape_spec();
        let overrides: Overrides = toml::from_str(
            "[field_doc]\n\
             \"update_shape.name\" = \"The shape's name.\\n\\nSecond paragraph.\"\n\
             \"update_shape.color\" = \"The fill color.\"\n\
             \"update_shape.label\" = \"A label.\"\n",
        )
        .unwrap();
        let requests = collect(&spec, &BTreeMap::new(), &BTreeSet::new(), &overrides).unwrap();
        let code = emit(&requests, &spec, &Unions::new(), &overrides)
            .unwrap()
            .to_string();
        assert!(code.contains("\" The fill color.\""), "{code}");
        // Only the first paragraph goes into the argument list.
        assert!(code.contains("\" # Arguments\""), "{code}");
        assert!(code.contains("\" - `name`: The shape's name.\""), "{code}");
        assert!(!code.contains("Second paragraph"), "{code}");
        assert!(
            code.contains("See [`color`](Self::color) for what the field holds"),
            "{code}"
        );
    }

    #[test]
    fn request_fields_without_docs_are_an_error() {
        let spec = shape_spec();
        let overrides: Overrides = toml::from_str(
            "[field_doc]\n\
             \"update_shape.name\" = \"The shape's name.\"\n\
             \"update_shape.color\" = \"The fill color.\"\n",
        )
        .unwrap();
        let requests = collect(&spec, &BTreeMap::new(), &BTreeSet::new(), &overrides).unwrap();
        let error = emit(&requests, &spec, &Unions::new(), &overrides).unwrap_err();
        assert!(error.contains("`update_shape.label`"), "{error}");
        assert!(error.contains(crate::overrides::REQUEST_DOCS), "{error}");
    }

    /// [`shape_spec`] with a required `type` that takes only `values` of
    /// `ShapeTypes`, and its generated code.
    fn shape_with_type(values: &[i64]) -> Result<String, String> {
        let mut spec = shape_spec();
        let variant = |name: &str, value: i64| crate::openapi::EnumVariant {
            name: Some(name.to_owned()),
            value: value.into(),
            description: None,
        };
        spec.schemas.insert(
            "ShapeTypes".to_owned(),
            Schema::Enum {
                base: "integer".to_owned(),
                variants: vec![variant("ROUND", 1), variant("SQUARE", 2)],
            },
        );
        let Schema::Object {
            properties,
            required,
            ..
        } = &mut spec.operations[0].request[0]
        else {
            panic!("the body is an object");
        };
        let shared = Schema::Ref("ShapeTypes".to_owned());
        properties.push((
            "type".to_owned(),
            Schema::Fixed {
                inner: Box::new(Schema::AllOf(vec![shared])),
                values: values.iter().map(|value| (*value).into()).collect(),
            },
        ));
        required.push("type".to_owned());
        let overrides: Overrides = toml::from_str(
            "[field_doc]\n\
             \"update_shape.name\" = \"The shape's name.\"\n\
             \"update_shape.color\" = \"The fill color.\"\n\
             \"update_shape.label\" = \"A label.\"\n\
             \"update_shape.type\" = \"What the shape is.\"\n",
        )
        .unwrap();
        let model = BTreeMap::from([(
            "ShapeTypes".to_owned(),
            Location {
                module: "shape".to_owned(),
                name: "ShapeTypes".to_owned(),
            },
        )]);
        let requests = collect(&spec, &model, &BTreeSet::new(), &overrides)?;
        emit(&requests, &spec, &Unions::new(), &overrides).map(|code| code.to_string())
    }

    #[test]
    fn a_field_with_one_legal_value_is_filled_in() {
        let code = shape_with_type(&[2]).unwrap();
        assert!(
            code.contains("pub fn new (name : impl Into < rda_model :: str :: Str >) -> Self"),
            "{code}"
        );
        assert!(
            code.contains("kind : rda_model :: shape :: ShapeTypes :: Square"),
            "{code}"
        );
        assert!(
            code.contains("[`ShapeTypes::Square`](rda_model::shape::ShapeTypes::Square)"),
            "{code}"
        );
    }

    #[test]
    fn a_field_with_a_choice_is_an_argument() {
        let code = shape_with_type(&[1, 2]).unwrap();
        assert!(
            code.contains("pub fn new (kind : rda_model :: shape :: ShapeTypes , name"),
            "{code}"
        );
        let error = shape_with_type(&[3]).unwrap_err();
        assert!(error.contains("`update_shape.type`"), "{error}");
    }

    #[test]
    fn inline_bodies_expose_their_properties() {
        let spec = shape_spec();
        let names: Vec<&str> = inline_properties(&spec.operations[0])
            .unwrap()
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(names, ["name", "color", "label"]);
    }
}

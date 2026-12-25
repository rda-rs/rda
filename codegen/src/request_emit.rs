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
    /// An object with no properties: the endpoint takes no body, so none
    /// is sent (Discord's spec declares such bodies, for example for
    /// `unban_user_from_guild`).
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
            let rust = naming::type_name(&name);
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
                    Some(Schema::Object { properties, .. }) if properties.is_empty() => {
                        BodyType::Empty
                    }
                    _ => BodyType::Unsupported(format!("body schema `{name}` is not an object")),
                },
            },
            Schema::Object {
                properties,
                required,
                ..
            } if !properties.is_empty() => {
                let rust = format!("{}Request", naming::pascal_case(&operation.id));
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
            Schema::Object { properties, .. } if properties.is_empty() => BodyType::Empty,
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
                    let rust = format!("{}RequestItem", naming::pascal_case(&operation.id));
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
                                operation.id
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
    describe(&mut defs, &locations, &bodies, &unions, spec, overrides);
    Ok(Requests {
        defs,
        bodies,
        unions,
        locations,
    })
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
        let method = naming::value_name(&operation.id);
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
        let text = if let Some(methods) = methods.get(&def.name) {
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
        None => format!("The `{}` request body.", def.source),
    };
    let mut fields = Vec::new();
    let mut params = Vec::new();
    // The docs of the required fields `new` takes, one list item each.
    let mut arguments = Vec::new();
    // The same for `typed`, which leaves out the fields with one legal value,
    // and what it passes to `new`.
    let mut typed = Typed::default();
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
        let mut doc = docs(text);
        if let Some(kind) = overrides.typed_setter.get(&item) {
            if !matches!(ty, RustType::Raw) {
                return Err(format!("[typed_setter] `{item}` is not raw JSON"));
            }
            let set = if def.patch && nullable {
                quote! { rda_model::patch::Patch::Set }
            } else {
                quote! { Some }
            };
            setters.push(typed_setter(&item, kind, &rust, text, &set)?);
            doc = docs(&format!(
                "{text}\n\nTakes raw JSON; [`with_{rust}`](Self::with_{rust}) takes typed values."
            ));
        }
        let deprecated = overrides.deprecations.attribute(&item);
        let record = overrides.deprecations.record(&item, &http);
        let required = def.required.iter().any(|r| r == json);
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
            fields.push(quote! { #field: #full, });
            let fixed = if nullable {
                None
            } else {
                only_value(&schema, spec, overrides)
                    .map_err(|error| format!("request field `{item}`: {error}"))?
            };
            if let Some(variant) = fixed {
                typed.fill(json, &rust, &inner, &variant);
            } else {
                typed.params.push(quote! { #field: #arg });
                typed.arguments.push(argument_doc(&rust, text));
                typed.values.push(quote! { #field });
            }
            params.push(quote! { #field: #arg });
            arguments.push(argument_doc(&rust, text));
            if field == convert.to_string() {
                inits.push(quote! { #field, });
            } else {
                inits.push(quote! { #field: #convert, });
            }
            writes.push(quote! { state.serialize_entry(#json, &self.#field)?; });
        } else if def.patch && nullable {
            let clear = format_ident!("clear_{rust}");
            let clear_doc = docs(&format!(
                "Sends `{json}` as `null`, which clears it.\n\
                 See [`{rust}`](Self::{rust}) for what the field holds."
            ));
            fields.push(quote! { #field: rda_model::patch::Patch<#inner>, });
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
            fields.push(quote! { #field: Option<#inner>, });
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
    let new_doc = if params.is_empty() {
        docs("An empty body; set fields with the setters.")
    } else {
        let hint = typed.hint();
        docs(&format!(
            "A body with the required fields; set the others with the setters.{hint}\n\n\
             # Arguments\n\n{}",
            arguments.join("\n")
        ))
    };
    if !typed.filled.is_empty() && !idents.insert("typed".to_owned()) {
        return Err(format!(
            "{}: the field `typed` clashes with the constructor of that name",
            def.source
        ));
    }
    let typed_constructor = typed.emit();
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

            #typed_constructor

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

/// The `typed` constructor of a request struct: `new` without the fields
/// that have only one legal value.
#[derive(Default)]
struct Typed {
    /// The parameters it still takes.
    params: Vec<TokenStream>,
    /// Their docs, one list item each.
    arguments: Vec<String>,
    /// What it passes to `new`, in the order of `new`'s parameters.
    values: Vec<TokenStream>,
    /// The fields it fills in: the argument of `new` and a doc phrase.
    filled: Vec<(String, String)>,
}

impl Typed {
    /// Fills the field `json` (`rust` in `new`) with `variant` of the enum
    /// `ty`.
    fn fill(&mut self, json: &str, rust: &str, ty: &TokenStream, variant: &str) {
        let path = ty.to_string().replace(' ', "");
        let name = path.rsplit("::").next().unwrap_or(&path);
        self.filled.push((
            rust.to_owned(),
            format!("`{json}` is\n[`{name}::{variant}`]({path}::{variant})"),
        ));
        let variant = format_ident!("{variant}");
        self.values.push(quote! { #ty::#variant });
    }

    /// The sentence in the docs of `new` that points here, or nothing.
    fn hint(&self) -> String {
        if self.filled.is_empty() {
            return String::new();
        }
        let names: BTreeSet<String> = self
            .filled
            .iter()
            .map(|(rust, _)| format!("`{rust}`"))
            .collect();
        format!(
            "\n\n[`typed`](Self::typed) does the same without {}, which can only have\n\
             one value here.",
            list(&names)
        )
    }

    /// The constructor, or nothing when every field is a choice.
    fn emit(&self) -> TokenStream {
        if self.filled.is_empty() {
            return TokenStream::new();
        }
        let Self {
            params,
            arguments,
            values,
            filled,
        } = self;
        let phrases: Vec<&str> = filled.iter().map(|(_, phrase)| phrase.as_str()).collect();
        let mut text = format!(
            "Like [`new`](Self::new), with the only value Discord takes already filled\n\
             in: {}.",
            phrases.join(" and ")
        );
        if !arguments.is_empty() {
            text.push_str("\n\n# Arguments\n\n");
            text.push_str(&arguments.join("\n"));
        }
        let doc = docs(&text);
        quote! {
            #doc
            #[allow(clippy::too_many_arguments)]
            pub fn typed(#( #params ),*) -> Self {
                Self::new(#( #values ),*)
            }
        }
    }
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

/// The second setter `with_<field>` of the raw JSON field `item`, which takes
/// typed values: `ids:Marker` a list of IDs, `text` a string.
fn typed_setter(
    item: &str,
    kind: &str,
    rust: &str,
    text: &str,
    set: &TokenStream,
) -> Result<TokenStream, String> {
    let field = format_ident!("{rust}");
    let setter = format_ident!("with_{rust}");
    let doc = docs(&format!(
        "{text}\n\nSets the same field as [`{rust}`](Self::{rust}), from typed values."
    ));
    let (argument, value) = if let Some(marker) = kind.strip_prefix("ids:") {
        let marker = format_ident!("{marker}Marker");
        (
            quote! { impl IntoIterator<Item = rda_model::id::Id<rda_model::id::marker::#marker>> },
            quote! {
                rda_model::raw::RawValue::Array(
                    #field
                        .into_iter()
                        .map(|id| rda_model::raw::RawValue::String(id.get().to_string().into()))
                        .collect(),
                )
            },
        )
    } else if kind == "text" {
        (
            quote! { impl Into<rda_model::str::Str> },
            quote! { rda_model::raw::RawValue::String(#field.into()) },
        )
    } else {
        return Err(format!(
            "[typed_setter] `{item}`: `{kind}` is neither `ids:Marker` nor `text`"
        ));
    };
    Ok(quote! {
        #doc
        pub fn #setter(mut self, #field: #argument) -> Self {
            self.#field = #set(#value);
            self
        }
    })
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

/// Adjusts a resolved type for a request: images are uploaded as data URIs
/// (strings), not hashes, permission sets are sent as strings even where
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
        let (module, name) = path
            .split_once("::")
            .ok_or_else(|| format!("[custom_type] {json}: write the type as `module::Type`"))?;
        return Ok(RustType::Named {
            module: module.to_owned(),
            name: name.to_owned(),
        });
    }
    if let Some((module, name)) = overrides.flags_type(owner, json)? {
        return Ok(RustType::Flags { module, name });
    }
    let permissions = matches!(
        overrides.field_type.get(json),
        Some(crate::overrides::FieldType::Permissions)
    );
    Ok(match ty {
        RustType::ImageHash => RustType::Str,
        RustType::Presence => RustType::Raw,
        RustType::Int if permissions => RustType::Permissions,
        other => other,
    })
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
        // Hand-written value types that convert from plain values.
        RustType::Named { module, name } if module == "color" && name == "Color" => {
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
        RustType::Float => quote! { f64 },
        RustType::Raw => quote! { rda_model::raw::RawValue },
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
        RustType::Map(inner) => {
            let inner = http_tokens(inner);
            quote! { std::collections::BTreeMap<rda_model::str::Str, #inner> }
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

    /// A spec with one `PATCH /shapes` operation whose inline body has a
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
            security: Vec::new(),
            scopes: Vec::new(),
            content_types: vec!["application/json".to_owned()],
        });
        spec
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
    fn a_field_with_one_legal_value_gets_a_constructor_without_it() {
        let code = shape_with_type(&[2]).unwrap();
        // `new` keeps its signature.
        assert!(
            code.contains(
                "pub fn new (name : impl Into < rda_model :: str :: Str > , \
                 kind : rda_model :: shape :: ShapeTypes) -> Self"
            ),
            "{code}"
        );
        assert!(
            code.contains(
                "pub fn typed (name : impl Into < rda_model :: str :: Str >) -> Self \
                 { Self :: new (name , rda_model :: shape :: ShapeTypes :: Square) }"
            ),
            "{code}"
        );
        assert!(
            code.contains("[`ShapeTypes::Square`](rda_model::shape::ShapeTypes::Square)"),
            "{code}"
        );
    }

    #[test]
    fn a_field_with_a_choice_gets_no_typed_constructor() {
        let code = shape_with_type(&[1, 2]).unwrap();
        assert!(!code.contains("typed"), "{code}");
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

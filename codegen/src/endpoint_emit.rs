//! Endpoint methods for `rda-http`: one method on `Api` (the view returned by
//! `Http::api`) per operation that accepts a bot token.
//!
//! The methods live on `Api` rather than on `Http` so that a new Discord
//! operation can never collide with a hand-written `Http` method.
//!
//! Each method builds the operation's `rda_http::route::Route` (template, major
//! parameter, encoded path) and returns `rda_http::request::Request<'_, T>`,
//! or a generated builder when the operation has optional query parameters.
//! Operations with a request body follow in a later stage.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use crate::naming;
use crate::openapi::{Operation, Param, Schema, Spec};
use crate::overrides::{EmptyAnswer, Overrides};

/// Where the endpoint methods are written, relative to the workspace.
pub const OUTPUT: &str = "crates/rda-http/src/generated/api/mod.rs";

/// Where the request body types are written, relative to the workspace.
pub const REQUESTS_OUTPUT: &str = "crates/rda-http/src/generated/api/requests.rs";

/// The Rust type of a response: a model type path, `None` for a body that has
/// no generated type (parsed as `RawResponse`).
pub type ResponseType<'a> = dyn Fn(&Schema) -> Option<TokenStream> + 'a;

/// What the emitter produced.
pub struct Endpoints {
    /// The `api.rs` file contents.
    pub tokens: TokenStream,
    /// How many operations got a method.
    pub generated: usize,
    /// Operations left out, with the reason. They are listed at the top of
    /// the generated file, so a schema update that adds one shows in the
    /// diff.
    pub skipped: Vec<String>,
}

/// Whether `operation` is generated as a method: it takes a bot token and
/// is not written by hand. Its body can still rule it out.
pub fn has_method(operation: &Operation, overrides: &Overrides) -> bool {
    operation.method != "GATEWAY"
        && !overrides.hand_written_endpoints.contains(&operation.id)
        && operation
            .security
            .iter()
            .any(|alternative| alternative == &["BotToken"])
}

/// Emits the endpoint methods of `spec`.
///
/// # Errors
///
/// Fails when an operation's path names a parameter it does not declare.
pub fn emit(
    spec: &Spec,
    overrides: &Overrides,
    requests: &crate::request_emit::Requests,
    response_type: &ResponseType<'_>,
) -> Result<Endpoints, String> {
    let mut methods = Vec::new();
    let mut builders = Vec::new();
    let mut json_types = BTreeSet::new();
    let mut skipped = Vec::new();
    for operation in &spec.operations {
        if operation.method == "GATEWAY" {
            continue;
        }
        if overrides.hand_written_endpoints.contains(&operation.id) {
            skipped.push(format!("{}: written by hand", operation.id));
            continue;
        }
        if !operation
            .security
            .iter()
            .any(|alternative| alternative == &["BotToken"])
        {
            skipped.push(format!("{}: no bot token authorization", operation.id));
            continue;
        }
        let body = if operation.content_types.is_empty() {
            None
        } else {
            match requests.bodies.get(&operation.id) {
                Some(crate::request_emit::BodyType::Typed(ty)) => Some(ty.clone()),
                Some(crate::request_emit::BodyType::Empty) => None,
                Some(crate::request_emit::BodyType::Unsupported(reason)) => {
                    skipped.push(format!("{}: {reason}", operation.id));
                    continue;
                }
                None => {
                    skipped.push(format!("{}: no JSON body (multipart only)", operation.id));
                    continue;
                }
            }
        };
        let output = match &operation.success {
            None => quote! { () },
            Some(_) if let Some(marker) = overrides.answer_counts.get(&operation.id) => {
                let marker = format_ident!("{marker}Marker");
                quote! {
                    std::collections::BTreeMap<rda_model::id::Id<rda_model::id::marker::#marker>, u64>
                }
            }
            Some(schema) => match response_type(schema) {
                Some(ty) => {
                    json_types.insert(ty.to_string());
                    ty
                }
                None => {
                    overrides.note_raw_item(operation.id.clone());
                    quote! { crate::client::RawResponse }
                }
            },
        };
        let empty = overrides.empty_answer.get(&operation.id);
        let output = match empty {
            Some(EmptyAnswer::Expected) => quote! { Option<#output> },
            Some(EmptyAnswer::Never) | None => output,
        };
        let query = Query { spec, requests };
        let (method, builder) = endpoint(operation, overrides, &query, &output, body.as_ref())?;
        methods.push(method);
        builders.extend(builder);
    }
    let generated = methods.len();
    // Grouped by the first path segment, so `Route::recognize` only scans
    // the templates under the requested top-level resource, and split into
    // segments here rather than on every request.
    let mut routes: Vec<_> = spec
        .operations
        .iter()
        .filter(|operation| operation.method != "GATEWAY")
        .collect();
    routes.sort_by_key(|operation| operation.path.split('/').nth(1));
    let routes = routes.into_iter().map(|operation| {
        let method = format_ident!("{}", naming::pascal_case(&operation.method.to_lowercase()));
        let template = &operation.path;
        let segments = template.trim_start_matches('/').split('/');
        quote! { (crate::route::Method::#method, #template, &[#(#segments),*]), }
    });
    let json: Vec<TokenStream> = json_types
        .iter()
        .map(|ty| ty.parse().map_err(|e| format!("{ty}: {e}")))
        .collect::<Result<_, _>>()?;
    check_docs(spec, overrides)?;
    let tokens = quote! {
        #(
            impl crate::request::FromResponse for #json {
                fn from_response(
                    route: &crate::route::Route,
                    response: crate::client::RawResponse,
                ) -> Result<Self, crate::error::HttpError> {
                    crate::request::parse_json(route, response)
                }
            }
        )*

        /// Every operation's method, path template and the template's
        /// segments, grouped by the first segment, for
        /// [`Route::recognize`](crate::route::Route::recognize).
        pub(crate) static ROUTES: &[crate::route::Template] = &[
            #( #routes )*
        ];

        impl<'a> crate::client::Api<'a> {
            #( #methods )*
        }

        #( #builders )*
    };
    Ok(Endpoints {
        tokens,
        generated,
        skipped,
    })
}

/// Fails for an entry of `endpoint_docs.toml`, `[query_default]`,
/// `[query_ids]`, `[query_marker]` or `[query]` that names nothing in the spec.
fn check_docs(spec: &Spec, overrides: &Overrides) -> Result<(), String> {
    let find = |id: &str| spec.operations.iter().find(|operation| operation.id == id);
    if let Some(id) = overrides.endpoint_doc.keys().find(|id| find(id).is_none()) {
        return Err(format!(
            "{}: `{id}` is no operation ID",
            crate::overrides::ENDPOINT_DOCS
        ));
    }
    let empty = overrides.empty_answer.keys();
    if let Some(id) = empty
        .into_iter()
        .find(|id| find(id).is_none_or(|op| !op.may_be_empty))
    {
        return Err(format!(
            "[empty_answer] `{id}` is no operation whose schema lists an answer without a body"
        ));
    }
    if let Some(id) = overrides.answer_counts.keys().find(|id| find(id).is_none()) {
        return Err(format!("[answer_counts] `{id}` is no operation ID"));
    }
    for key in overrides.path_type.keys() {
        let known = key.split_once('.').is_some_and(|(id, name)| {
            find(id).is_some_and(|op| {
                op.params
                    .iter()
                    .any(|param| param.location == "path" && param.name == name)
            })
        });
        if !known {
            return Err(format!(
                "[path_type] `{key}` is no path parameter of an operation"
            ));
        }
    }
    let defaults = overrides.query_default.keys().map(|k| ("query_default", k));
    let ids = overrides.query_ids.keys().map(|key| ("query_ids", key));
    let markers = overrides.query_marker.keys();
    let markers = markers.map(|key| ("query_marker", key));
    let docs = overrides.query_doc.keys().map(|key| ("query", key));
    for (table, key) in defaults.chain(ids).chain(markers).chain(docs) {
        let known = key.split_once('.').is_some_and(|(id, name)| {
            find(id).is_some_and(|operation| {
                operation
                    .params
                    .iter()
                    .any(|param| param.location == "query" && param.name == name)
            })
        });
        if !known {
            return Err(format!(
                "[{table}] `{key}` is no query parameter of an operation"
            ));
        }
    }
    Ok(())
}

/// The sentence a query parameter's doc gets for the values it accepts.
fn range_doc(param: &Param) -> String {
    match param.range {
        (Some(low), Some(high)) => format!(" From {low} to {high}."),
        (Some(low), None) if low > 0 => format!(" At least {low}."),
        (None, Some(high)) => format!(" At most {high}."),
        _ => String::new(),
    }
}

/// A path parameter's Rust type and the expression that renders it into the
/// path.
///
/// # Errors
///
/// Fails for an ID of an unknown kind.
fn path_param(
    operation: &Operation,
    param: &Param,
    overrides: &Overrides,
) -> Result<(TokenStream, TokenStream), String> {
    let name = format_ident!("{}", param.name);
    let key = format!("{}.{}", operation.id, param.name);
    if let Some(path) = overrides.path_type.get(&key) {
        let ty: TokenStream = format!("&rda_model::{path}")
            .parse()
            .map_err(|error| format!("[path_type] `{key}`: {error}"))?;
        return Ok((ty, quote! { crate::request::segment(#name.value()) }));
    }
    Ok(match &param.schema {
        // discord: developers/resources/message.mdx, "Create Reaction": the
        // emoji itself, or `name:id` for a custom one.
        _ if param.name == "emoji_name" => (
            quote! { impl Into<rda_model::message::ReactionEmoji> },
            quote! { crate::request::segment(&#name.into().to_string()) },
        ),
        Schema::Ref(target) if target == "SnowflakeType" => {
            let markers = &overrides.id_marker;
            let marker = match markers.field.get(&param.name) {
                Some(marker) => marker,
                None if markers.generic.contains(&param.name) => "Generic",
                None => {
                    return Err(format!(
                        "the path parameter `{}` is an ID of an unknown kind; give it a marker \
                         under [id_marker.field], or list it in `generic`",
                        param.name
                    ));
                }
            };
            let marker = format_ident!("{marker}Marker");
            (
                quote! { rda_model::id::Id<rda_model::id::marker::#marker> },
                quote! { #name.get() },
            )
        }
        Schema::Primitive { types, .. } if types.iter().any(|t| t == "integer") => {
            (quote! { u32 }, quote! { #name })
        }
        _ => (quote! { &str }, quote! { crate::request::segment(#name) }),
    })
}

/// What query parameter types are resolved against: the spec's component
/// schemas and the generated types.
struct Query<'a> {
    spec: &'a Spec,
    requests: &'a crate::request_emit::Requests,
}

/// How a query parameter is taken and sent.
struct QueryParam {
    /// The argument's type.
    ty: TokenStream,
    /// The value sent. For a list this is the value of one element, named
    /// `value`.
    value: TokenStream,
    /// Whether the type names a marker `M`, for an ID of any kind.
    generic: bool,
    /// Whether the parameter is a list, sent once per element.
    list: bool,
}

/// Works out the argument for a query parameter.
///
/// An enum takes the generated model enum and sends its value. A `oneOf`
/// with a string alternative (Discord's "comma-delimited array of
/// snowflakes" parameters) takes the string form. Any other list takes an
/// iterator and repeats the parameter for each element.
///
/// # Errors
///
/// Fails for a shape the generator does not know. Leaving the parameter out
/// would hide it from users without anyone noticing.
fn query_param(
    operation: &Operation,
    param: &Param,
    query: &Query<'_>,
    overrides: &Overrides,
) -> Result<QueryParam, String> {
    let mut resolved = any_query_param(operation, param, query, overrides)?;
    if resolved.generic
        && let Some(marker) = overrides.query_marker(&operation.id, &param.name)?
    {
        let marker = format_ident!("{marker}Marker");
        let id = quote! { rda_model::id::Id<rda_model::id::marker::#marker> };
        resolved.ty = if resolved.list {
            quote! { impl IntoIterator<Item = #id> }
        } else {
            id
        };
        resolved.generic = false;
    }
    Ok(resolved)
}

/// [`query_param`] with every ID as an `Id<M>`.
fn any_query_param(
    operation: &Operation,
    param: &Param,
    query: &Query<'_>,
    overrides: &Overrides,
) -> Result<QueryParam, String> {
    let name = format_ident!("{}", naming::value_name(&param.name));
    let unsupported = || {
        format!(
            "{}: query parameter `{}` has an unsupported schema: {:?}",
            operation.id, param.name, param.schema
        )
    };
    // One text or a list of IDs, of which `[query_marker]` chooses the list.
    let key = format!("{}.{}", operation.id, param.name);
    let schema = match &param.schema {
        Schema::OneOf(items) if overrides.query_marker.contains_key(&key) => items
            .iter()
            .find(|item| matches!(item, Schema::Array(_)))
            .unwrap_or(&param.schema),
        schema => schema,
    };
    if let Schema::Array(element) = schema {
        let one = format_ident!("value");
        let (ty, value, generic) = query_value(element, &one, query).ok_or_else(unsupported)?;
        let ty = if is_plain_string(element) {
            quote! { impl IntoIterator<Item = impl AsRef<str>> }
        } else {
            quote! { impl IntoIterator<Item = #ty> }
        };
        let value = if is_plain_string(element) {
            quote! { value.as_ref() }
        } else {
            value
        };
        return Ok(QueryParam {
            ty,
            value,
            generic,
            list: true,
        });
    }
    let (ty, value, generic) = query_value(&param.schema, &name, query).ok_or_else(unsupported)?;
    Ok(QueryParam {
        ty,
        value,
        generic,
        list: false,
    })
}

/// The setter of a query parameter that is a comma-separated list of IDs of
/// `marker`.
fn ids_setter(key: &str, ident: &proc_macro2::Ident, marker: &str, doc: &str) -> TokenStream {
    let marker = format_ident!("{marker}Marker");
    let doc = crate::emit::docs(doc);
    quote! {
        #doc
        pub fn #ident(
            mut self,
            #ident: impl IntoIterator<Item = rda_model::id::Id<rda_model::id::marker::#marker>>,
        ) -> Self {
            let list = crate::request::id_list(#ident);
            if !list.is_empty() {
                self.0 = self.0.replace_query(#key, list);
            }
            self
        }
    }
}

fn is_plain_string(schema: &Schema) -> bool {
    matches!(
        schema,
        Schema::Primitive { types, format: None } if types.len() == 1 && types[0] == "string"
    )
}

/// The type, the sent value and the use of a marker `M` for a single query
/// value called `name`; `None` for a shape the generator does not know.
fn query_value(
    schema: &Schema,
    name: &proc_macro2::Ident,
    query: &Query<'_>,
) -> Option<(TokenStream, TokenStream, bool)> {
    Some(match schema {
        // A reference with a description or an (empty) `enum` next to it.
        Schema::AllOf(parts) if parts.len() == 1 => return query_value(&parts[0], name, query),
        Schema::Ref(target)
            if matches!(query.spec.schemas.get(target), Some(Schema::Enum { .. })) =>
        {
            let ty = query.requests.type_of(target)?;
            (ty, quote! { #name.value() }, false)
        }
        Schema::OneOf(alternatives) if alternatives.iter().any(is_plain_string) => {
            (quote! { &str }, quote! { #name }, false)
        }
        Schema::Ref(target) if target == "SnowflakeType" => (
            quote! { rda_model::id::Id<M> },
            quote! { #name.get() },
            true,
        ),
        // An ISO 8601 time, such as `before` of the archived thread lists.
        Schema::Primitive {
            types,
            format: Some(format),
        } if format == "date-time" && types.first().map(String::as_str) == Some("string") => (
            quote! { rda_model::timestamp::Timestamp },
            quote! { #name },
            false,
        ),
        Schema::Primitive { types, format } if format.is_none() => {
            match types.first().map(String::as_str) {
                Some("integer") => (quote! { u64 }, quote! { #name }, false),
                Some("boolean") => (quote! { bool }, quote! { #name }, false),
                Some("string") => (quote! { &str }, quote! { #name }, false),
                _ => return None,
            }
        }
        _ => return None,
    })
}

fn endpoint(
    operation: &Operation,
    overrides: &Overrides,
    query: &Query<'_>,
    output: &TokenStream,
    body: Option<&TokenStream>,
) -> Result<(TokenStream, Option<TokenStream>), String> {
    let method_name = format_ident!("{}", naming::value_name(&overrides.method_name(operation)));
    let http_method = format_ident!("{}", naming::pascal_case(&operation.method.to_lowercase()));
    let template = &operation.path;

    // Path: arguments in template order, and the format string.
    let mut arguments = Vec::new();
    let mut pieces: Vec<TokenStream> = Vec::new();
    let mut has_values = false;
    let mut rest = template.as_str();
    while let Some(open) = rest.find('{') {
        let close = rest[open..]
            .find('}')
            .map(|i| open + i)
            .ok_or_else(|| format!("{}: bad path", operation.id))?;
        let literal = &rest[..open];
        if !literal.is_empty() {
            pieces.push(quote! { &#literal });
        }
        let name = &rest[open + 1..close];
        let param = operation
            .params
            .iter()
            .find(|p| p.location == "path" && p.name == name)
            .ok_or_else(|| format!("{}: path parameter `{name}` is not declared", operation.id))?;
        let (ty, value) = path_param(operation, param, overrides)?;
        let ident = format_ident!("{name}");
        arguments.push(quote! { #ident: #ty });
        pieces.push(quote! { &#value });
        has_values = true;
        rest = &rest[close + 1..];
    }
    if !rest.is_empty() {
        pieces.push(quote! { &#rest });
    }
    let has = |name: &str| {
        operation
            .params
            .iter()
            .any(|p| p.location == "path" && p.name == name)
    };
    let major = if has("channel_id") {
        quote! { crate::route::Major::Channel(channel_id.get()) }
    } else if has("guild_id") {
        quote! { crate::route::Major::Guild(guild_id.get()) }
    } else if has("webhook_id") {
        let token = if has("webhook_token") {
            quote! { Some(webhook_token) }
        } else {
            quote! { None }
        };
        quote! { crate::route::Major::webhook(webhook_id.get(), #token) }
    } else if has("interaction_token") && has("application_id") {
        quote! { crate::route::Major::webhook(application_id.get(), Some(interaction_token)) }
    } else {
        quote! { crate::route::Major::None }
    };
    // The token in the path authorizes webhook routes: no bot token, and
    // the bot's global limit does not apply.
    // discord: developers/resources/webhook.mdx (token routes need no
    // authentication) and developers/topics/rate-limits.mdx (the global
    // limit is per bot)
    let kind = if has("interaction_token") {
        quote! { crate::route::RouteKind::Interaction }
    } else if has("webhook_token") {
        quote! { crate::route::RouteKind::Webhook }
    } else {
        quote! { crate::route::RouteKind::Standard }
    };

    // Query: required ones are arguments, optional ones builder setters.
    let mut required = Vec::new();
    let mut setters = Vec::new();
    let mut optional = Vec::new();
    for param in operation.params.iter().filter(|p| p.location == "query") {
        let QueryParam {
            ty,
            value,
            generic,
            list,
        } = query_param(operation, param, query, overrides)?;
        let ident = format_ident!("{}", naming::value_name(&param.name));
        let key = &param.name;
        let generics = if generic {
            quote! { <M> }
        } else {
            quote! {}
        };
        let required_argument = param.required && !generic && !list;
        if !required_argument {
            optional.push(param);
        }
        if required_argument {
            arguments.push(quote! { #ident: #ty });
            required.push(quote! { .query(#key, #value) });
            continue;
        }
        let doc_key = format!("{}.{key}", operation.id);
        let Some(text) = overrides.query_doc.get(&doc_key) else {
            return Err(format!(
                "the query parameter `{doc_key}` has no documentation: add it to [query] in {}",
                crate::overrides::ENDPOINT_DOCS
            ));
        };
        let mut doc = format!("{}{}", text.trim(), range_doc(param));
        if list {
            doc.push_str("\n\nCall it again to add more values.");
            let doc = crate::emit::docs(&doc);
            // discord: developers/reference.mdx "Array Query Strings"
            setters.push(quote! {
                #doc
                pub fn #ident #generics (mut self, #ident: #ty) -> Self {
                    for value in #ident {
                        self.0 = self.0.query(#key, #value);
                    }
                    self
                }
            });
        } else if let Some(marker) = overrides.query_ids.get(&doc_key) {
            setters.push(ids_setter(key, &ident, marker, &doc));
        } else {
            let mut call = quote! { query };
            if let Some(value) = overrides.query_default.get(&doc_key) {
                write!(doc, " Sent as `{value}` unless you set it.")
                    .expect("writing to a string cannot fail");
                required.push(quote! { .query(#key, #value) });
                call = quote! { replace_query };
            }
            let doc = crate::emit::docs(&doc);
            setters.push(quote! {
                #doc
                pub fn #ident #generics (mut self, #ident: #ty) -> Self {
                    self.0 = self.0.#call(#key, #value);
                    self
                }
            });
        }
    }

    let mut body_call = quote! {};
    if let Some(ty) = body {
        arguments.push(quote! { body: #ty });
        body_call = quote! { .json(&body) };
    }
    let path = if has_values {
        quote! { crate::request::join(&[#( #pieces ),*]) }
    } else {
        quote! { #template.to_owned() }
    };
    let Some(text) = overrides.endpoint_doc.get(&operation.id) else {
        return Err(format!(
            "operation `{}` ({} {template}) has no documentation: add it to {}",
            operation.id,
            operation.method,
            crate::overrides::ENDPOINT_DOCS
        ));
    };
    let mut doc = format!(
        "{}\n\n`{} {template}` (`{}`)",
        text.trim(),
        operation.method,
        operation.id
    );
    let ranges: Vec<String> = operation
        .params
        .iter()
        .filter(|p| p.location == "query" && p.required)
        .filter_map(|p| match range_doc(p) {
            range if range.is_empty() => None,
            range => Some(format!("`{}`:{range}", naming::value_name(&p.name))),
        })
        .collect();
    if !ranges.is_empty() {
        write!(doc, "\n\n{}", ranges.join(" ")).expect("writing to a string cannot fail");
    }
    // With a `[query_default]` the empty answer comes only when asked for,
    // which the operation's own docs say.
    let defaulted = operation.params.iter().any(|param| {
        let key = format!("{}.{}", operation.id, param.name);
        overrides.query_default.contains_key(&key)
    });
    let settled = overrides.empty_answer.contains_key(&operation.id);
    if operation.may_be_empty && !defaulted && !settled {
        let optional = if setters.is_empty() {
            "crate::request::Request::optional".to_owned()
        } else {
            format!(
                "{}::optional",
                naming::pascal_case(&overrides.method_name(operation))
            )
        };
        write!(
            doc,
            "\n\nDiscord may also answer without a body (204), which fails here with\n\
             [`HttpError::Json`](crate::error::HttpError::Json) although the request was\n\
             carried out; call [`.optional()`]({optional}) to get `None` then."
        )
        .expect("writing to a string cannot fail");
    }
    doc.push_str(
        "\n\n# Errors\n\nAwaiting it fails with an [`HttpError`](crate::error::HttpError) when\n\
         Discord rejects the request or cannot be reached.",
    );
    let request = quote! {
        crate::request::Request::new(
            self.http,
            crate::route::Route::new(
                crate::route::Method::#http_method,
                #template,
                #major,
                #kind,
                #path,
            ),
        )
        #( #required )*
        #body_call
    };
    let doc = crate::emit::docs(&doc);
    let deprecated = overrides.deprecations.attribute(&operation.id);
    // Runtime reports: a deprecated endpoint is reported when it is called,
    // and a body with deprecated fields reports the ones it sets.
    let http = quote! { self.http };
    let record =
        overrides
            .deprecations
            .record(&operation.id, &overrides.method_name(operation), &http);
    let note_body = query
        .requests
        .body_def(operation)
        .filter(|def| crate::request_emit::notes_deprecated(def, overrides))
        .map(|_| quote! { body.note_deprecated(self.http); });
    if setters.is_empty() {
        let method = quote! {
            #doc
            #deprecated
            pub fn #method_name(self, #( #arguments ),*) -> crate::request::Request<'a, #output> {
                #record
                #note_body
                #request
            }
        };
        return Ok((method, None));
    }
    let optional = (operation.may_be_empty && !settled).then(|| {
        quote! {
            /// Returns `None` when Discord answers without a body (see
            /// [`Request::optional`](crate::request::Request::optional)).
            pub fn optional(self) -> crate::request::Request<'a, Option<#output>> {
                self.0.optional()
            }
        }
    });
    let files = operation
        .content_types
        .iter()
        .any(|content| content == "multipart/form-data")
        .then(|| {
            quote! {
                /// Sends `files` with the message (see
                /// [`Request::files`](crate::request::Request::files)).
                pub fn files(mut self, files: &[crate::builders::upload::Upload]) -> Self {
                    self.0 = self.0.files(files);
                    self
                }
            }
        });
    let builder = format_ident!("{}", naming::pascal_case(&overrides.method_name(operation)));
    let builder_doc =
        format!(" The request built by [`Api::{method_name}`](crate::client::Api::{method_name}).");
    let method = quote! {
        #doc
        #deprecated
        pub fn #method_name(self, #( #arguments ),*) -> #builder<'a> {
            #record
            #note_body
            #builder(#request)
        }
    };
    let builder = quote! {
        #[doc = #builder_doc]
        #[must_use = "a request does nothing until it is awaited"]
        #[derive(Debug)]
        pub struct #builder<'a>(crate::request::Request<'a, #output>);

        impl<'a> #builder<'a> {
            #( #setters )*

            #files

            #optional

            /// Fails with
            /// [`HttpError::RateLimited`](crate::error::HttpError::RateLimited)
            /// instead of waiting for the rate limit (see
            /// [`Request::reject_on_ratelimit`](crate::request::Request::reject_on_ratelimit)).
            pub fn reject_on_ratelimit(mut self) -> Self {
                self.0 = self.0.reject_on_ratelimit();
                self
            }

            /// Sends one more header (see
            /// [`Request::header`](crate::request::Request::header)).
            pub fn header(mut self, name: http::HeaderName, value: http::HeaderValue) -> Self {
                self.0 = self.0.header(name, value);
                self
            }

            /// Appends a query parameter that has no method here (see
            /// [`Request::query`](crate::request::Request::query)).
            pub fn query(mut self, name: &str, value: impl std::fmt::Display) -> Self {
                self.0 = self.0.query(name, value);
                self
            }

            /// Also returns how the rate limit affected the request (see
            /// [`Request::send_with_stats`](crate::request::Request::send_with_stats)).
            pub fn send_with_stats(
                self,
            ) -> rda_base::rt::BoxFuture<
                'a,
                (
                    Result<#output, crate::error::HttpError>,
                    crate::ratelimit::RateLimitStats,
                ),
            > {
                self.0.send_with_stats()
            }

            /// How long to wait for the rate limit (see
            /// [`Request::max_wait`](crate::request::Request::max_wait)).
            pub fn max_wait(mut self, max_wait: std::time::Duration) -> Self {
                self.0 = self.0.max_wait(max_wait);
                self
            }

            /// Sets the request's priority (see
            /// [`Request::priority`](crate::request::Request::priority)).
            pub fn priority(mut self, priority: crate::client::Priority) -> Self {
                self.0 = self.0.priority(priority);
                self
            }

            /// Also returns the HTTP status and response headers (see
            /// [`Request::with_headers`](crate::request::Request::with_headers)).
            pub fn with_headers(self) -> crate::request::Request<'a, crate::client::Response<#output>> {
                self.0.with_headers()
            }
        }

        impl<'a> std::future::IntoFuture for #builder<'a> {
            type Output = Result<#output, crate::error::HttpError>;
            type IntoFuture = rda_base::rt::BoxFuture<'a, Self::Output>;

            fn into_future(self) -> Self::IntoFuture {
                self.0.into_future()
            }
        }
    };
    Ok((method, Some(builder)))
}

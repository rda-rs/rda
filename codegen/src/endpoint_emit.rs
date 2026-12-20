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

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use crate::naming;
use crate::openapi::{Operation, Param, Schema, Spec};
use crate::overrides::Overrides;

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
    /// Operations left out, with the reason.
    pub skipped: Vec<String>,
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
            Some(schema) => match response_type(schema) {
                Some(ty) => {
                    json_types.insert(ty.to_string());
                    ty
                }
                None => quote! { crate::client::RawResponse },
            },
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

/// A path parameter's Rust type and the expression that renders it into the
/// path.
fn path_param(param: &Param, overrides: &Overrides) -> (TokenStream, TokenStream) {
    let name = format_ident!("{}", param.name);
    match &param.schema {
        Schema::Ref(target) if target == "SnowflakeType" => {
            let marker = overrides
                .id_marker
                .field
                .get(&param.name)
                .map_or("Generic", String::as_str);
            let marker = format_ident!("{marker}Marker");
            (
                quote! { rda_model::id::Id<rda_model::id::marker::#marker> },
                quote! { #name.get() },
            )
        }
        Schema::Primitive { types, .. } if types.iter().any(|t| t == "integer") => {
            (quote! { u64 }, quote! { #name })
        }
        _ => (quote! { &str }, quote! { crate::request::segment(#name) }),
    }
}

/// What query parameter types are resolved against: the spec's component
/// schemas and the generated types.
struct Query<'a> {
    spec: &'a Spec,
    requests: &'a crate::request_emit::Requests,
}

/// A query parameter's setter argument type and value expression; `None` for
/// types not supported yet (string enums, lists).
///
/// An integer enum takes the generated model enum and sends its value. A
/// `oneOf` with a string alternative (Discord's "comma-delimited array of
/// snowflakes" parameters) takes the string form.
fn query_param(param: &Param, query: &Query<'_>) -> Option<(TokenStream, TokenStream, bool)> {
    let name = format_ident!("{}", naming::value_name(&param.name));
    Some(match &param.schema {
        Schema::Ref(target)
            if matches!(
                query.spec.schemas.get(target),
                Some(Schema::Enum { base, .. }) if base == "integer"
            ) =>
        {
            let ty = query.requests.type_of(target)?;
            (ty, quote! { #name.value() }, false)
        }
        Schema::OneOf(alternatives)
            if alternatives.iter().any(|alternative| {
                matches!(
                    alternative,
                    Schema::Primitive { types, format: None } if types.len() == 1 && types[0] == "string"
                )
            }) =>
        {
            (quote! { &str }, quote! { #name }, false)
        }
        Schema::Ref(target) if target == "SnowflakeType" => (
            quote! { rda_model::id::Id<M> },
            quote! { #name.get() },
            true,
        ),
        // An ISO 8601 time, such as `before` of the archived thread lists.
        Schema::Primitive { types, format: Some(format) }
            if format == "date-time" && types.first().map(String::as_str) == Some("string") =>
        {
            (quote! { rda_model::timestamp::Timestamp }, quote! { #name }, false)
        }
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
    let method_name = format_ident!("{}", naming::value_name(&operation.id));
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
        let (ty, value) = path_param(param, overrides);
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
    for param in operation.params.iter().filter(|p| p.location == "query") {
        let Some((ty, value, generic)) = query_param(param, query) else {
            continue;
        };
        let ident = format_ident!("{}", naming::value_name(&param.name));
        let key = &param.name;
        let generics = if generic {
            quote! { <M> }
        } else {
            quote! {}
        };
        if param.required && !generic {
            arguments.push(quote! { #ident: #ty });
            required.push(quote! { .query(#key, #value) });
        } else {
            let doc = format!(" Sets the `{key}` query parameter.");
            setters.push(quote! {
                #[doc = #doc]
                pub fn #ident #generics (mut self, #ident: #ty) -> Self {
                    self.0 = self.0.query(#key, #value);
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
    let doc = format!(" `{} {template}` (`{}`).", operation.method, operation.id);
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
    let deprecated = overrides.deprecations.attribute(&operation.id);
    // Runtime reports: a deprecated endpoint is reported when it is called,
    // and a body with deprecated fields reports the ones it sets.
    let http = quote! { self.http };
    let record = overrides.deprecations.record(&operation.id, &http);
    let note_body = query
        .requests
        .body_def(operation)
        .filter(|def| crate::request_emit::notes_deprecated(def, overrides))
        .map(|_| quote! { body.note_deprecated(self.http); });
    if setters.is_empty() {
        let method = quote! {
            #[doc = #doc]
            #deprecated
            pub fn #method_name(self, #( #arguments ),*) -> crate::request::Request<'a, #output> {
                #record
                #note_body
                #request
            }
        };
        return Ok((method, None));
    }
    let builder = format_ident!("{}", naming::pascal_case(&operation.id));
    let builder_doc = format!(
        " The request built by [`Api::{}`](crate::client::Api::{}).",
        operation.id, operation.id
    );
    let method = quote! {
        #[doc = #doc]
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

//! Emits `generated/gateway_events.rs` from `events.toml`: the `Intents`
//! flags, `EventKind`, and `DispatchEvent` with its parser and ordering keys.

use std::collections::BTreeMap;

use proc_macro2::{Literal, TokenStream};
use quote::{format_ident, quote};

use crate::emit::FieldDef;
use crate::events::{Event, Events, OPERATION_PREFIX};
use crate::naming;
use crate::openapi::Spec;
use crate::types::{self, Context, RustType};

/// What the generator knows about the payload types.
pub struct Payloads<'a> {
    /// The context for resolving payload schemas.
    pub context: Context<'a>,
    /// The fields of every generated struct, by Rust name.
    pub structs: BTreeMap<String, Vec<FieldDef>>,
    /// The variants of every generated union, by Rust name: variant name
    /// and fields.
    pub unions: BTreeMap<String, Vec<(String, Vec<FieldDef>)>>,
}

/// The shape of one event's payload.
enum Payload {
    /// No payload (`RESUMED`).
    None,
    /// Raw JSON.
    Raw,
    /// A generated type.
    Typed(RustType),
    /// A hand-written type of the gateway module.
    Custom(String),
}

/// Emits the gateway events file.
///
/// # Errors
///
/// Fails on an unknown payload, a malformed key, or a key field that is not
/// an ID.
pub fn emit(events: &Events, spec: &Spec, payloads: &Payloads<'_>) -> Result<TokenStream, String> {
    let mut tokens = quote! { use crate::gateway::Key; };
    tokens.extend(emit_intents(events));

    let mut kinds = Vec::new();
    let mut kind_docs = Vec::new();
    let mut names = Vec::new();
    let mut intents = Vec::new();
    let mut variants = Vec::new();
    let mut kind_arms = Vec::new();
    let mut parse_arms = Vec::new();
    let mut key_arms = Vec::new();
    let mut guild_arms = Vec::new();
    // Sorted by name in byte order, so `from_name` can search `ALL`.
    let mut sorted: Vec<&Event> = events.event.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    for event in sorted {
        let variant = format_ident!("{}", naming::variant_name(&event.name)?);
        let name = &event.name;
        let doc = format!(" {} (`{name}`)", event.doc);
        kinds.push(quote! { #[doc = #doc] #variant, });
        kind_docs.push(variant.clone());
        names.push(quote! { Self::#variant => #name, });
        let bits = event
            .intents
            .iter()
            .map(|intent| events.intent_bit(intent).map(|bit| 1u64 << bit))
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .fold(0u64, |all, bit| all | bit);
        let bits = Literal::u64_unsuffixed(bits);
        intents.push(quote! { Self::#variant => Intents::from_bits_retain(#bits), });

        let payload = payload(event, spec, payloads)?;
        let key =
            key(event, &payload, payloads).map_err(|e| format!("events.toml: {name}: {e}"))?;
        let guild =
            guild(event, &payload, payloads).map_err(|e| format!("events.toml: {name}: {e}"))?;
        match &payload {
            Payload::None => {
                variants.push(quote! { #[doc = #doc] #variant, });
                kind_arms.push(quote! { Self::#variant => EventKind::#variant, });
                parse_arms.push(quote! { EventKind::#variant => Self::#variant, });
                key_arms.push(quote! { Self::#variant => { #key } });
                guild_arms.push(quote! { Self::#variant => None, });
            }
            Payload::Raw | Payload::Typed(_) | Payload::Custom(_) => {
                let ty = match &payload {
                    Payload::Typed(ty) => ty.tokens(),
                    Payload::Custom(custom) => {
                        let custom = format_ident!("{custom}");
                        quote! { crate::gateway::#custom }
                    }
                    Payload::Raw | Payload::None => quote! { crate::raw::RawValue },
                };
                // Typed payloads are parsed straight into their box (see
                // `Decode::decode_boxed`), so a large one is not moved
                // through every layer of the parse.
                let parse = match (&payload, &event.context) {
                    (Payload::Custom(_), _) => quote! { Box::new(#ty::from_dispatch(data)?) },
                    (_, Some(context)) => {
                        let (from, key) = (&context.from, &context.key);
                        let fields = &context.fields;
                        quote! {
                            data.decode_within(#name, &crate::json::Within {
                                from: #from,
                                key: #key,
                                fields: &[#( #fields ),*],
                            })?
                        }
                    }
                    (_, None) => quote! { data.decode(#name)? },
                };
                variants.push(quote! { #[doc = #doc] #variant(Box<#ty>), });
                kind_arms.push(quote! { Self::#variant(_) => EventKind::#variant, });
                parse_arms.push(quote! {
                    EventKind::#variant => Self::#variant(#parse),
                });
                // A key that is a constant does not read the payload.
                let binding = if matches!(
                    event.key.first().map(String::as_str),
                    Some("low_priority" | "interaction" | "shard")
                ) {
                    quote! { _ }
                } else {
                    quote! { payload }
                };
                key_arms.push(quote! { Self::#variant(#binding) => { #key } });
                guild_arms.push(match guild {
                    Some(guild) => quote! { Self::#variant(payload) => #guild, },
                    None => quote! { Self::#variant(_) => None, },
                });
            }
        }
    }
    let count = events.event.len();

    tokens.extend(quote! {
        /// A gateway dispatch event this version of RDA knows, by its `t` name.
        ///
        /// Events with a `t` that is not listed here are new Discord events; the
        /// gateway delivers them raw.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[non_exhaustive]
        pub enum EventKind {
            #( #kinds )*
        }

        impl EventKind {
            /// Every known event, sorted by `t` (byte order).
            pub const ALL: [Self; #count] = [ #( Self::#kind_docs, )* ];

            /// The `t` name Discord uses, such as `MESSAGE_CREATE`.
            pub const fn name(self) -> &'static str {
                match self { #( #names )* }
            }

            /// The event with the `t` name `name`, or `None` for an event this
            /// version of RDA does not know.
            pub fn from_name(name: &str) -> Option<Self> {
                // `ALL` is sorted by name.
                Self::ALL.binary_search_by(|kind| kind.name().cmp(name)).ok().map(|index| Self::ALL[index])
            }

            /// The intents that deliver this event: any one of them is enough,
            /// although each may bring only a part, such as messages of guilds
            /// or of DMs. Empty for events Discord always sends.
            pub const fn intents(self) -> Intents {
                match self { #( #intents )* }
            }
        }

        impl core::fmt::Display for EventKind {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(self.name())
            }
        }

        /// A parsed gateway dispatch event (opcode 0).
        ///
        /// Payloads are boxed so the enum stays small however large a payload is.
        #[derive(Clone, Debug, PartialEq)]
        #[non_exhaustive]
        pub enum DispatchEvent {
            #( #variants )*
        }

        impl DispatchEvent {
            /// Parses the `d` payload of an event of the given kind. The buffer may
            /// be changed while parsing (the SIMD backends parse in place).
            ///
            /// # Errors
            ///
            /// Returns an error when the payload does not match the event's type;
            /// the error names the event.
            pub fn from_json(kind: EventKind, data: &mut [u8]) -> Result<Self, crate::json::JsonError> {
                Self::parse(kind, crate::json::Buffer::InPlace(data))
            }

            /// Parses the `d` payload of an event of the given kind like
            /// [`from_json`](Self::from_json), adding what the parse tolerated
            /// (missing fields read as their default, list elements left out,
            /// unknown values and shapes) to `report`. The buffer is only read.
            /// See [`crate::decode`].
            ///
            /// # Errors
            ///
            /// Returns an error when the payload does not match the event's type
            /// in a way the parser cannot tolerate; the error names the event.
            /// Nothing is added to `report` then.
            pub fn from_json_reported(
                kind: EventKind,
                data: &[u8],
                report: &mut crate::decode::DecodeReport,
            ) -> Result<Self, crate::json::JsonError> {
                Self::parse(kind, crate::json::Buffer::Reported(data, report))
            }

            fn parse(kind: EventKind, data: crate::json::Buffer<'_>) -> Result<Self, crate::json::JsonError> {
                Ok(match kind { #( #parse_arms )* })
            }

            /// The kind of this event.
            pub const fn kind(&self) -> EventKind {
                match self { #( #kind_arms )* }
            }

            /// The ordering key of this event: events with the same key are handled
            /// in the order Discord sent them; events with different keys may run
            /// in parallel.
            pub fn key(&self) -> Key {
                match self { #( #key_arms )* }
            }

            /// The guild the event belongs to, if it belongs to one and the
            /// payload says which (a message in a DM has none).
            pub fn guild_id(&self) -> Option<crate::id::GuildId> {
                match self { #( #guild_arms )* }
            }
        }
    });
    Ok(tokens)
}

/// The `Intents` flags and their constants.
fn emit_intents(events: &Events) -> TokenStream {
    let mut flags = Vec::new();
    let mut privileged = Vec::new();
    for (name, intent) in &events.intents {
        let ident = format_ident!("{name}");
        let bit = Literal::u8_unsuffixed(intent.bit);
        let doc = if intent.privileged {
            format!(
                " {} Privileged: it must be enabled in the Developer Portal.",
                intent.doc
            )
        } else {
            format!(" {}", intent.doc)
        };
        flags.push((
            intent.bit,
            quote! { #[doc = #doc] const #ident = 1 << #bit; },
        ));
        if intent.privileged {
            privileged.push(quote! { Self::#ident.bits() });
        }
    }
    flags.sort_by_key(|(bit, _)| *bit);
    let flags = flags.into_iter().map(|(_, tokens)| tokens);
    let aliases = events.intent_alias.iter().map(|(alias, target)| {
        let alias = format_ident!("{alias}");
        let target = format_ident!("{target}");
        let doc = format!(" The older name of [`{target}`](Self::{target}).");
        quote! { #[doc = #doc] pub const #alias: Self = Self::#target; }
    });
    quote! {
        bitflags::bitflags! {
            /// The gateway intents: which groups of events a session receives.
            ///
            /// Sent as an integer when identifying. Bits this version of RDA does
            /// not know are kept.
            #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
            pub struct Intents: u64 {
                #( #flags )*
            }
        }

        impl Intents {
            #( #aliases )*

            /// The intents that must be enabled in the Developer Portal before a
            /// bot can request them.
            pub const PRIVILEGED: Self = Self::from_bits_retain(#( #privileged )|*);
        }

        impl serde_core::Serialize for Intents {
            fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_u64(self.bits())
            }
        }

        impl<'de> serde_core::Deserialize<'de> for Intents {
            fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let bits = crate::de::int(deserializer)?;
                u64::try_from(bits)
                    .map(Self::from_bits_retain)
                    .map_err(|_| serde_core::de::Error::custom("intents must not be negative"))
            }
        }
    }
}

/// Resolves an event's payload type.
fn payload(event: &Event, spec: &Spec, payloads: &Payloads<'_>) -> Result<Payload, String> {
    match event.payload.as_str() {
        "none" => return Ok(Payload::None),
        "any" => return Ok(Payload::Raw),
        _ => {}
    }
    if let Some(custom) = event.payload.strip_prefix("custom:") {
        return Ok(Payload::Custom(custom.to_owned()));
    }
    let id = format!("{OPERATION_PREFIX}{}", event.payload);
    let schema = spec
        .operations
        .iter()
        .find(|op| op.id == id)
        .and_then(|op| op.responses.first())
        .ok_or_else(|| format!("events.toml: `{}` has no payload root", event.name))?;
    let context = Context {
        field: &event.name,
        ..payloads.context
    };
    let ty = types::resolve(schema, &context)?.0;
    payloads
        .context
        .overrides
        .note_raw(&ty, "events", &event.name);
    Ok(Payload::Typed(ty))
}

/// The body of an event's arm in `DispatchEvent::key`.
fn key(event: &Event, payload: &Payload, payloads: &Payloads<'_>) -> Result<TokenStream, String> {
    let mut body = TokenStream::new();
    for (index, alternative) in event.key.iter().enumerate() {
        let (kind, fields) = alternative.split_once(':').unwrap_or((alternative, ""));
        let constant = match kind {
            "low_priority" => Some(quote! { Key::LowPriority }),
            "interaction" => Some(quote! { Key::Interaction }),
            "shard" => Some(quote! { Key::Shard }),
            _ => None,
        };
        if let Some(constant) = constant {
            check_last(event, index)?;
            body.extend(constant);
            return Ok(body);
        }
        let paths: Vec<&str> = fields.split(',').filter(|p| !p.is_empty()).collect();
        let (variant, arity) = match kind {
            "channel" | "thread" => (quote! { Key::Channel }, 1),
            "guild" => (quote! { Key::Guild }, 1),
            "barrier" => (quote! { Key::Barrier }, 1),
            "user" => (quote! { Key::User }, 1),
            "guild_user" => (quote! { Key::GuildUser }, 2),
            other => return Err(format!("unknown key kind `{other}`")),
        };
        if paths.len() != arity {
            return Err(format!("`{alternative}` needs {arity} field(s)"));
        }
        let exprs = paths
            .iter()
            .map(|path| id_expr(payload, path, payloads))
            .collect::<Result<Vec<_>, _>>()?;
        let names: Vec<_> = (0..arity).map(|i| format_ident!("id_{}", i)).collect();
        if exprs.iter().all(|(_, optional)| !optional) {
            check_last(event, index)?;
            let values = exprs.iter().map(|(expr, _)| expr);
            body.extend(quote! { #variant(#( #values ),*) });
            return Ok(body);
        }
        let values = exprs.iter().map(|(expr, optional)| {
            if *optional {
                expr.clone()
            } else {
                quote! { Some(#expr) }
            }
        });
        body.extend(quote! {
            if let ( #( Some(#names) ),* ,) = ( #( #values ),* ,) {
                return #variant(#( #names ),*);
            }
        });
    }
    body.extend(quote! { Key::Shard });
    Ok(body)
}

/// The body of an event's arm in `DispatchEvent::guild_id`, or `None` for an
/// event without a guild. The field comes from `guild` in events.toml, else
/// from the first guild-bearing key alternative, else from a top-level
/// `guild_id` field of the payload.
fn guild(
    event: &Event,
    payload: &Payload,
    payloads: &Payloads<'_>,
) -> Result<Option<TokenStream>, String> {
    let wrap = |(expr, optional): (TokenStream, bool)| {
        if optional {
            expr
        } else {
            quote! { Some(#expr) }
        }
    };
    if let Some(path) = &event.guild {
        if path == "none" {
            return Ok(None);
        }
        return id_expr(payload, path, payloads).map(|found| Some(wrap(found)));
    }
    for alternative in &event.key {
        if let Some((kind, fields)) = alternative.split_once(':')
            && matches!(kind, "guild" | "barrier" | "guild_user")
        {
            let path = fields.split(',').next().unwrap_or_default();
            return id_expr(payload, path, payloads).map(|found| Some(wrap(found)));
        }
    }
    if matches!(payload, Payload::Typed(_)) {
        // Not every payload has the field; those have no guild.
        return Ok(lenient_id_expr(payload, "guild_id", payloads)
            .ok()
            .map(wrap));
    }
    Ok(None)
}

/// An alternative that always applies must be the last one.
fn check_last(event: &Event, index: usize) -> Result<(), String> {
    if index + 1 == event.key.len() {
        Ok(())
    } else {
        Err(format!(
            "key alternative `{}` always applies, so the ones after it are never used",
            event.key[index]
        ))
    }
}

/// Like [`id_expr`], but union variants without the field read as `None`
/// (a DM channel has no guild), and at least one variant must have it.
fn lenient_id_expr(
    payload: &Payload,
    path: &str,
    payloads: &Payloads<'_>,
) -> Result<(TokenStream, bool), String> {
    let Payload::Typed(ty @ RustType::Named { name, .. }) = payload else {
        return id_expr(payload, path, payloads);
    };
    let Some(variants) = payloads.unions.get(name) else {
        return id_expr(payload, path, payloads);
    };
    let union = ty.tokens();
    let mut arms = Vec::new();
    let mut found = false;
    for (variant, fields) in variants {
        let variant = format_ident!("{variant}");
        match struct_path(quote! { value }, fields, path, payloads) {
            Ok((expr, optional)) => {
                found = true;
                let expr = if optional {
                    expr
                } else {
                    quote! { Some(#expr) }
                };
                arms.push(quote! { #union::#variant(value) => #expr, });
            }
            Err(_) => arms.push(quote! { #union::#variant(_) => None, }),
        }
    }
    if !found {
        return Err(format!("no variant of `{name}` has `{path}`"));
    }
    Ok((
        quote! {
            match &**payload {
                #( #arms )*
                #union::Unknown { raw, .. } => crate::gateway::raw_id(raw, #path),
            }
        },
        true,
    ))
}

/// An expression reading the ID at `path` from `payload` (a `&Box<T>`), cast to
/// the marker the key expects, and whether it is an `Option`.
fn id_expr(
    payload: &Payload,
    path: &str,
    payloads: &Payloads<'_>,
) -> Result<(TokenStream, bool), String> {
    if let Some(method) = path.strip_suffix("()") {
        if !matches!(payload, Payload::Custom(_)) {
            return Err("only custom payloads have methods for a key".to_owned());
        }
        let method = format_ident!("{method}");
        return Ok((quote! { payload.#method().cast() }, false));
    }
    let Payload::Typed(ty) = payload else {
        return Err("a payload without a type has no fields for a key".to_owned());
    };
    let RustType::Named { name, .. } = ty else {
        return Err("only object and union payloads have fields for a key".to_owned());
    };
    if let Some(fields) = payloads.structs.get(name) {
        return struct_path(quote! { payload }, fields, path, payloads);
    }
    let variants = payloads
        .unions
        .get(name)
        .ok_or_else(|| format!("`{name}` is neither a struct nor a union"))?;
    if path.contains('.') {
        return Err("a union payload's key field must be a direct field".to_owned());
    }
    let union = ty.tokens();
    let mut arms = Vec::new();
    for (variant, fields) in variants {
        let variant = format_ident!("{variant}");
        let (expr, optional) = struct_path(quote! { value }, fields, path, payloads)
            .map_err(|e| format!("variant `{variant}` of `{name}`: {e}"))?;
        let expr = if optional {
            expr
        } else {
            quote! { Some(#expr) }
        };
        arms.push(quote! { #union::#variant(value) => #expr, });
    }
    Ok((
        quote! {
            match &**payload {
                #( #arms )*
                #union::Unknown { raw, .. } => crate::gateway::raw_id(raw, #path),
            }
        },
        true,
    ))
}

/// An expression reading the ID at a dotted `path` of a struct.
fn struct_path(
    base: TokenStream,
    fields: &[FieldDef],
    path: &str,
    payloads: &Payloads<'_>,
) -> Result<(TokenStream, bool), String> {
    let segments: Vec<&str> = path.split('.').collect();
    let mut expr = base;
    let mut optional = false;
    let mut fields = fields;
    for (index, segment) in segments.iter().enumerate() {
        let last = index + 1 == segments.len();
        let field = fields
            .iter()
            .find(|f| f.json == *segment)
            .ok_or_else(|| format!("no field `{segment}` in `{path}`"))?;
        let rust = format_ident!("{}", field.rust);
        expr = match (optional, field.optional, last) {
            (false, false, _) => quote! { #expr.#rust },
            (false, true, true) => quote! { #expr.#rust },
            (false, true, false) => quote! { #expr.#rust.as_ref() },
            (true, false, true) => quote! { #expr.map(|value| value.#rust) },
            (true, false, false) => quote! { #expr.map(|value| &value.#rust) },
            (true, true, true) => quote! { #expr.and_then(|value| value.#rust) },
            (true, true, false) => quote! { #expr.and_then(|value| value.#rust.as_ref()) },
        };
        optional |= field.optional;
        if last {
            if !matches!(field.ty, RustType::Id(_)) {
                return Err(format!("`{path}` is not an ID"));
            }
        } else {
            let RustType::Named { name, .. } = &field.ty else {
                return Err(format!("`{segment}` in `{path}` is not an object"));
            };
            fields = payloads
                .structs
                .get(name)
                .ok_or_else(|| format!("`{name}` is not a struct"))?;
        }
    }
    let expr = if optional {
        quote! { #expr.map(crate::id::Id::cast) }
    } else {
        quote! { #expr.cast() }
    };
    Ok((expr, optional))
}

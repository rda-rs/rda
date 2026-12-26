//! Rust code emission for generated model types.

use proc_macro2::{Ident, Literal, Span, TokenStream};
use quote::{format_ident, quote};
use serde_json::Value;

/// The value type of a generated enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnumKind {
    /// Integer constants (`ChannelType`).
    Int,
    /// String constants (`GuildFeature`).
    Str,
}

/// A generated enum, ready for emission.
#[derive(Debug)]
pub struct EnumDef {
    /// The Rust type name.
    pub name: String,
    /// The schema name it comes from.
    pub spec_name: String,
    /// The schema description, if any.
    pub description: Option<String>,
    /// Integer or string constants.
    pub kind: EnumKind,
    /// The named constants.
    pub variants: Vec<VariantDef>,
}

/// One named constant of an [`EnumDef`].
#[derive(Debug)]
pub struct VariantDef {
    /// The Rust variant name.
    pub name: String,
    /// The constant as Discord sends it.
    pub value: Value,
    /// The constant's title in the schema (`GUILD_TEXT`).
    pub title: String,
    /// The description, if any.
    pub description: Option<String>,
}

/// A generated response struct, ready for emission.
#[derive(Clone, Debug)]
pub struct StructDef {
    /// The Rust type name.
    pub name: String,
    /// The schema name it comes from.
    pub spec_name: String,
    /// The schema description, if any.
    pub description: Option<String>,
    /// The fields, in schema order.
    pub fields: Vec<FieldDef>,
    /// Whether a missing required field falls back to its default.
    pub tolerant: bool,
    /// Whether a list drops an element of this type that does not parse.
    pub droppable: bool,
}

/// One field of a [`StructDef`].
#[derive(Clone, Debug)]
pub struct FieldDef {
    /// The JSON key.
    pub json: String,
    /// The Rust field name.
    pub rust: String,
    /// The value type (without the `Option` of optional fields).
    pub ty: crate::types::RustType,
    /// Whether the field may be absent or `null` (an `Option`).
    pub optional: bool,
    /// The description, if any.
    pub description: Option<String>,
    /// Whether `"0"` reads as `None` (optional IDs only).
    pub zero_is_none: bool,
    /// What a required field holds when Discord leaves it out, if that is
    /// not an error: a Rust expression.
    pub missing_value: Option<String>,
    /// Whether the value is a credential that `Debug` must not print.
    pub secret: bool,
}

/// Turns a schema description into a doc sentence: capitalized, with a final
/// period.
pub fn sentence(text: &str) -> String {
    let text = text.trim();
    let mut chars = text.chars();
    let mut out: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => return String::new(),
    };
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

/// Doc attributes for `text`, one per line with a leading space, so they print
/// as ordinary `///` comments.
pub fn docs(text: &str) -> TokenStream {
    let lines = text.lines().map(|line| {
        if line.is_empty() {
            String::new()
        } else {
            format!(" {line}")
        }
    });
    quote! { #( #[doc = #lines] )* }
}

fn ident(name: &str) -> Ident {
    Ident::new(name, Span::call_site())
}

/// Emits an enum with its `Unknown` variant, `value`/`from_value` and serde impls.
///
/// # Errors
///
/// Fails when a constant does not match the enum's kind or a variant name or value
/// is used twice.
pub fn emit_enum(def: &EnumDef) -> Result<TokenStream, String> {
    let mut seen_names = std::collections::BTreeSet::new();
    let mut seen_values = std::collections::BTreeSet::new();
    for variant in &def.variants {
        if !seen_names.insert(&variant.name) || variant.name == "Unknown" {
            return Err(format!(
                "{}: duplicate variant name {}",
                def.spec_name, variant.name
            ));
        }
        if !seen_values.insert(variant.value.to_string()) {
            return Err(format!(
                "{}: duplicate value {}",
                def.spec_name, variant.value
            ));
        }
    }

    let name = ident(&def.name);
    let spec_name = &def.spec_name;
    let summary = match &def.description {
        Some(text) => sentence(text),
        None => format!("Discord's `{spec_name}` values."),
    };
    let type_docs = docs(&format!(
        "{summary}\n\nValues this version of RDA does not know are kept in\n\
         [`Unknown`](Self::Unknown), so new Discord values never fail to parse."
    ));

    let variant_idents: Vec<Ident> = def.variants.iter().map(|v| ident(&v.name)).collect();
    let variant_docs: Vec<TokenStream> = def
        .variants
        .iter()
        .map(|v| {
            let summary = v
                .description
                .as_deref()
                .map_or_else(|| format!("The `{}` value.", v.title), sentence);
            docs(&format!("{summary}\n\nDiscord value: `{}`.", v.value))
        })
        .collect();

    let tokens = match def.kind {
        EnumKind::Int => {
            let titles = def.variants.iter().map(|v| &v.title);
            let literals = def
                .variants
                .iter()
                .map(|v| {
                    v.value
                        .as_i64()
                        .map(Literal::i64_unsuffixed)
                        .ok_or_else(|| format!("{spec_name}: `{}` is not an integer", v.value))
                })
                .collect::<Result<Vec<_>, _>>()?;
            quote! {
                #type_docs
                #[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
                #[non_exhaustive]
                pub enum #name {
                    #( #variant_docs #variant_idents, )*
                    /// A value this version of RDA does not know.
                    Unknown(UnknownValue<i64>),
                }

                impl #name {
                    /// The raw value Discord uses for this variant.
                    pub const fn value(self) -> i64 {
                        match self {
                            #( Self::#variant_idents => #literals, )*
                            Self::Unknown(value) => *value.get(),
                        }
                    }

                    /// The variant for a raw value; unknown values become
                    /// [`Unknown`](Self::Unknown).
                    pub fn from_value(value: i64) -> Self {
                        match value {
                            #( #literals => Self::#variant_idents, )*
                            other => Self::Unknown(UnknownValue::new(other)),
                        }
                    }

                    /// The name Discord's documentation gives this value, for
                    /// logs and lists; `None` for a value this version of RDA
                    /// does not know, whose number [`value`](Self::value) has.
                    pub const fn name(self) -> Option<&'static str> {
                        match self {
                            #( Self::#variant_idents => Some(#titles), )*
                            Self::Unknown(_) => None,
                        }
                    }
                }

                impl serde_core::Serialize for #name {
                    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                        serializer.serialize_i64(self.value())
                    }
                }

                impl<'de> serde_core::Deserialize<'de> for #name {
                    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                        crate::de::int(deserializer).map(Self::from_value)
                    }
                }
            }
        }
        EnumKind::Str => {
            let literals = def
                .variants
                .iter()
                .map(|v| {
                    v.value
                        .as_str()
                        .map(Literal::string)
                        .ok_or_else(|| format!("{spec_name}: `{}` is not a string", v.value))
                })
                .collect::<Result<Vec<_>, _>>()?;
            quote! {
                #type_docs
                #[derive(Clone, Debug, PartialEq, Eq, Hash)]
                #[non_exhaustive]
                pub enum #name {
                    #( #variant_docs #variant_idents, )*
                    /// A value this version of RDA does not know.
                    Unknown(UnknownValue<Str>),
                }

                impl #name {
                    /// The raw value Discord uses for this variant.
                    pub fn value(&self) -> &str {
                        match self {
                            #( Self::#variant_idents => #literals, )*
                            Self::Unknown(value) => value.get(),
                        }
                    }

                    /// The variant for a raw value; unknown values become
                    /// [`Unknown`](Self::Unknown).
                    pub fn from_value(value: &str) -> Self {
                        match value {
                            #( #literals => Self::#variant_idents, )*
                            other => Self::Unknown(UnknownValue::new(Str::new(other))),
                        }
                    }
                }

                /// The raw value, as [`value`](Self::value) returns it.
                impl core::fmt::Display for #name {
                    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                        f.pad(self.value())
                    }
                }

                /// Reads the raw value, like [`from_value`](Self::from_value);
                /// it never fails.
                impl core::str::FromStr for #name {
                    type Err = core::convert::Infallible;

                    fn from_str(value: &str) -> Result<Self, Self::Err> {
                        Ok(Self::from_value(value))
                    }
                }

                impl serde_core::Serialize for #name {
                    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                        serializer.serialize_str(self.value())
                    }
                }

                impl<'de> serde_core::Deserialize<'de> for #name {
                    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                        crate::de::string(deserializer, Self::from_value)
                    }
                }
            }
        }
    };
    let label = &def.name;
    let tokens = quote! {
        #tokens

        impl<'de> crate::de::Decode<'de> for #name {
            fn decode<D: serde_core::Deserializer<'de>>(deserializer: D, cx: &mut crate::decode::Context) -> Result<Self, D::Error> {
                let value = <Self as serde_core::Deserialize<'de>>::deserialize(deserializer)?;
                if let Self::Unknown(_) = &value {
                    crate::de::unknown_value(cx, #label);
                }
                Ok(value)
            }
        }
    };
    Ok(tokens)
}

/// The Rust types whose lists are tolerant, by module and name: the
/// generated structs and unions marked droppable.
pub type Tolerant = std::collections::BTreeSet<(String, String)>;

/// The element type of a tolerant list (`Vec` of a type in `tolerant`).
pub fn tolerant_element(ty: &crate::types::RustType, tolerant: &Tolerant) -> Option<TokenStream> {
    let crate::types::RustType::Vec(inner) = ty else {
        return None;
    };
    match &**inner {
        crate::types::RustType::Named { module, name }
            if tolerant.contains(&(module.clone(), name.clone())) =>
        {
            Some(inner.tokens())
        }
        _ => None,
    }
}

/// The expression that reads the value of a field of type `ty` (or
/// `Option<ty>` when `optional`) from `map` with the decode context `cx`.
/// Tolerant lists are read through `crate::de::Tolerant`. A value in another
/// form (`[wire_type]`) is an `Option<ty>` either way: it may be unreadable.
pub fn read_value(ty: &crate::types::RustType, optional: bool, tolerant: &Tolerant) -> TokenStream {
    // The value type is inferred from the local it is assigned to, except
    // for tolerant lists, which are read as another type.
    if let crate::types::RustType::Wire(form) = ty {
        let form = form.path();
        return quote! { crate::de::next::<crate::wire::Read<#form>, _>(&mut map, cx)?.0 };
    }
    match (tolerant_element(ty, tolerant), optional) {
        (Some(element), true) => quote! {
            crate::de::next::<Option<crate::de::Tolerant<#element>>, _>(&mut map, cx)?.map(|list| list.0)
        },
        (Some(element), false) => quote! {
            crate::de::next::<crate::de::Tolerant<#element>, _>(&mut map, cx)?.0
        },
        (None, _) => quote! { crate::de::next(&mut map, cx)? },
    }
}

/// The value of the `Option` expression `option`, or `missing` (a Rust
/// expression from `[missing_value]`) without one. `Default::default()` is
/// written as Clippy wants it.
///
/// # Errors
///
/// Fails when `missing` is no Rust code.
pub fn value_or(option: &TokenStream, missing: &str) -> Result<TokenStream, String> {
    if missing == "Default::default()" {
        return Ok(quote! { #option.unwrap_or_default() });
    }
    let missing: TokenStream = missing.parse().map_err(|error| format!("{error}"))?;
    Ok(quote! { #option.unwrap_or(#missing) })
}

/// Emits a response struct with direct `Serialize` and single-pass
/// `Deserialize` impls.
///
/// Field keys are matched by a non-generic lookup function; unknown keys are
/// skipped. A missing required field is an error naming the field. Serializing
/// omits `None` fields.
///
/// # Errors
///
/// Fails when the struct has more fields than the key index can address.
pub fn emit_struct(def: &StructDef, tolerant: &Tolerant) -> Result<TokenStream, String> {
    if def.fields.len() >= usize::from(u16::MAX) {
        return Err(format!("{}: too many fields", def.spec_name));
    }
    let name = ident(&def.name);
    let spec_name = &def.spec_name;
    let summary = match &def.description {
        Some(text) => sentence(text),
        None => format!("Discord's `{spec_name}` object."),
    };
    let type_docs = docs(&summary);
    let expecting = format!("a Discord {} object", def.name);

    let mut field_decls = Vec::new();
    let mut writes = Vec::new();
    let mut locals = Vec::new();
    let mut arms = Vec::new();
    let mut lookups = Vec::new();
    let mut inits = Vec::new();
    let label = &def.name;
    // Whether any field is read through the decode context.
    let mut uses_cx = false;
    for (index, field) in def.fields.iter().enumerate() {
        let index = u16::try_from(index).map_err(|e| e.to_string())?;
        let rust = ident(&field.rust);
        let local = format_ident!("field_{}", index);
        let json = &field.json;
        let inner = field.ty.tokens();
        if field.ty == crate::types::RustType::Presence {
            let summary = field.description.as_deref().map_or_else(
                || format!("Whether the `{json}` key was sent, which Discord does as `null`."),
                sentence,
            );
            let field_docs = docs(&summary);
            field_decls.push(quote! { #field_docs pub #rust: bool, });
            locals.push(quote! { let mut #local = false; });
            lookups.push(quote! { #json => #index, });
            arms.push(quote! {
                #index => {
                    map.next_value::<serde_core::de::IgnoredAny>()?;
                    #local = true;
                }
            });
            inits.push(quote! { #rust: #local, });
            writes.push(quote! {
                if self.#rust {
                    state.serialize_entry(#json, &())?;
                }
            });
            continue;
        }
        let ty = if field.optional {
            quote! { Option<#inner> }
        } else {
            inner.clone()
        };
        let summary = field
            .description
            .as_deref()
            .map_or_else(|| format!("The `{json}` field."), sentence);
        let field_docs = docs(&summary);
        field_decls.push(quote! { #field_docs pub #rust: #ty, });
        locals.push(quote! { let mut #local: Option<#inner> = None; });
        lookups.push(quote! { #json => #index, });
        writes.push(if field.optional {
            let value = crate::wire::written(&field.ty, &quote! { value });
            quote! {
                if let Some(value) = &self.#rust {
                    state.serialize_entry(#json, #value)?;
                }
            }
        } else {
            let value = crate::wire::written(&field.ty, &quote! { &self.#rust });
            quote! { state.serialize_entry(#json, #value)?; }
        });
        if field.zero_is_none {
            arms.push(
                quote! { #index => #local = map.next_value::<crate::de::ZeroableId<_>>()?.0, },
            );
            inits.push(quote! { #rust: #local, });
            continue;
        }
        uses_cx = true;
        let read = read_value(&field.ty, field.optional, tolerant);
        let read_required = if matches!(field.ty, crate::types::RustType::Wire(_)) {
            read.clone()
        } else {
            quote! { Some(#read) }
        };
        if field.optional {
            arms.push(quote! { #index => #local = #read, });
            inits.push(quote! { #rust: #local, });
        } else if let Some(value) = &field.missing_value {
            let value = value_or(&quote! { #local }, value)
                .map_err(|error| format!("[missing_value] {spec_name}.{json}: {error}"))?;
            // `null` says no more than a key that is not there.
            let read = read_value(&field.ty, true, tolerant);
            arms.push(quote! { #index => #local = #read, });
            inits.push(quote! { #rust: #value, });
        } else if def.tolerant && field.ty.has_default() {
            // A frequently received type: a missing field must not drop the
            // whole object, but it is counted.
            arms.push(quote! { #index => #local = #read_required, });
            inits.push(quote! { #rust: crate::de::or_default(#local, cx, #label, #json), });
        } else {
            arms.push(quote! { #index => #local = #read_required, });
            inits.push(quote! {
                #rust: #local.ok_or_else(|| serde_core::de::Error::missing_field(#json))?,
            });
        }
    }

    if def.fields.iter().any(|field| field.rust == "extra") {
        return Err(format!(
            "`{spec_name}` has a field named `extra`, which clashes with the field for unknown keys; rename it in overrides.toml"
        ));
    }
    field_decls.push(quote! {
        /// Keys Discord sent that this version of RDA has no field for, in
        /// arrival order. Filled only with the `retain-unknown` feature of
        /// `rda-model` and when at least one such key arrived; `None`
        /// otherwise. Serializing writes these keys back after the known fields.
        pub extra: Option<Box<crate::raw::RawObject>>,
    });
    inits.push(quote! { extra: extra.finish(), });
    // Serialized as a map: the `extra` keys are not known at compile time.
    let serialize_body = quote! {
        let mut state = serializer.serialize_map(None)?;
        #( #writes )*
        if let Some(extra) = &self.extra {
            for (key, value) in extra.iter() {
                state.serialize_entry(key, value)?;
            }
        }
        state.end()
    };

    // An object without known fields hands every entry to `extra`.
    let (key_fn, read_loop) = if def.fields.is_empty() {
        (
            quote! {
                fn field(_: &str) -> u16 {
                    crate::de::OTHER_FIELD
                }
            },
            quote! {
                while map.next_key_seed(crate::de::Key(field, &mut extra))?.is_some() {
                    extra.value(&mut map)?;
                }
            },
        )
    } else {
        (
            quote! {
                fn field(key: &str) -> u16 {
                    match key {
                        #( #lookups )*
                        _ => crate::de::OTHER_FIELD,
                    }
                }
            },
            quote! {
                while let Some(key) = map.next_key_seed(crate::de::Key(field, &mut extra))? {
                    match key {
                        #( #arms )*
                        _ => extra.value(&mut map)?,
                    }
                }
            },
        )
    };

    // A struct with a credential gets a `Debug` that shows whether each
    // credential is set but never its value, so logging the struct cannot
    // leak it.
    let (derives, debug_impl) = if def.fields.iter().any(|field| field.secret) {
        let entries = def.fields.iter().map(|field| {
            let rust = ident(&field.rust);
            let label = &field.rust;
            match (field.secret, field.optional) {
                (true, true) => quote! {
                    .field(#label, &self.#rust.as_ref().map(|_| crate::de::Redacted))
                },
                (true, false) => quote! { .field(#label, &crate::de::Redacted) },
                (false, _) => quote! { .field(#label, &self.#rust) },
            }
        });
        let label = &def.name;
        (
            quote! { #[derive(Clone, PartialEq)] },
            quote! {
                impl core::fmt::Debug for #name {
                    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                        f.debug_struct(#label)
                            #( #entries )*
                            .field("extra", &self.extra)
                            .finish()
                    }
                }
            },
        )
    } else {
        (quote! { #[derive(Clone, Debug, PartialEq)] }, quote! {})
    };

    let cx_binding = if uses_cx {
        quote! { let cx = self.0; }
    } else {
        quote! { let _ = self.0; }
    };
    let named_impl = if def.droppable {
        quote! {
            impl crate::de::Named for #name {
                const NAME: &'static str = #label;
            }
        }
    } else {
        quote! {}
    };

    let decode_as_impl = decode_as(
        &name,
        quote! {
            #key_fn
        },
        quote! {
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str(#expecting)
            }

            fn visit_map<A: serde_core::de::MapAccess<'de>>(self, mut map: A) -> Result<O, A::Error> {
                #cx_binding
                #( #locals )*
                let mut extra = crate::de::Extra::default();
                #read_loop
                Ok(O::wrap(#name { #( #inits )* }))
            }
        },
    );

    Ok(quote! {
        #type_docs
        #derives
        #[non_exhaustive]
        pub struct #name {
            #( #field_decls )*
        }

        #debug_impl

        impl serde_core::Serialize for #name {
            fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde_core::ser::SerializeMap as _;
                #serialize_body
            }
        }

        impl<'de> serde_core::Deserialize<'de> for #name {
            fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                <Self as crate::de::Decode<'de>>::decode(deserializer, &mut crate::decode::Context::default())
            }
        }

        #named_impl

        impl<'de> crate::de::Decode<'de> for #name {
            fn decode<D: serde_core::Deserializer<'de>>(deserializer: D, cx: &mut crate::decode::Context) -> Result<Self, D::Error> {
                Self::decode_as(deserializer, cx)
            }

            fn decode_boxed<D: serde_core::Deserializer<'de>>(deserializer: D, cx: &mut crate::decode::Context) -> Result<Box<Self>, D::Error> {
                Self::decode_as(deserializer, cx)
            }
        }

        #decode_as_impl
    })
}

/// The inherent `decode_as` of a generated struct or union: its parser,
/// generic over what the visitor returns (the value, or a box of it; see
/// `Decode::decode_boxed` in `rda-model`). `items` go before the visitor
/// (lookup functions); `visitor` holds the visitor's methods, which see
/// the context as `self.0` and return `O`, built with `O::wrap`.
pub(crate) fn decode_as(name: &Ident, items: TokenStream, visitor: TokenStream) -> TokenStream {
    quote! {
        impl #name {
            /// Parses the object into `O`: the value itself, or a box the
            /// value is moved into once, where it is built.
            fn decode_as<'de, D: serde_core::Deserializer<'de>, O: crate::de::Wrap<Self>>(deserializer: D, cx: &mut crate::decode::Context) -> Result<O, D::Error> {
                #items

                struct Visitor<'c, O>(&'c mut crate::decode::Context, core::marker::PhantomData<fn() -> O>);

                impl<'de, O: crate::de::Wrap<#name>> serde_core::de::Visitor<'de> for Visitor<'_, O> {
                    type Value = O;

                    #visitor
                }

                deserializer.deserialize_map(Visitor(cx, core::marker::PhantomData))
            }
        }
    }
}

/// Formats a token stream as a Rust file with the generated-code header.
///
/// # Errors
///
/// Fails when the tokens do not form a valid Rust file (a generator bug).
pub fn format_file(tokens: TokenStream, header: &str) -> Result<String, String> {
    let file: syn::File =
        syn::parse2(tokens).map_err(|e| format!("generated code does not parse: {e}"))?;
    Ok(format!("{header}\n\n{}", prettyplease::unparse(&file)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def(kind: EnumKind, values: &[Value]) -> EnumDef {
        EnumDef {
            name: "Kind".into(),
            spec_name: "Kinds".into(),
            description: None,
            kind,
            variants: values
                .iter()
                .enumerate()
                .map(|(i, value)| VariantDef {
                    name: format!("V{i}"),
                    value: value.clone(),
                    title: format!("V_{i}"),
                    description: Some("a value".into()),
                })
                .collect(),
        }
    }

    #[test]
    fn emits_parseable_code() {
        let int = emit_enum(&def(EnumKind::Int, &[1.into(), 2.into()])).unwrap();
        let text = format_file(int, "// header").unwrap();
        assert!(text.starts_with("// header\n"));
        assert!(text.contains("Unknown(UnknownValue<i64>)"));
        assert!(text.contains("Self::V0 => Some(\"V_0\")"), "{text}");
        assert!(text.contains("Self::Unknown(_) => None"), "{text}");
        let string = emit_enum(&def(EnumKind::Str, &["a".into()])).unwrap();
        assert!(
            format_file(string, "")
                .unwrap()
                .contains("\"a\" => Self::V0")
        );
    }

    #[test]
    fn rejects_mismatches_and_duplicates() {
        assert!(emit_enum(&def(EnumKind::Int, &["a".into()])).is_err());
        assert!(emit_enum(&def(EnumKind::Int, &[1.into(), 1.into()])).is_err());
    }

    #[test]
    fn sentences() {
        assert_eq!(sentence("a direct message"), "A direct message.");
        assert_eq!(sentence("Done!"), "Done!");
    }
}

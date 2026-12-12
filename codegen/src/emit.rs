//! Rust code emission for generated model types.

use proc_macro2::{Ident, Literal, Span, TokenStream};
use quote::quote;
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
fn docs(text: &str) -> TokenStream {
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
    Ok(tokens)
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

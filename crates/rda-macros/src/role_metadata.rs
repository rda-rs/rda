//! `#[derive(RoleConnectionMetadata)]`: a struct whose fields are the
//! values of an application's linked roles. Each field becomes one role
//! connection metadata record (for registration) and one value of a
//! user's role connection.
//!
//! Everything Discord limits about the records is checked here, at
//! compile time: at most five records, the key's characters and length,
//! the lengths of names, descriptions and their translations, the
//! locales, and that keys are unique.

use std::collections::BTreeSet;

use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::parse::ParseStream;
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, LitStr, Path, Token};

use crate::command::{Errors, Seen, doc_description};
use crate::i18n::DISCORD_LOCALES;
use crate::limits::{
    ROLE_CONNECTION_METADATA_DESCRIPTION, ROLE_CONNECTION_METADATA_KEY,
    ROLE_CONNECTION_METADATA_NAME, ROLE_CONNECTION_METADATA_RECORDS,
};

/// The comparison a record offers, as written in `#[meta(..)]`.
#[derive(Clone, Copy)]
struct Kind {
    /// The `MetadataItemType` variant.
    variant: &'static str,
    /// The value trait the field's type implements.
    value: Value,
}

#[derive(Clone, Copy)]
enum Value {
    Integer,
    Datetime,
    Boolean,
}

// discord: developers/resources/application-role-connection-metadata.mdx,
// "Application Role Connection Metadata Type"
const KINDS: [(&str, Kind); 8] = [
    ("integer_lte", kind("IntegerLessThanEqual", Value::Integer)),
    (
        "integer_gte",
        kind("IntegerGreaterThanEqual", Value::Integer),
    ),
    ("integer_eq", kind("IntegerEqual", Value::Integer)),
    ("integer_neq", kind("IntegerNotEqual", Value::Integer)),
    (
        "datetime_lte",
        kind("DatetimeLessThanEqual", Value::Datetime),
    ),
    (
        "datetime_gte",
        kind("DatetimeGreaterThanEqual", Value::Datetime),
    ),
    ("boolean_eq", kind("BooleanEqual", Value::Boolean)),
    ("boolean_neq", kind("BooleanNotEqual", Value::Boolean)),
];

const fn kind(variant: &'static str, value: Value) -> Kind {
    Kind { variant, value }
}

/// What a field is.
enum Role {
    /// A metadata record and its value.
    Record(Record),
    /// The user's name on the platform.
    PlatformUsername,
    /// Not part of the role connection.
    Skip,
}

struct Record {
    kind: Kind,
    key: String,
    name: String,
    description: String,
    name_localizations: Vec<(String, String)>,
    description_localizations: Vec<(String, String)>,
}

pub(crate) fn expand(input: TokenStream) -> TokenStream {
    let input = match syn::parse2::<DeriveInput>(input) {
        Ok(input) => input,
        Err(error) => return error.to_compile_error(),
    };
    let mut errors = Errors::default();
    let output = generate(&input, &mut errors);
    match errors.0 {
        Some(error) => error.to_compile_error(),
        None => output,
    }
}

fn generate(input: &DeriveInput, errors: &mut Errors) -> TokenStream {
    let mut krate: Path = syn::parse_quote!(::rda);
    for attr in input
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("meta"))
    {
        let result = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("crate") {
                krate = meta.value()?.parse()?;
                Ok(())
            } else {
                Err(meta.error("unknown `#[meta]` key on the struct; expected crate"))
            }
        });
        if let Err(error) = result {
            errors.push(error);
        }
    }
    let ident = &input.ident;
    let fields = match &input.data {
        Data::Struct(data) => match &data.fields {
            Fields::Named(fields) => &fields.named,
            _ => {
                errors.at(
                    ident.span(),
                    "`RoleConnectionMetadata` needs a struct with named fields",
                );
                return TokenStream::new();
            }
        },
        _ => {
            errors.at(
                ident.span(),
                "`RoleConnectionMetadata` can only be derived for a struct",
            );
            return TokenStream::new();
        }
    };
    if !input.generics.params.is_empty() {
        errors.at(
            input.generics.span(),
            "a `RoleConnectionMetadata` struct cannot be generic",
        );
        return TokenStream::new();
    }

    let mut records = Vec::new();
    let mut values = Vec::new();
    let mut keys = BTreeSet::new();
    let mut username: Option<TokenStream> = None;
    for field in fields {
        let Some(field_ident) = &field.ident else {
            continue;
        };
        let Some(role) = parse_field(field, errors) else {
            continue;
        };
        let ty = &field.ty;
        let span = ty.span();
        match role {
            Role::Skip => {}
            Role::PlatformUsername => {
                if username.is_some() {
                    errors.at(
                        field_ident.span(),
                        "only one field can be the `platform_username`",
                    );
                }
                username = Some(quote_spanned! {span=>
                    if let ::core::option::Option::Some(username) =
                        <#ty as #krate::linked_roles::PlatformUsername>::platform_username(
                            &self.#field_ident,
                        )
                    {
                        connection = connection.platform_username(username);
                    }
                });
            }
            Role::Record(record) => {
                if !keys.insert(record.key.clone()) {
                    errors.at(
                        field_ident.span(),
                        format!(
                            "two records use the key `{}`; keys must be unique",
                            record.key
                        ),
                    );
                }
                let Record {
                    kind,
                    key,
                    name,
                    description,
                    name_localizations,
                    description_localizations,
                } = record;
                let variant = syn::Ident::new(kind.variant, Span::call_site());
                let names = name_localizations.iter().map(|(locale, text)| {
                    let locale = quote!(#krate::model::user::Locale::from_value(#locale));
                    quote!(.name_localization(#locale, #text))
                });
                let descriptions = description_localizations.iter().map(|(locale, text)| {
                    let locale = quote!(#krate::model::user::Locale::from_value(#locale));
                    quote!(.description_localization(#locale, #text))
                });
                records.push(quote! {
                    #krate::linked_roles::RoleConnectionMetadata::new(
                        #krate::model::application::MetadataItemType::#variant,
                        #key,
                        #name,
                        #description,
                    )
                    #( #names )*
                    #( #descriptions )*
                });
                let (value_trait, method, setter) = match kind.value {
                    Value::Integer => {
                        (quote!(IntegerValue), quote!(integer_value), quote!(integer))
                    }
                    Value::Datetime => (
                        quote!(DatetimeValue),
                        quote!(datetime_value),
                        quote!(datetime),
                    ),
                    Value::Boolean => {
                        (quote!(BooleanValue), quote!(boolean_value), quote!(boolean))
                    }
                };
                values.push(quote_spanned! {span=>
                    if let ::core::option::Option::Some(value) =
                        <#ty as #krate::linked_roles::#value_trait>::#method(&self.#field_ident)
                    {
                        connection = connection.#setter(#key, value);
                    }
                });
            }
        }
    }
    if records.len() > ROLE_CONNECTION_METADATA_RECORDS {
        errors.at(
            ident.span(),
            format!(
                "{} metadata records; an application can have at most \
                 {ROLE_CONNECTION_METADATA_RECORDS}",
                records.len()
            ),
        );
    }

    quote! {
        impl #krate::linked_roles::RoleMetadata for #ident {
            fn records() -> ::std::vec::Vec<#krate::linked_roles::RoleConnectionMetadata> {
                ::std::vec![ #( #records ),* ]
            }

            fn to_connection(&self) -> #krate::linked_roles::RoleConnection {
                #[allow(unused_mut)]
                let mut connection = #krate::linked_roles::RoleConnection::new();
                #( #values )*
                #username
                connection
            }
        }
    }
}

/// Reads the `#[meta(..)]` of a field; `None` after an error.
fn parse_field(field: &syn::Field, errors: &mut Errors) -> Option<Role> {
    let field_ident = field.ident.as_ref()?;
    let field_name = field_ident.to_string();
    let field_name = field_name.strip_prefix("r#").unwrap_or(&field_name);
    let attrs: Vec<_> = field
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("meta"))
        .collect();
    if attrs.is_empty() {
        errors.at(
            field_ident.span(),
            "every field needs `#[meta(..)]`: a comparison such as `integer_gte`, \
             `platform_username`, or `skip`",
        );
        return None;
    }
    let mut kind: Option<(Kind, Span)> = None;
    let mut platform_username = false;
    let mut skip = false;
    let mut key: Option<LitStr> = None;
    let mut name: Option<LitStr> = None;
    let mut description: Option<LitStr> = None;
    let mut name_localizations = Vec::new();
    let mut description_localizations = Vec::new();
    let mut failed = false;
    let mut seen = Seen::default();
    for attr in attrs {
        let result = attr.parse_nested_meta(|meta| {
            let path = &meta.path;
            // These two add up.
            if !path.is_ident("name_localizations") && !path.is_ident("description_localizations") {
                seen.check(&meta)?;
            }
            if let Some((_, found)) = KINDS.iter().find(|(word, _)| path.is_ident(word)) {
                if kind.is_some() {
                    return Err(meta.error("a field has one comparison"));
                }
                kind = Some((*found, path.span()));
            } else if path.is_ident("platform_username") {
                platform_username = true;
            } else if path.is_ident("skip") {
                skip = true;
            } else if path.is_ident("key") {
                key = Some(meta.value()?.parse()?);
            } else if path.is_ident("name") {
                name = Some(meta.value()?.parse()?);
            } else if path.is_ident("description") {
                description = Some(meta.value()?.parse()?);
            } else if path.is_ident("name_localizations") {
                let content;
                syn::parenthesized!(content in meta.input);
                name_localizations.extend(parse_localizations(&content)?);
            } else if path.is_ident("description_localizations") {
                let content;
                syn::parenthesized!(content in meta.input);
                description_localizations.extend(parse_localizations(&content)?);
            } else {
                return Err(meta.error(
                    "unknown `#[meta]` key; expected a comparison (integer_lte, integer_gte, \
                     integer_eq, integer_neq, datetime_lte, datetime_gte, boolean_eq, \
                     boolean_neq), platform_username, skip, key, name, description, \
                     name_localizations or description_localizations",
                ));
            }
            Ok(())
        });
        if let Err(error) = result {
            errors.push(error);
            failed = true;
        }
    }
    if failed {
        return None;
    }
    let roles = usize::from(kind.is_some()) + usize::from(platform_username) + usize::from(skip);
    if roles != 1 {
        errors.at(
            field_ident.span(),
            "a field is exactly one of: a comparison such as `integer_gte`, \
             `platform_username` or `skip`",
        );
        return None;
    }
    let Some((kind, _)) = kind else {
        let extra = [&key, &name, &description]
            .into_iter()
            .flatten()
            .next()
            .map(LitStr::span)
            .or_else(|| {
                (!name_localizations.is_empty() || !description_localizations.is_empty())
                    .then(|| field_ident.span())
            });
        if let Some(span) = extra {
            errors.at(
                span,
                "key, name, description and translations belong to metadata records, not \
                 to `platform_username` or `skip` fields",
            );
            return None;
        }
        return Some(if skip {
            Role::Skip
        } else {
            Role::PlatformUsername
        });
    };

    let mut ok = true;
    let (key, key_span) = match &key {
        Some(key) => (key.value(), key.span()),
        None => (field_name.to_owned(), field_ident.span()),
    };
    if !valid_key(&key) {
        errors.at(
            key_span,
            format!(
                "invalid metadata key `{key}`: use 1-{ROLE_CONNECTION_METADATA_KEY} characters \
                 of a-z, 0-9 and _ (set it with `key = \"..\"`)"
            ),
        );
        ok = false;
    }
    let (name, name_span) = match &name {
        Some(name) => (name.value(), name.span()),
        None => (default_name(field_name), field_ident.span()),
    };
    ok &= check_length(
        &name,
        ROLE_CONNECTION_METADATA_NAME,
        "name",
        name_span,
        errors,
    );
    let description = match (&description, doc_description(&field.attrs)) {
        (Some(description), _) => {
            ok &= check_length(
                &description.value(),
                ROLE_CONNECTION_METADATA_DESCRIPTION,
                "description",
                description.span(),
                errors,
            );
            description.value()
        }
        (None, Some(doc)) => {
            if !(1..=ROLE_CONNECTION_METADATA_DESCRIPTION).contains(&doc.chars().count()) {
                errors.at(
                    field_ident.span(),
                    format!(
                        "the doc comment's first paragraph, used as the description, has {} \
                         characters; descriptions are 1-{ROLE_CONNECTION_METADATA_DESCRIPTION} \
                         (set one with `description = \"..\"`)",
                        doc.chars().count()
                    ),
                );
                ok = false;
            }
            doc
        }
        (None, None) => {
            errors.at(
                field_ident.span(),
                "a metadata record needs a description: a doc comment on the field or \
                 `description = \"..\"`",
            );
            return None;
        }
    };
    ok &= check_localizations(
        &name_localizations,
        ROLE_CONNECTION_METADATA_NAME,
        "name",
        errors,
    );
    ok &= check_localizations(
        &description_localizations,
        ROLE_CONNECTION_METADATA_DESCRIPTION,
        "description",
        errors,
    );
    ok.then(|| {
        Role::Record(Record {
            kind,
            key,
            name,
            description,
            name_localizations: strip_spans(name_localizations),
            description_localizations: strip_spans(description_localizations),
        })
    })
}

/// `"de" = "Stufe", "pt-BR" = ".."`.
fn parse_localizations(input: ParseStream<'_>) -> syn::Result<Vec<(LitStr, LitStr)>> {
    let mut pairs = Vec::new();
    while !input.is_empty() {
        let locale: LitStr = input.parse()?;
        input.parse::<Token![=]>()?;
        let text: LitStr = input.parse()?;
        pairs.push((locale, text));
        if input.is_empty() {
            break;
        }
        input.parse::<Token![,]>()?;
    }
    Ok(pairs)
}

fn check_localizations(
    pairs: &[(LitStr, LitStr)],
    max: usize,
    what: &str,
    errors: &mut Errors,
) -> bool {
    let mut ok = true;
    let mut seen = BTreeSet::new();
    for (locale, text) in pairs {
        let code = locale.value();
        if !DISCORD_LOCALES.contains(&code.as_str()) {
            errors.at(
                locale.span(),
                format!("`{code}` is not a Discord locale (such as `de`, `fr` or `pt-BR`)"),
            );
            ok = false;
        } else if !seen.insert(code.clone()) {
            errors.at(
                locale.span(),
                format!("the {what} is translated to `{code}` twice"),
            );
            ok = false;
        }
        ok &= check_length(&text.value(), max, what, text.span(), errors);
    }
    ok
}

fn strip_spans(pairs: Vec<(LitStr, LitStr)>) -> Vec<(String, String)> {
    pairs
        .into_iter()
        .map(|(locale, text)| (locale.value(), text.value()))
        .collect()
}

fn check_length(text: &str, max: usize, what: &str, span: Span, errors: &mut Errors) -> bool {
    let length = text.chars().count();
    if (1..=max).contains(&length) {
        return true;
    }
    errors.at(
        span,
        format!("a metadata {what} is 1-{max} characters, this one has {length}"),
    );
    false
}

/// Discord's key rule: 1 to 50 characters of `a-z`, `0-9` and `_`.
// discord: developers/resources/application-role-connection-metadata.mdx,
// "Application Role Connection Metadata Structure" (key)
fn valid_key(key: &str) -> bool {
    (1..=ROLE_CONNECTION_METADATA_KEY).contains(&key.len())
        && key
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}

/// `trophy_count` → `Trophy count`.
fn default_name(field: &str) -> String {
    let spaced = field.trim_matches('_').replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_default_to_the_field() {
        assert_eq!(default_name("trophy_count"), "Trophy count");
        assert_eq!(default_name("level"), "Level");
    }

    #[test]
    fn keys_follow_discords_rule() {
        assert!(valid_key("level_2"));
        assert!(!valid_key(""));
        assert!(!valid_key("Level"));
        assert!(!valid_key("with-dash"));
        assert!(!valid_key(&"k".repeat(51)));
        assert!(valid_key(&"k".repeat(50)));
    }

    fn errors_of(input: TokenStream) -> String {
        expand(input).to_string()
    }

    #[test]
    fn records_compile_to_the_trait() {
        let output = errors_of(quote! {
            struct Rank {
                /// Reached at least this level
                #[meta(integer_gte, name = "Level", name_localizations("de" = "Stufe"))]
                level: i64,
                #[meta(platform_username)]
                username: String,
                #[meta(skip)]
                internal: u8,
            }
        });
        assert!(output.contains("RoleMetadata for Rank"), "{output}");
        assert!(output.contains("IntegerGreaterThanEqual"), "{output}");
        assert!(
            output.contains("\"Reached at least this level\""),
            "{output}"
        );
        assert!(
            output.contains("Locale :: from_value (\"de\") , \"Stufe\")"),
            "{output}"
        );
        assert!(!output.contains("compile_error"), "{output}");
    }

    #[test]
    fn limits_are_compile_errors() {
        let output = errors_of(quote! {
            struct Bad {
                #[meta(integer_gte, key = "Bad-Key", description = "d")]
                a: i64,
                #[meta(boolean_eq, name = "", description = "d")]
                b: bool,
                /// d
                #[meta(boolean_eq, key = "dup")]
                c: bool,
                /// d
                #[meta(boolean_eq, key = "dup")]
                d: bool,
                /// d
                #[meta(boolean_eq, name_localizations("xx" = "X"))]
                h: bool,
                #[meta(datetime_gte)]
                e: u8,
                #[meta(integer_eq, boolean_eq, description = "d")]
                f: i64,
                g: i64,
            }
        });
        for expected in [
            "invalid metadata key `Bad-Key`",
            "a metadata name is 1-100 characters, this one has 0",
            "`xx` is not a Discord locale",
            "two records use the key `dup`",
            "needs a description",
            "a field has one comparison",
            "every field needs `#[meta(..)]`",
        ] {
            assert!(output.contains(expected), "{expected}: {output}");
        }
    }

    #[test]
    fn at_most_five_records() {
        let output = errors_of(quote! {
            struct Many {
                /// d
                #[meta(integer_eq)] a: i64,
                /// d
                #[meta(integer_eq)] b: i64,
                /// d
                #[meta(integer_eq)] c: i64,
                /// d
                #[meta(integer_eq)] d: i64,
                /// d
                #[meta(integer_eq)] e: i64,
                /// d
                #[meta(integer_eq)] f: i64,
            }
        });
        assert!(
            output.contains("6 metadata records; an application can have at most 5"),
            "{output}"
        );
    }

    #[test]
    fn long_descriptions_are_refused() {
        let long = "d".repeat(201);
        let output = errors_of(quote! {
            struct Long {
                #[meta(boolean_eq, description = #long)]
                a: bool,
            }
        });
        assert!(
            output.contains("a metadata description is 1-200 characters, this one has 201"),
            "{output}"
        );
    }
}

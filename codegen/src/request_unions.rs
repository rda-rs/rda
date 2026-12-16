//! Request unions: a `oneOf` of request objects inside a request body, such
//! as the option list of a command or the actions of an auto moderation rule.
//!
//! A request union becomes a `#[non_exhaustive]` enum in `rda_http::api` with
//! one variant per object and a `Raw(RawValue)` variant for shapes this
//! version of RDA has no type for. Only `Serialize` is generated: each
//! variant writes its object as it is, so no discriminator is needed and
//! unions without one work the same way.
//!
//! Where `rda-http` already has a hand-written builder type for the union
//! (message components), `[request_union]` in the overrides names that type
//! instead, and no enum is generated: one type per concept, with the
//! builder's validation.

use std::collections::{BTreeMap, BTreeSet};

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use crate::emit::{docs, sentence};
use crate::openapi::Schema;
use crate::overrides::Overrides;
use crate::types::Location;
use crate::unions::{UnionInfo, Unions, union_members};

/// A request union.
#[derive(Clone, Debug)]
pub struct RequestUnion {
    /// The generated enum (module `api`) or the hand-written type (a module
    /// path starting with `crate::`).
    pub location: Location,
    /// The `Schema.field` names that use it.
    pub users: Vec<String>,
    /// The variants as (variant name, struct Rust name); empty for a
    /// hand-written type.
    pub variants: Vec<(String, String)>,
}

impl RequestUnion {
    /// Whether the type is hand-written rather than generated.
    pub fn hand_written(&self) -> bool {
        self.location.module.starts_with("crate::")
    }
}

/// Request unions by their sorted variant schema names.
pub type RequestUnions = BTreeMap<Vec<String>, RequestUnion>;

/// Finds the unions among request schemas. `fields` are the schemas to look
/// at, each with its user key: `Schema.field` for a property of a request
/// object, the operation ID for a whole request body. `objects` are the
/// locations of the request structs, which are the possible variants;
/// `taken` the names already used in `api`, extended with the generated
/// enum names.
///
/// # Errors
///
/// Fails when a union has no entry in `[request_union]`, a name is taken,
/// or an entry names no union.
pub fn discover<'a>(
    fields: impl IntoIterator<Item = (String, &'a Schema)>,
    objects: &BTreeMap<String, Location>,
    overrides: &Overrides,
    taken: &mut BTreeSet<String>,
) -> Result<RequestUnions, String> {
    let mut users: BTreeMap<Vec<String>, Vec<String>> = BTreeMap::new();
    for (user, schema) in fields {
        if let Some(members) = union_members(schema, objects) {
            users.entry(members).or_default().push(user);
        }
    }
    let mut unions = RequestUnions::new();
    for (members, fields) in users {
        let target = fields
            .iter()
            .find_map(|field| overrides.request_union.get(field))
            .ok_or_else(|| {
                format!(
                    "the request union used by {} has no name; add it to [request_union] in \
                     overrides.toml",
                    fields[0]
                )
            })?;
        let union = match target.rsplit_once("::") {
            Some((module, name)) if module.starts_with("crate::") => RequestUnion {
                location: Location {
                    module: module.to_owned(),
                    name: name.to_owned(),
                },
                users: fields,
                variants: Vec::new(),
            },
            Some(_) => {
                return Err(format!(
                    "[request_union] `{target}`: a hand-written type is a path starting with \
                     `crate::`"
                ));
            }
            None => {
                if !taken.insert(target.clone()) {
                    return Err(format!(
                        "request union name `{target}` is already used in `api`"
                    ));
                }
                let names: Vec<&str> = members.iter().map(|m| objects[m].name.as_str()).collect();
                RequestUnion {
                    location: Location {
                        module: crate::request_emit::MODULE.to_owned(),
                        name: target.clone(),
                    },
                    users: fields,
                    variants: variant_names(&names)
                        .into_iter()
                        .zip(names.iter().map(|n| (*n).to_owned()))
                        .collect(),
                }
            }
        };
        unions.insert(members, union);
    }
    for key in overrides.request_union.keys() {
        if !unions.values().any(|u| u.users.contains(key)) {
            return Err(format!("[request_union] `{key}` names no request union"));
        }
    }
    Ok(unions)
}

/// The model unions plus the request unions, for resolving request fields.
pub fn merged(model: &Unions, requests: &RequestUnions) -> Unions {
    let mut all = model.clone();
    for (members, union) in requests {
        all.insert(
            members.clone(),
            UnionInfo {
                location: union.location.clone(),
                users: union.users.clone(),
            },
        );
    }
    all
}

/// Variant names: the struct names without the words all of them share at
/// the start and at the end (`BlockMessageAction` and `FlagToChannelAction`
/// become `BlockMessage` and `FlagToChannel`). When that would leave a name
/// empty, only the shared words at the end are dropped; when even that
/// would, the full names are used.
fn variant_names(names: &[&str]) -> Vec<String> {
    let words: Vec<Vec<String>> = names.iter().map(|n| split_words(n)).collect();
    let shortest = words.iter().map(Vec::len).min().unwrap_or_default();
    let shared = |pick: &dyn Fn(&[String], usize) -> &String| {
        (0..shortest)
            .take_while(|&i| words.iter().all(|w| pick(w, i) == pick(&words[0], i)))
            .count()
    };
    let back = shared(&|w, i| &w[w.len() - 1 - i]);
    let fits = |front: usize| words.iter().all(|w| front + back < w.len());
    let front = shared(&|w, i| &w[i]);
    let front = if fits(front) { front } else { 0 };
    if !fits(front) {
        return names.iter().map(|n| (*n).to_owned()).collect();
    }
    words
        .iter()
        .map(|w| w[front..w.len() - back].concat())
        .collect()
}

fn split_words(text: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for c in text.chars() {
        match words.last_mut() {
            Some(word) if !c.is_ascii_uppercase() => word.push(c),
            _ => words.push(c.to_string()),
        }
    }
    words
}

/// Emits a generated request union: the enum, a `From` impl per variant
/// type and a `Serialize` impl. The type doc is the union's `[schema_doc]`
/// entry (keyed by its Rust name), else a generic line naming its users.
pub fn emit(union: &RequestUnion, overrides: &Overrides) -> TokenStream {
    let name = format_ident!("{}", union.location.name);
    let summary = docs(&union_doc(
        union,
        overrides.schema_doc.get(&union.location.name),
    ));
    let variants = union.variants.iter().map(|(variant, ty)| {
        let variant = format_ident!("{variant}");
        let doc = format!(" The [`{ty}`](crate::api::{ty}) shape.");
        let ty = format_ident!("{ty}");
        quote! { #[doc = #doc] #variant(crate::api::#ty), }
    });
    let from = union.variants.iter().map(|(variant, ty)| {
        let variant = format_ident!("{variant}");
        let ty = format_ident!("{ty}");
        quote! {
            impl From<crate::api::#ty> for #name {
                fn from(value: crate::api::#ty) -> Self {
                    Self::#variant(value)
                }
            }
        }
    });
    let arms = union.variants.iter().map(|(variant, _)| {
        let variant = format_ident!("{variant}");
        quote! { Self::#variant(value) => value.serialize(serializer), }
    });
    quote! {
        #summary
        #[derive(Clone, Debug, PartialEq)]
        #[non_exhaustive]
        #[allow(clippy::large_enum_variant)]
        pub enum #name {
            #( #variants )*
            /// Any JSON object, sent as it is: for a shape this version of RDA
            /// has no type for.
            Raw(rda_model::raw::RawValue),
        }

        #( #from )*

        impl From<rda_model::raw::RawValue> for #name {
            fn from(value: rda_model::raw::RawValue) -> Self {
                Self::Raw(value)
            }
        }

        impl serde_core::Serialize for #name {
            fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                match self {
                    #( #arms )*
                    Self::Raw(value) => value.serialize(serializer),
                }
            }
        }
    }
}

/// The type doc of a generated request union: `description` (its
/// `[schema_doc]` entry), or a generic line naming the fields that use it,
/// followed by how its variants are sent.
fn union_doc(union: &RequestUnion, description: Option<&String>) -> String {
    let sent = "Each variant is sent as its object; [`Raw`](Self::Raw) sends any JSON object \
                as it is.";
    match description {
        Some(text) => format!("{}\n\n{sent}", sentence(text)),
        None => format!(
            "One of several request object shapes.\n\nUsed by {}. {sent}",
            union
                .users
                .iter()
                .map(|u| format!("`{u}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn union_docs_come_from_schema_doc_or_are_generic() {
        let union = RequestUnion {
            location: location("ShapeRequest"),
            users: vec!["Owner.shapes".to_owned()],
            variants: Vec::new(),
        };
        let generic = union_doc(&union, None);
        assert!(generic.starts_with("One of several request object shapes."));
        assert!(generic.contains("`Owner.shapes`"), "{generic}");
        let described = union_doc(&union, Some(&"a shape to send".to_owned()));
        assert!(described.starts_with("A shape to send.\n\n"), "{described}");
        assert!(!described.contains("Owner.shapes"), "{described}");
        assert!(described.ends_with("sends any JSON object as it is."));
    }

    #[test]
    fn variant_names_drop_shared_words() {
        assert_eq!(
            variant_names(&["BlockMessageAction", "FlagToChannelAction"]),
            ["BlockMessage", "FlagToChannel"]
        );
        assert_eq!(
            variant_names(&[
                "ApplicationCommandStringOption",
                "ApplicationCommandSubcommandGroupOption"
            ]),
            ["String", "SubcommandGroup"]
        );
        // Names that would be empty keep their shared start.
        assert_eq!(
            variant_names(&["IncomingWebhookRequest", "IncomingWebhookUpdateRequest"]),
            ["IncomingWebhook", "IncomingWebhookUpdate"]
        );
        assert_eq!(
            variant_names(&["Request", "OtherRequest"]),
            ["Request", "OtherRequest"]
        );
    }

    fn location(name: &str) -> Location {
        Location {
            module: "api".to_owned(),
            name: name.to_owned(),
        }
    }

    #[test]
    fn unions_are_named_from_the_overrides() {
        let objects: BTreeMap<String, Location> = ["RoleValue", "UserValue"]
            .into_iter()
            .map(|n| (n.to_owned(), location(n)))
            .collect();
        let union = Schema::Array(Box::new(Schema::OneOf(vec![
            Schema::Ref("UserValue".to_owned()),
            Schema::Ref("RoleValue".to_owned()),
        ])));
        let owners = || [("Select.values".to_owned(), &union)];
        let named: Overrides =
            toml::from_str("[request_union]\n\"Select.values\" = \"DefaultValueRequest\"\n")
                .unwrap();
        let mut taken = BTreeSet::new();
        let unions = discover(owners(), &objects, &named, &mut taken).unwrap();
        let union = &unions[&vec!["RoleValue".to_owned(), "UserValue".to_owned()]];
        assert!(!union.hand_written());
        assert_eq!(
            union.variants,
            [
                ("Role".to_owned(), "RoleValue".to_owned()),
                ("User".to_owned(), "UserValue".to_owned())
            ]
        );
        assert!(taken.contains("DefaultValueRequest"));
        let tokens = emit(union, &named).to_string();
        assert!(tokens.contains("Raw (rda_model :: raw :: RawValue)"));

        let builder: Overrides =
            toml::from_str("[request_union]\n\"Select.values\" = \"crate::builders::Value\"\n")
                .unwrap();
        let unions = discover(owners(), &objects, &builder, &mut BTreeSet::new()).unwrap();
        assert!(unions.values().all(RequestUnion::hand_written));

        let missing = discover(
            owners(),
            &objects,
            &Overrides::default(),
            &mut BTreeSet::new(),
        );
        assert!(missing.unwrap_err().contains("has no name"));
        let unused: Overrides =
            toml::from_str("[request_union]\n\"Other.field\" = \"X\"\n").unwrap();
        assert!(discover([], &objects, &unused, &mut BTreeSet::new()).is_err());
    }
}

//! Mapping schema fields to Rust types.

use std::collections::BTreeMap;

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use crate::openapi::Schema;
use crate::overrides::{FieldType, Overrides};

/// A Rust type for a generated field.
#[derive(Clone, Debug, PartialEq)]
pub enum RustType {
    /// `Id<{marker}Marker>`.
    Id(String),
    /// `Str`.
    Str,
    /// `Timestamp`.
    Timestamp,
    /// `ImageHash`.
    ImageHash,
    /// `Permissions`.
    Permissions,
    /// `bool`.
    Bool,
    /// `i64` (every schema integer; Discord's values fit).
    Int,
    /// `u32`, for a schema integer that is never negative (`[wire_type]`).
    UInt32,
    /// `u64`, for a size in bytes (`[wire_type]`).
    UInt64,
    /// `f64`.
    Float,
    /// `RawValue`: untyped JSON, for open-ended fields and unions not typed yet.
    Raw,
    /// `bool`: whether a key whose only value is `null` was sent. Discord uses
    /// such keys as flags (`premium_subscriber: null` means "is the Booster
    /// role").
    Presence,
    /// A hand-written bit set type (`[flags_type]`), by module and name.
    /// It has a `Default` (the empty set).
    Flags {
        /// The public module.
        module: String,
        /// The Rust type name.
        name: String,
    },
    /// A value whose JSON form is not that of its type (`[wire_type]`).
    Wire(crate::wire::Form),
    /// A generated type, by module and name.
    Named {
        /// The public module.
        module: String,
        /// The Rust type name.
        name: String,
    },
    /// `Option<T>`, for nullable list elements.
    Option(Box<RustType>),
    /// `Vec<T>`.
    Vec(Box<RustType>),
    /// `BTreeMap<K, T>`, for objects with arbitrary keys (`[map_key]`).
    Map {
        /// The type of the keys.
        key: Box<RustType>,
        /// The type of the values.
        value: Box<RustType>,
    },
    /// `Box<T>`, for a type that contains itself.
    Boxed(Box<RustType>),
}

impl RustType {
    /// Whether the type has a `Default` (empty string, zero, `false`, empty
    /// collection), so a missing field can fall back to it.
    pub fn has_default(&self) -> bool {
        if let Self::Wire(form) = self {
            return form.has_default();
        }
        matches!(
            self,
            Self::Str
                | Self::Int
                | Self::UInt32
                | Self::UInt64
                | Self::Float
                | Self::Bool
                | Self::Raw
                | Self::Permissions
                | Self::Presence
                | Self::Flags { .. }
                | Self::Vec(_)
                | Self::Map { .. }
        )
    }

    /// The type as tokens, with fully qualified paths.
    pub fn tokens(&self) -> TokenStream {
        match self {
            Self::Id(marker) => {
                let marker = format_ident!("{marker}Marker");
                quote! { crate::id::Id<crate::id::marker::#marker> }
            }
            Self::Str => quote! { crate::str::Str },
            Self::Timestamp => quote! { crate::timestamp::Timestamp },
            Self::ImageHash => quote! { crate::image_hash::ImageHash },
            Self::Permissions => quote! { crate::permissions::Permissions },
            Self::Bool => quote! { bool },
            Self::Int => quote! { i64 },
            Self::UInt32 => quote! { u32 },
            Self::UInt64 => quote! { u64 },
            Self::Float => quote! { f64 },
            Self::Wire(form) => form.value(),
            Self::Raw => quote! { crate::raw::RawValue },
            Self::Presence => quote! { bool },
            Self::Named { module, name } | Self::Flags { module, name } => {
                let module = format_ident!("{module}");
                let name = format_ident!("{name}");
                quote! { crate::#module::#name }
            }
            Self::Option(inner) => {
                let inner = inner.tokens();
                quote! { Option<#inner> }
            }
            Self::Vec(inner) => {
                let inner = inner.tokens();
                quote! { Vec<#inner> }
            }
            Self::Map { key, value } => {
                let (key, value) = (key.tokens(), value.tokens());
                quote! { std::collections::BTreeMap<#key, #value> }
            }
            Self::Boxed(inner) => {
                let inner = inner.tokens();
                quote! { Box<#inner> }
            }
        }
    }
}

impl RustType {
    /// Whether the type is raw JSON or holds some.
    pub fn holds_raw(&self) -> bool {
        match self {
            Self::Raw => true,
            Self::Option(inner)
            | Self::Vec(inner)
            | Self::Map { value: inner, .. }
            | Self::Boxed(inner) => inner.holds_raw(),
            _ => false,
        }
    }
}

/// Where a generated schema lives: its module and Rust name.
#[derive(Clone, Debug)]
pub struct Location {
    /// The public module.
    pub module: String,
    /// The Rust type name.
    pub name: String,
}

/// What the resolver needs to know about the surrounding schema.
pub struct Context<'a> {
    /// Locations of every generated schema.
    pub locations: &'a BTreeMap<String, Location>,
    /// Every union, by variant schema names.
    pub unions: &'a crate::unions::Unions,
    /// The overrides.
    pub overrides: &'a Overrides,
    /// The schema that owns the field.
    pub owner: &'a str,
    /// The field's JSON name.
    pub field: &'a str,
}

impl Context<'_> {
    /// The marker of the ID in this field.
    ///
    /// # Errors
    ///
    /// Fails for an ID that is neither given a marker nor listed as generic,
    /// so that a new field gets its type before it is published.
    fn id_marker(&self) -> Result<String, String> {
        let markers = &self.overrides.id_marker;
        let place = format!("{}.{}", self.owner, self.field);
        // An entry for this one field wins over those for a field name.
        let marker = if let Some(marker) = markers.owner_field.get(&place) {
            Some(marker)
        } else if markers.generic.contains(&place) {
            return Ok("Generic".to_owned());
        } else if self.field == "id" {
            markers.owner.get(self.owner)
        } else {
            markers.field.get(self.field)
        };
        match marker {
            Some(marker) => Ok(marker.clone()),
            None => Err(format!(
                "`{place}` is an ID of an unknown kind; give it a marker under [id_marker], or \
                 list it in `generic` there"
            )),
        }
    }
}

/// Resolves a field schema to a Rust type and whether the field may be `null`.
///
/// # Errors
///
/// Fails when the field refers to a schema that is not generated.
pub fn resolve(schema: &Schema, ctx: &Context<'_>) -> Result<(RustType, bool), String> {
    let is_null = |s: &Schema| matches!(s, Schema::Primitive { types, .. } if types == &["null"]);
    Ok(match schema {
        Schema::Ref(name) => match name.as_str() {
            "SnowflakeType" => (RustType::Id(ctx.id_marker()?), false),
            "Int53Type" | "UInt32Type" => (RustType::Int, false),
            other => {
                let location = ctx.locations.get(other).ok_or_else(|| {
                    format!(
                        "{}.{}: refers to `{other}`, which is not generated",
                        ctx.owner, ctx.field
                    )
                })?;
                let named = RustType::Named {
                    module: location.module.clone(),
                    name: location.name.clone(),
                };
                // A type that contains itself needs indirection.
                let named = if other == ctx.owner {
                    RustType::Boxed(Box::new(named))
                } else {
                    named
                };
                (named, false)
            }
        },
        Schema::OneOf(items) | Schema::AnyOf(items) => {
            let nullable = items.iter().any(is_null);
            let rest: Vec<&Schema> = items.iter().filter(|s| !is_null(s)).collect();
            match rest.as_slice() {
                [single] => {
                    let (ty, inner_nullable) = resolve(single, ctx)?;
                    (ty, nullable || inner_nullable)
                }
                // A union of objects told apart by a discriminator; anything
                // else (such as a string-or-integer nonce) stays raw JSON.
                _ => {
                    let members: Option<Vec<String>> = rest
                        .iter()
                        .map(|s| match s {
                            Schema::Ref(name) => Some(name.clone()),
                            _ => None,
                        })
                        .collect();
                    let union = members.and_then(|mut m| {
                        m.sort();
                        ctx.unions.get(&m)
                    });
                    let ty = union.map_or(RustType::Raw, |u| RustType::Named {
                        module: u.location.module.clone(),
                        name: u.location.name.clone(),
                    });
                    (ty, nullable)
                }
            }
        }
        Schema::Fixed { inner, .. } => resolve(inner, ctx)?,
        Schema::AllOf(items) => match items.as_slice() {
            [single] => resolve(single, ctx)?,
            _ => (RustType::Raw, false),
        },
        // discord: discord-api-docs developers/topics/permissions.mdx, Role Tags
        // (a `null` value means true; an absent key means false).
        Schema::Primitive { types, .. } if types == &["null"] => (RustType::Presence, false),
        Schema::Primitive { types, format } => {
            let nullable = types.iter().any(|t| t == "null");
            let non_null: Vec<&str> = types
                .iter()
                .map(String::as_str)
                .filter(|t| *t != "null")
                .collect();
            let ty = match non_null.as_slice() {
                ["string"] if format.as_deref() == Some("date-time") => RustType::Timestamp,
                ["string"]
                    if ctx
                        .overrides
                        .plain_string
                        .iter()
                        .any(|entry| entry.split_once('.') == Some((ctx.owner, ctx.field))) =>
                {
                    RustType::Str
                }
                ["string"] => match ctx.overrides.string_type(ctx.owner, ctx.field) {
                    Some(FieldType::ImageHash) => RustType::ImageHash,
                    Some(FieldType::Permissions) => RustType::Permissions,
                    None => RustType::Str,
                },
                ["integer"] => RustType::Int,
                ["number"] => RustType::Float,
                ["boolean"] => RustType::Bool,
                _ => RustType::Raw,
            };
            (ty, nullable)
        }
        Schema::Enum { base, .. } => (
            if base == "integer" {
                RustType::Int
            } else {
                RustType::Str
            },
            false,
        ),
        Schema::Array(items) => {
            let (inner, inner_nullable) = resolve(items, ctx)?;
            let inner = if inner_nullable {
                RustType::Option(Box::new(inner))
            } else {
                inner
            };
            (RustType::Vec(Box::new(inner)), false)
        }
        Schema::Object {
            properties,
            additional,
            ..
        } => match (properties.is_empty(), additional) {
            (true, Some(values)) => {
                let (inner, inner_nullable) = resolve(values, ctx)?;
                let inner = if inner_nullable {
                    RustType::Option(Box::new(inner))
                } else {
                    inner
                };
                let key = ctx.overrides.map_key(ctx.owner, ctx.field);
                let map = RustType::Map {
                    key: Box::new(key),
                    value: Box::new(inner),
                };
                (map, false)
            }
            _ => (RustType::Raw, false),
        },
        Schema::Any | Schema::Invalid(_) => (RustType::Raw, false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve_field(field: &str, schema: &Schema) -> (RustType, bool) {
        try_resolve(field, schema).unwrap()
    }

    fn try_resolve(field: &str, schema: &Schema) -> Result<(RustType, bool), String> {
        let overrides: Overrides = toml::from_str(
            "[field_type]\navatar = \"image_hash\"\n\
             [id_marker]\ngeneric = [\"UserResponse.target_id\", \"UserResponse.owner_id\"]\n\
             [id_marker.field]\nguild_id = \"Guild\"\nowner_id = \"User\"\n\
             [id_marker.owner]\nUserResponse = \"User\"\n",
        )
        .unwrap();
        let locations = BTreeMap::new();
        let unions = crate::unions::Unions::new();
        let ctx = Context {
            locations: &locations,
            unions: &unions,
            overrides: &overrides,
            owner: "UserResponse",
            field,
        };
        resolve(schema, &ctx)
    }

    fn primitive(types: &[&str], format: Option<&str>) -> Schema {
        Schema::Primitive {
            types: types.iter().map(|t| (*t).to_owned()).collect(),
            format: format.map(str::to_owned),
        }
    }

    #[test]
    fn snowflakes_get_markers() {
        let snowflake = Schema::Ref("SnowflakeType".to_owned());
        assert_eq!(
            resolve_field("id", &snowflake),
            (RustType::Id("User".to_owned()), false)
        );
        assert_eq!(
            resolve_field("guild_id", &snowflake),
            (RustType::Id("Guild".to_owned()), false)
        );
        assert_eq!(
            resolve_field("target_id", &snowflake),
            (RustType::Id("Generic".to_owned()), false)
        );
        // The entry of one field wins over that of its name.
        assert_eq!(
            resolve_field("owner_id", &snowflake),
            (RustType::Id("Generic".to_owned()), false)
        );
        // An ID nobody decided about is an error, not a generic one.
        let error = try_resolve("other_id", &snowflake).unwrap_err();
        assert!(error.contains("`UserResponse.other_id`"), "{error}");
    }

    #[test]
    fn primitives_and_nullability() {
        assert_eq!(
            resolve_field("x", &primitive(&["string", "null"], None)),
            (RustType::Str, true)
        );
        assert_eq!(
            resolve_field("avatar", &primitive(&["string"], None)),
            (RustType::ImageHash, false)
        );
        assert_eq!(
            resolve_field("x", &primitive(&["string"], Some("date-time"))),
            (RustType::Timestamp, false)
        );
        let nullable_items = Schema::Array(Box::new(primitive(&["integer", "null"], None)));
        assert_eq!(
            resolve_field("x", &nullable_items),
            (
                RustType::Vec(Box::new(RustType::Option(Box::new(RustType::Int)))),
                false
            )
        );
    }

    #[test]
    fn unions_fall_back_to_raw() {
        let union = Schema::OneOf(vec![
            primitive(&["string"], None),
            primitive(&["integer"], None),
        ]);
        assert_eq!(resolve_field("nonce", &union), (RustType::Raw, false));
        let missing = Schema::Ref("NotGenerated".to_owned());
        let overrides = Overrides::default();
        let locations = BTreeMap::new();
        let unions = crate::unions::Unions::new();
        let ctx = Context {
            locations: &locations,
            unions: &unions,
            overrides: &overrides,
            owner: "A",
            field: "b",
        };
        assert!(resolve(&missing, &ctx).is_err());
    }
}

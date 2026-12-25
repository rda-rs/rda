//! Property unions: a `oneOf` of object schemas told apart by a discriminator
//! field (`type`, `trigger_type`, ...).
//!
//! Each union becomes a `#[non_exhaustive]` enum with one variant per object
//! schema and an `Unknown { kind, raw }` variant. It is parsed in a single pass
//! by a superset visitor: every field any variant has is read into a local, and
//! the variant is chosen at the end from the discriminator, which may arrive
//! anywhere in the object. A field whose type differs between variants is
//! read directly as the chosen variant's type once the discriminator has been
//! seen (Discord normally sends it first); one that comes before it is
//! buffered as raw JSON and parsed once the variant is known. For an unknown
//! variant, the parsed locals are encoded back so `raw` holds the whole object.

use std::collections::BTreeMap;

use proc_macro2::{Literal, TokenStream};
use quote::{format_ident, quote};
use serde_json::Value;

use crate::emit::{FieldDef, StructDef, docs, sentence};
use crate::naming;
use crate::openapi::{Schema, Spec};
use crate::overrides::Overrides;
use crate::types::{Location, RustType};

/// Every union in the generated schemas, by variant schema names.
pub type Unions = BTreeMap<Vec<String>, UnionInfo>;

/// Where a union lives and which fields use it.
#[derive(Clone, Debug)]
pub struct UnionInfo {
    /// The union's module and Rust name.
    pub location: Location,
    /// The `Schema.field` names that use it.
    pub users: Vec<String>,
}

/// The variant schema names of a union-typed property, if it is one: a
/// `oneOf`/`anyOf` (directly or as array items) of at least two references to
/// generated objects, plus an optional `null`.
pub fn union_members(schema: &Schema, objects: &BTreeMap<String, Location>) -> Option<Vec<String>> {
    let items = match schema {
        Schema::OneOf(items) | Schema::AnyOf(items) => items,
        Schema::Array(inner) => return union_members(inner, objects),
        _ => return None,
    };
    // A nullable array (`type: [array, null]`) reads as `anyOf: [array, null]`.
    let is_null = |s: &Schema| matches!(s, Schema::Primitive { types, .. } if types == &["null"]);
    if let [only] = items
        .iter()
        .filter(|s| !is_null(s))
        .collect::<Vec<_>>()
        .as_slice()
        && let Schema::Array(inner) = only
    {
        return union_members(inner, objects);
    }
    let mut members = Vec::new();
    for item in items {
        match item {
            Schema::Ref(name) if objects.contains_key(name) => members.push(name.clone()),
            Schema::Primitive { types, .. } if types == &["null"] => {}
            _ => return None,
        }
    }
    // Sorted, so the same set of variants is one union wherever it appears.
    members.sort();
    (members.len() > 1).then_some(members)
}

/// Finds every union used by a generated object or as a whole operation
/// response, and names it from `[union]` in the overrides (keyed by
/// `Schema.field` or operation ID).
///
/// # Errors
///
/// Fails when a union has no name in the overrides, or a name is used twice.
pub fn discover(
    spec: &Spec,
    locations: &BTreeMap<String, Location>,
    overrides: &Overrides,
) -> Result<Unions, String> {
    let objects: BTreeMap<String, Location> = locations
        .iter()
        .filter(|(name, _)| matches!(spec.schemas.get(*name), Some(Schema::Object { .. })))
        .map(|(name, location)| (name.clone(), location.clone()))
        .collect();
    let mut users: BTreeMap<Vec<String>, Vec<String>> = BTreeMap::new();
    for owner in objects.keys() {
        let Some(Schema::Object { properties, .. }) = spec.schemas.get(owner) else {
            continue;
        };
        for (field, schema) in properties {
            if let Some(members) = union_members(schema, &objects) {
                users
                    .entry(members)
                    .or_default()
                    .push(format!("{owner}.{field}"));
            }
        }
    }
    // Operations whose whole response is a union (`get_channel` returns one
    // of several channel shapes).
    for operation in &spec.operations {
        for response in &operation.responses {
            if let Some(members) = union_members(response, &objects) {
                let uses = users.entry(members).or_default();
                if !uses.contains(&operation.id) {
                    uses.push(operation.id.clone());
                }
            }
        }
    }

    let mut unions = Unions::new();
    let taken: Vec<&str> = locations.values().map(|l| l.name.as_str()).collect();
    for (members, fields) in users {
        let name = fields
            .iter()
            .find_map(|field| overrides.union.get(field))
            .ok_or_else(|| {
                format!(
                    "the union used by {} has no name; add it to [union] in overrides.toml",
                    fields[0]
                )
            })?;
        if taken.contains(&name.as_str())
            || unions
                .values()
                .any(|u: &UnionInfo| &u.location.name == name)
        {
            return Err(format!(
                "union name `{name}` is already used; pick another in [union]"
            ));
        }
        let module = match overrides.union_module.get(name) {
            Some(module) => module.clone(),
            None => objects[&members[0]].module.clone(),
        };
        let location = Location {
            module,
            name: name.clone(),
        };
        unions.insert(
            members,
            UnionInfo {
                location,
                users: fields,
            },
        );
    }
    Ok(unions)
}

/// One variant of a [`UnionDef`].
#[derive(Debug)]
pub struct UnionVariant {
    /// The Rust variant name.
    pub name: String,
    /// The variant's struct type.
    pub ty: RustType,
    /// The discriminator values that select this variant.
    pub values: Vec<Value>,
    /// The variant struct's fields.
    pub fields: Vec<FieldDef>,
    /// Whether a missing required field falls back to its default.
    pub tolerant: bool,
    /// The field without which the object parses as the union's `Unknown`.
    pub needs: Option<String>,
    /// Whether the variant holds its struct in a `Box`.
    pub boxed: bool,
}

/// A union, ready for emission.
#[derive(Debug)]
pub struct UnionDef {
    /// The Rust type name.
    pub name: String,
    /// The JSON key of the discriminator.
    pub discriminator: String,
    /// The discriminator's enum type.
    pub kind: RustType,
    /// The variants.
    pub variants: Vec<UnionVariant>,
    /// The type doc from `[schema_doc]` (keyed by the union's name), if any.
    pub description: Option<String>,
    /// Whether a list drops an element of this type that does not parse.
    pub droppable: bool,
}

/// Builds the definition of the union with variant schemas `members`.
///
/// `locations` holds every generated schema; `structs` the definitions of the
/// generated objects, by schema name.
///
/// # Errors
///
/// Fails when the variants share no discriminator field with disjoint values.
pub fn union_def(
    spec: &Spec,
    members: &[String],
    location: &Location,
    locations: &BTreeMap<String, Location>,
    structs: &BTreeMap<String, StructDef>,
    overrides: &Overrides,
) -> Result<UnionDef, String> {
    let union = &location.name;
    let (discriminator, enum_name) = discriminator(spec, members)
        .ok_or_else(|| format!("union `{union}`: its variants share no discriminator field"))?;
    let enum_location = locations.get(&enum_name).ok_or_else(|| {
        format!("union `{union}`: discriminator enum `{enum_name}` is not generated")
    })?;

    let mut variants = Vec::new();
    let mut seen = Vec::new();
    for member in members {
        let (Some(struct_location), Some(def)) = (locations.get(member), structs.get(member))
        else {
            return Err(format!(
                "union `{union}`: variant `{member}` is not generated"
            ));
        };
        let mut values = fixed_values(spec, member, &discriminator).unwrap_or_default();
        if let Some(extra) = overrides.extra_discriminator.get(member) {
            values.extend(extra.iter().cloned());
        }
        if values.iter().any(|v| seen.contains(v)) {
            return Err(format!(
                "union `{union}`: two variants share a discriminator value"
            ));
        }
        seen.extend(values.iter().cloned());
        let name = match values.as_slice() {
            [single] => enum_variant_name(spec, &enum_name, single, overrides)?,
            _ => None,
        }
        .unwrap_or_else(|| strip_shared_words(&struct_location.name, union));
        if name == "Unknown" || variants.iter().any(|v: &UnionVariant| v.name == name) {
            return Err(format!(
                "union `{union}`: variant name `{name}` is used twice"
            ));
        }
        let boxed = overrides
            .boxed_variant
            .iter()
            .any(|entry| *entry == format!("{union}.{name}"));
        variants.push(UnionVariant {
            boxed,
            ty: RustType::Named {
                module: struct_location.module.clone(),
                name: struct_location.name.clone(),
            },
            values,
            fields: def.fields.clone(),
            tolerant: def.tolerant,
            needs: overrides
                .unknown_without
                .get(&format!("{union}.{name}"))
                .cloned(),
            name,
        });
    }
    Ok(UnionDef {
        droppable: overrides.droppable.contains(union)
            || variants.iter().any(|variant| variant.tolerant),
        name: union.clone(),
        discriminator,
        kind: RustType::Named {
            module: enum_location.module.clone(),
            name: enum_location.name.clone(),
        },
        variants,
        description: overrides.schema_doc.get(union).cloned(),
    })
}

/// A variant name from its struct name, without the words it shares with the
/// union name at either end (`PartialExternalConnectionIntegration` in
/// `PartialIntegration` becomes `ExternalConnection`).
fn strip_shared_words(name: &str, union: &str) -> String {
    let split = |text: &str| -> Vec<String> {
        let mut words: Vec<String> = Vec::new();
        for c in text.chars() {
            match words.last_mut() {
                Some(word) if !c.is_ascii_uppercase() => word.push(c),
                _ => words.push(c.to_string()),
            }
        }
        words
    };
    let words = split(name);
    let union_words = split(union);
    let front = words
        .iter()
        .zip(&union_words)
        .take_while(|(a, b)| a == b)
        .count();
    let back = words
        .iter()
        .rev()
        .zip(union_words.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    if front + back >= words.len() {
        return name.to_owned();
    }
    words[front..words.len() - back].concat()
}

/// The field every variant pins to values of one shared enum.
fn discriminator(spec: &Spec, members: &[String]) -> Option<(String, String)> {
    let Some(Schema::Object { properties, .. }) = spec.schemas.get(&members[0]) else {
        return None;
    };
    properties.iter().find_map(|(field, schema)| {
        let enum_name = fixed_enum(schema)?;
        members[1..]
            .iter()
            .all(|member| {
                let Some(Schema::Object { properties, .. }) = spec.schemas.get(member) else {
                    return false;
                };
                properties.iter().any(|(f, s)| {
                    f == field && fixed_enum(s).as_deref() == Some(enum_name.as_str())
                })
            })
            .then(|| (field.clone(), enum_name))
    })
}

/// The enum a `Fixed` schema restricts, if it wraps a single reference.
pub(crate) fn fixed_enum(schema: &Schema) -> Option<String> {
    let Schema::Fixed { inner, .. } = schema else {
        return None;
    };
    match inner.as_ref() {
        Schema::AllOf(items) => match items.as_slice() {
            [Schema::Ref(name)] => Some(name.clone()),
            _ => None,
        },
        Schema::Ref(name) => Some(name.clone()),
        _ => None,
    }
}

fn fixed_values(spec: &Spec, member: &str, field: &str) -> Option<Vec<Value>> {
    let Some(Schema::Object { properties, .. }) = spec.schemas.get(member) else {
        return None;
    };
    properties.iter().find_map(|(f, s)| match s {
        Schema::Fixed { values, .. } if f == field => Some(values.clone()),
        _ => None,
    })
}

/// The Rust name of the enum variant with `value`, as the enum generator
/// names it.
pub(crate) fn enum_variant_name(
    spec: &Spec,
    enum_name: &str,
    value: &Value,
    overrides: &Overrides,
) -> Result<Option<String>, String> {
    let Some(Schema::Enum { variants, .. }) = spec.schemas.get(enum_name) else {
        return Ok(None);
    };
    let Some(title) = variants
        .iter()
        .find(|v| &v.value == value)
        .and_then(|v| v.name.clone())
    else {
        return Ok(None);
    };
    match overrides.variant.get(&format!("{enum_name}.{title}")) {
        Some(name) => Ok(Some(name.clone())),
        None => naming::variant_name(&title).map(Some),
    }
}

/// Emits a union enum with its `Serialize` impl and superset `Deserialize`.
///
/// # Errors
///
/// Fails when the union has more fields than the key index can address.
pub fn emit_union(
    def: &UnionDef,
    users: &[String],
    tolerant: &crate::emit::Tolerant,
) -> Result<TokenStream, String> {
    // The superset of fields: JSON key, then each variant's type for it.
    let mut keys: Vec<String> = Vec::new();
    let mut types: Vec<Vec<RustType>> = Vec::new();
    for variant in &def.variants {
        for field in &variant.fields {
            match keys.iter().position(|k| k == &field.json) {
                Some(index) => types[index].push(field.ty.clone()),
                None => {
                    keys.push(field.json.clone());
                    types.push(vec![field.ty.clone()]);
                }
            }
        }
    }
    if types.iter().flatten().any(|t| t == &RustType::Presence) {
        return Err(format!(
            "union `{}`: presence fields are not supported in unions yet",
            def.name
        ));
    }
    if keys.len() >= usize::from(u16::MAX) {
        return Err(format!("union `{}`: too many fields", def.name));
    }
    let local = |index: usize| format_ident!("field_{}", index);
    // For each field, the variants that have it grouped by its type there:
    // a field whose type differs gets one typed local per group, filled
    // when the discriminator came first.
    let mut groups: Vec<Vec<(RustType, Vec<u16>)>> = vec![Vec::new(); keys.len()];
    for (variant_index, variant) in def.variants.iter().enumerate() {
        let variant_index = u16::try_from(variant_index).map_err(|e| e.to_string())?;
        for field in &variant.fields {
            let key = keys
                .iter()
                .position(|k| k == &field.json)
                .unwrap_or_default();
            match groups[key].iter_mut().find(|(ty, _)| ty == &field.ty) {
                Some((_, members)) => members.push(variant_index),
                None => groups[key].push((field.ty.clone(), vec![variant_index])),
            }
        }
    }
    let typed_local = |key: usize, group: usize| format_ident!("field_{}_{}", key, group);
    // A field with one type in every variant is parsed directly; otherwise it
    // is buffered as raw JSON until the variant is known.
    let shared: Vec<Option<&RustType>> = types
        .iter()
        .map(|ts| ts.iter().all(|t| t == &ts[0]).then(|| &ts[0]))
        .collect();
    let discriminator_index = keys
        .iter()
        .position(|k| k == &def.discriminator)
        .ok_or_else(|| format!("union `{}`: discriminator missing", def.name))?;
    if shared[discriminator_index].is_none() {
        return Err(format!("union `{}`: discriminator types differ", def.name));
    }

    let name = format_ident!("{}", def.name);
    let kind_ty = def.kind.tokens();
    let discriminator = &def.discriminator;
    let mut decl_variants = Vec::new();
    let mut serialize_arms = Vec::new();
    let mut dispatch_arms = Vec::new();
    let mut build_arms = Vec::new();
    let mut guards = Vec::new();
    for (index, variant) in def.variants.iter().enumerate() {
        let index = u16::try_from(index).map_err(|e| e.to_string())?;
        let variant_name = format_ident!("{}", variant.name);
        let ty = variant.ty.tokens();
        let values = value_patterns(&variant.values)?;
        let shown: Vec<String> = variant.values.iter().map(Value::to_string).collect();
        let doc = format!(" `{discriminator}` {}.", shown.join(" or "));
        if variant.boxed {
            decl_variants.push(quote! { #[doc = #doc] #variant_name(Box<#ty>), });
        } else {
            decl_variants.push(quote! { #[doc = #doc] #variant_name(#ty), });
        }
        serialize_arms.push(quote! { Self::#variant_name(value) => value.serialize(serializer), });
        if !values.is_empty() {
            dispatch_arms.push(quote! { #( #values )|* => #index, });
        }
        let label = match &variant.ty {
            RustType::Named { name, .. } => name.clone(),
            _ => def.name.clone(),
        };
        let inits = variant.fields.iter().map(|field| -> Result<TokenStream, String> {
            let key = keys
                .iter()
                .position(|k| k == &field.json)
                .unwrap_or_default();
            let var = local(key);
            let rust = format_ident!("{}", field.rust);
            let json = &field.json;
            let missing = quote! { serde_core::de::Error::missing_field(#json) };
            let value = if key == discriminator_index {
                if field.optional {
                    quote! { Some(tag) }
                } else {
                    quote! { tag }
                }
            } else {
                let value = if shared[key].is_some() {
                    quote! { #var }
                } else {
                    let group = groups[key]
                        .iter()
                        .position(|(ty, _)| ty == &field.ty)
                        .unwrap_or_default();
                    let typed = typed_local(key, group);
                    // Buffered when it came before the discriminator.
                    let buffered = match crate::emit::tolerant_element(&field.ty, tolerant) {
                        Some(element) => quote! {
                            crate::de::from_raw_in::<crate::de::Tolerant<#element>, A::Error>(#var, cx)?
                                .map(|list| list.0)
                        },
                        None => {
                            let inner = field.ty.tokens();
                            quote! { crate::de::from_raw_in::<#inner, A::Error>(#var, cx)? }
                        }
                    };
                    quote! {
                        match #typed {
                            Some(value) => Some(value),
                            None => #buffered,
                        }
                    }
                };
                if field.optional {
                    value
                } else if let Some(value_if_missing) = &field.missing_value {
                    crate::emit::value_or(&value, value_if_missing)
                        .map_err(|error| format!("[missing_value] {}.{json}: {error}", def.name))?
                } else if variant.tolerant && field.ty.has_default() {
                    quote! { crate::de::or_default(#value, cx, #label, #json) }
                } else {
                    quote! { #value.ok_or_else(|| #missing)? }
                }
            };
            Ok(quote! { #rust: #value, })
        });
        let inits = inits.collect::<Result<Vec<_>, String>>()?;
        let built = quote! { #ty { #( #inits )* extra: crate::de::extra(other), } };
        let built = if variant.boxed {
            quote! { Box::new(#built) }
        } else {
            built
        };
        if let Some(json) = &variant.needs {
            let key = keys.iter().position(|key| key == json);
            let Some(key) = key.filter(|key| shared[*key].is_some()) else {
                return Err(format!(
                    "[unknown_without] `{}.{}`: `{json}` is no field of the union, or has another \
                     type in another variant",
                    def.name, variant.name
                ));
            };
            let var = local(key);
            guards.push(quote! { #index if #var.is_none() => u16::MAX, });
        }
        build_arms.push(quote! { #index => #name::#variant_name(#built), });
    }

    let mut locals = Vec::new();
    let mut lookups = Vec::new();
    let mut read_arms = Vec::new();
    let mut raw_pushes = Vec::new();
    for (index, key) in keys.iter().enumerate() {
        let var = local(index);
        let position = Literal::u16_suffixed(u16::try_from(index).map_err(|e| e.to_string())?);
        let ty = shared[index].map_or_else(|| quote! { crate::raw::RawValue }, RustType::tokens);
        locals.push(quote! { let mut #var: Option<#ty> = None; });
        lookups.push(quote! { #key => #position, });
        let read = if index == discriminator_index {
            // A second discriminator could switch the variant after fields
            // were read as the first one's types.
            let read = crate::emit::read_value(&types[index][0], true, tolerant);
            quote! {
                {
                    if variant.is_some() {
                        return Err(serde_core::de::Error::duplicate_field(#discriminator));
                    }
                    #var = #read;
                    variant = #var.as_ref().map(variant_of);
                }
            }
        } else if let Some(shared) = shared[index] {
            let read = crate::emit::read_value(shared, true, tolerant);
            quote! { #var = #read }
        } else {
            let mut arms = Vec::new();
            for (group, (group_ty, members)) in groups[index].iter().enumerate() {
                let typed = typed_local(index, group);
                let typed_ty = group_ty.tokens();
                locals.push(quote! { let mut #typed: Option<#typed_ty> = None; });
                let read = crate::emit::read_value(group_ty, true, tolerant);
                let members: Vec<Value> = members.iter().map(|m| Value::from(*m)).collect();
                let members = value_patterns(&members)?;
                arms.push(quote! { Some( #( #members )|* ) => #typed = #read, });
            }
            quote! {
                match variant {
                    #( #arms )*
                    // Not known yet, or a kind this version does not know.
                    None | Some(u16::MAX) => #var = map.next_value::<Option<#ty>>()?,
                    // A known variant without this field.
                    Some(_) => {
                        map.next_value::<serde_core::de::IgnoredAny>()?;
                    }
                }
            }
        };
        read_arms.push(quote! { crate::de::UnionKey::Field(#position) => #read, });
        if index != discriminator_index {
            raw_pushes.push(quote! {
                if let Some(value) = &#var {
                    entries.push((crate::str::Str::new(#key), crate::de::to_raw::<_, A::Error>(value)?));
                }
            });
            // A known variant that parses as `Unknown` has its fields in the
            // typed locals.
            if !guards.is_empty() && shared[index].is_none() {
                for group in 0..groups[index].len() {
                    let typed = typed_local(index, group);
                    raw_pushes.push(quote! {
                        if let Some(value) = &#typed {
                            entries.push((crate::str::Str::new(#key), crate::de::to_raw::<_, A::Error>(value)?));
                        }
                    });
                }
            }
        }
    }
    let kind_var = local(discriminator_index);
    let chosen = if guards.is_empty() {
        quote! { variant_of(&tag) }
    } else {
        quote! {
            match variant_of(&tag) {
                // A field the variant cannot be without is missing.
                #( #guards )*
                index => index,
            }
        }
    };
    let capacity = keys.len();
    let expecting = format!("a Discord {} object", def.name);
    let type_docs = docs(&union_doc(def, users));

    // The JSON keys any variant marks secret. The known variants hide them
    // in their own `Debug`; the `Unknown` variant's raw object must hide
    // the same keys, or logging an unrecognized shape would leak them.
    let mut secret_keys: Vec<&str> = def
        .variants
        .iter()
        .flat_map(|variant| &variant.fields)
        .filter(|field| field.secret)
        .map(|field| field.json.as_str())
        .collect();
    secret_keys.sort_unstable();
    secret_keys.dedup();
    let (derives, debug_impl) = if secret_keys.is_empty() {
        (quote! { #[derive(Clone, Debug, PartialEq)] }, quote! {})
    } else {
        let debug_arms = def.variants.iter().map(|variant| {
            let variant_name = format_ident!("{}", variant.name);
            let label = &variant.name;
            quote! { Self::#variant_name(value) => f.debug_tuple(#label).field(value).finish(), }
        });
        (
            quote! { #[derive(Clone, PartialEq)] },
            quote! {
                impl core::fmt::Debug for #name {
                    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                        match self {
                            #( #debug_arms )*
                            Self::Unknown { kind, raw } => f
                                .debug_struct("Unknown")
                                .field("kind", kind)
                                .field("raw", &crate::de::RedactedKeys(raw, &[ #( #secret_keys ),* ]))
                                .finish(),
                        }
                    }
                }
            },
        )
    };

    let union_label = &def.name;
    let named_impl = if def.droppable {
        quote! {
            impl crate::de::Named for #name {
                const NAME: &'static str = #union_label;
            }
        }
    } else {
        quote! {}
    };

    let decode_as_impl = crate::emit::decode_as(
        &name,
        quote! {
                fn field(key: &str) -> u16 {
                    match key {
                        #( #lookups )*
                        _ => crate::de::OTHER_FIELD,
                    }
                }

                /// The variant index for a discriminator value; `u16::MAX`
                /// for a value no variant has.
                fn variant_of(tag: &#kind_ty) -> u16 {
                    match tag.value() {
                        #( #dispatch_arms )*
                        _ => u16::MAX,
                    }
                }
        },
        quote! {
                    fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                        f.write_str(#expecting)
                    }

                    fn visit_map<A: serde_core::de::MapAccess<'de>>(self, mut map: A) -> Result<O, A::Error> {
                        let cx = self.0;
                        #( #locals )*
                        // The variant, once the discriminator has been read.
                        let mut variant: Option<u16> = None;
                        let mut other: Vec<(crate::str::Str, crate::raw::RawValue)> = Vec::new();
                        while let Some(key) = map.next_key_seed(crate::de::UnionKeySeed(field))? {
                            match key {
                                #( #read_arms )*
                                crate::de::UnionKey::Field(_) => {
                                    map.next_value::<serde_core::de::IgnoredAny>()?;
                                }
                                crate::de::UnionKey::Other(key) => other.push((key, map.next_value()?)),
                            }
                        }
                        let tag = #kind_var.ok_or_else(|| serde_core::de::Error::missing_field(#discriminator))?;
                        Ok(O::wrap(match #chosen {
                            #( #build_arms )*
                            _ => {
                                let mut entries = Vec::with_capacity(#capacity + other.len());
                                entries.push((crate::str::Str::new(#discriminator), crate::de::to_raw::<_, A::Error>(&tag)?));
                                #( #raw_pushes )*
                                entries.extend(other);
                                crate::de::unknown_variant(cx, #union_label);
                                #name::Unknown { kind: tag, raw: crate::raw::RawValue::Object(entries) }
                            }
                        }))
                    }
        },
    );

    Ok(quote! {
        #type_docs
        #derives
        #[non_exhaustive]
        // Variants hold their structs inline so matching needs no `Box`,
        // except the large ones of the unions that come in lists, boxed by the
        // generator's overrides; the remaining differences in variant size
        // are in unions received one at a time.
        #[allow(clippy::large_enum_variant)]
        pub enum #name {
            #( #decl_variants )*
            /// A shape this version of RDA does not know, or one not expected here.
            Unknown {
                /// The discriminator value.
                kind: #kind_ty,
                /// The whole object. Fields RDA could parse were encoded back, so
                /// key order may differ from what Discord sent.
                raw: crate::raw::RawValue,
            },
        }

        #debug_impl

        impl serde_core::Serialize for #name {
            fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                match self {
                    #( #serialize_arms )*
                    Self::Unknown { raw, .. } => raw.serialize(serializer),
                }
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

/// The type doc of a union: its `[schema_doc]` entry, or a generic line
/// naming the discriminator and the places that use the union, followed by
/// how unknown shapes are kept.
fn union_doc(def: &UnionDef, users: &[String]) -> String {
    let unknown = "Shapes this version of RDA does not know parse as [`Unknown`](Self::Unknown).";
    match &def.description {
        Some(text) => format!("{}\n\n{unknown}", sentence(text)),
        None => format!(
            "One of several object shapes, told apart by the `{}` field.\n\nUsed by {}. {unknown}",
            def.discriminator,
            users
                .iter()
                .map(|u| format!("`{u}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

/// The `match` patterns for a variant's discriminator values; runs of
/// consecutive integers become ranges (`10..=12`).
fn value_patterns(values: &[Value]) -> Result<Vec<TokenStream>, String> {
    let integers: Option<Vec<i64>> = values.iter().map(Value::as_i64).collect();
    let Some(mut integers) = integers else {
        return values.iter().map(value_literal).collect();
    };
    integers.sort_unstable();
    integers.dedup();
    let mut patterns = Vec::new();
    let mut index = 0;
    while index < integers.len() {
        let start = integers[index];
        let mut end = start;
        while index + 1 < integers.len() && integers[index + 1] == end + 1 {
            index += 1;
            end = integers[index];
        }
        let (first, last) = (Literal::i64_unsuffixed(start), Literal::i64_unsuffixed(end));
        patterns.push(if start == end {
            quote! { #first }
        } else {
            quote! { #first..=#last }
        });
        index += 1;
    }
    Ok(patterns)
}

/// A discriminator value as a `match` pattern.
fn value_literal(value: &Value) -> Result<TokenStream, String> {
    match value {
        Value::Number(n) => n
            .as_i64()
            .map(|n| {
                let literal = Literal::i64_unsuffixed(n);
                quote! { #literal }
            })
            .ok_or_else(|| format!("discriminator value {n} is not an integer")),
        Value::String(s) => Ok(quote! { #s }),
        other => Err(format!("unsupported discriminator value {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_words_are_stripped() {
        assert_eq!(
            strip_shared_words("PartialExternalConnectionIntegration", "PartialIntegration"),
            "ExternalConnection"
        );
        assert_eq!(
            strip_shared_words("ButtonComponent", "Other"),
            "ButtonComponent"
        );
        assert_eq!(
            strip_shared_words("Integration", "PartialIntegration"),
            "Integration"
        );
    }

    #[test]
    fn consecutive_values_become_ranges() {
        let patterns = value_patterns(&[json(12), json(10), json(11), json(15)]).unwrap();
        let text: Vec<String> = patterns.iter().map(ToString::to_string).collect();
        assert_eq!(text, ["10 ..= 12", "15"]);
        let strings = value_patterns(&[Value::String("a".to_owned())]).unwrap();
        assert_eq!(strings[0].to_string(), "\"a\"");
    }

    #[test]
    fn union_docs_come_from_schema_doc_or_are_generic() {
        let mut def = UnionDef {
            droppable: false,
            name: "Shape".to_owned(),
            discriminator: "type".to_owned(),
            kind: RustType::Named {
                module: "m".to_owned(),
                name: "ShapeType".to_owned(),
            },
            variants: Vec::new(),
            description: None,
        };
        let users = ["Owner.shape".to_owned()];
        let generic = union_doc(&def, &users);
        assert!(
            generic.starts_with("One of several object shapes, told apart by the `type` field."),
            "{generic}"
        );
        assert!(generic.contains("Used by `Owner.shape`."), "{generic}");
        def.description = Some("a circle or a square".to_owned());
        let own = union_doc(&def, &users);
        assert!(own.starts_with("A circle or a square.\n\n"), "{own}");
        assert!(
            own.ends_with("parse as [`Unknown`](Self::Unknown)."),
            "{own}"
        );
        assert!(!own.contains("Used by"), "{own}");
    }

    fn json(n: i64) -> Value {
        Value::from(n)
    }

    fn field(json: &str, ty: RustType) -> FieldDef {
        FieldDef {
            json: json.to_owned(),
            rust: json.to_owned(),
            ty,
            optional: false,
            description: None,
            zero_is_none: false,
            missing_value: None,
            secret: false,
        }
    }

    #[test]
    fn fields_whose_type_differs_are_read_directly_after_the_discriminator() {
        let kind = RustType::Named {
            module: "m".to_owned(),
            name: "ShapeType".to_owned(),
        };
        let variant = |name: &str, value: i64, items: RustType| UnionVariant {
            name: name.to_owned(),
            ty: RustType::Named {
                module: "m".to_owned(),
                name: name.to_owned(),
            },
            values: vec![json(value)],
            fields: vec![
                field("type", kind.clone()),
                field("items", RustType::Vec(Box::new(items))),
            ],
            tolerant: false,
            needs: None,
            boxed: false,
        };
        let def = UnionDef {
            droppable: false,
            name: "Shape".to_owned(),
            discriminator: "type".to_owned(),
            kind: kind.clone(),
            variants: vec![
                variant("Circle", 1, RustType::Int),
                variant("Square", 2, RustType::Str),
                variant("Ring", 3, RustType::Int),
            ],
            description: None,
        };
        let code = emit_union(&def, &[], &crate::emit::Tolerant::new())
            .unwrap()
            .to_string();
        // One typed local per distinct type of `items`, chosen by the
        // variant once `type` has been read; the raw local stays for keys
        // before it and for unknown kinds.
        assert!(
            code.contains("let mut field_1_0 : Option < Vec < i64 > >"),
            "{code}"
        );
        assert!(
            code.contains("let mut field_1_1 : Option < Vec < crate :: str :: Str > >"),
            "{code}"
        );
        assert!(
            code.contains("let mut field_1 : Option < crate :: raw :: RawValue >"),
            "{code}"
        );
        assert!(code.contains("Some (0 | 2) => field_1_0 ="), "{code}");
        assert!(code.contains("Some (1) => field_1_1 ="), "{code}");
        assert!(
            code.contains("None | Some (u16 :: MAX) => field_1 ="),
            "{code}"
        );
        assert!(code.contains("duplicate_field (\"type\")"), "{code}");
        assert!(code.contains("fn variant_of"), "{code}");
    }

    #[test]
    fn a_variant_without_a_field_it_needs_is_unknown() {
        let kind = RustType::Named {
            module: "m".to_owned(),
            name: "ShapeType".to_owned(),
        };
        let variant = |name: &str, value: i64, size: RustType| {
            let mut size = field("size", size);
            size.missing_value = Some("7".to_owned());
            UnionVariant {
                name: name.to_owned(),
                ty: RustType::Named {
                    module: "m".to_owned(),
                    name: name.to_owned(),
                },
                values: vec![json(value)],
                fields: vec![
                    field("type", kind.clone()),
                    field("owner", RustType::Str),
                    size,
                ],
                tolerant: false,
                needs: (value == 2).then(|| "owner".to_owned()),
                boxed: false,
            }
        };
        let def = |size: RustType| UnionDef {
            droppable: true,
            name: "Shape".to_owned(),
            discriminator: "type".to_owned(),
            kind: kind.clone(),
            variants: vec![
                variant("Circle", 1, RustType::Int),
                variant("Square", 2, size),
            ],
            description: None,
        };
        let emit = |def: &UnionDef| emit_union(def, &[], &crate::emit::Tolerant::new());
        let code = emit(&def(RustType::Int)).unwrap().to_string();
        assert!(
            code.contains("1u16 if field_1 . is_none () => u16 :: MAX"),
            "{code}"
        );
        assert!(!code.contains("0u16 if field_1"), "{code}");
        assert!(code.contains("field_2 . unwrap_or (7)"), "{code}");
        assert!(code.contains("de :: Named for Shape"), "{code}");
        // A field read as the variant's own type is in the raw object too.
        let code = emit(&def(RustType::Str)).unwrap().to_string();
        assert!(code.contains("if let Some (value) = & field_2_1"), "{code}");

        let mut wrong = def(RustType::Int);
        wrong.variants[1].needs = Some("color".to_owned());
        let error = emit(&wrong).unwrap_err();
        assert!(error.contains("`Shape.Square`: `color`"), "{error}");
    }

    #[test]
    fn union_members_need_two_object_refs() {
        let objects: BTreeMap<String, Location> = ["A", "B"]
            .into_iter()
            .map(|n| {
                (
                    n.to_owned(),
                    Location {
                        module: "m".to_owned(),
                        name: n.to_owned(),
                    },
                )
            })
            .collect();
        let reference = |n: &str| Schema::Ref(n.to_owned());
        let null = Schema::Primitive {
            types: vec!["null".to_owned()],
            format: None,
        };
        let union = Schema::OneOf(vec![reference("A"), null, reference("B")]);
        assert_eq!(
            union_members(&union, &objects),
            Some(vec!["A".to_owned(), "B".to_owned()])
        );
        assert_eq!(
            union_members(&Schema::Array(Box::new(union)), &objects).map(|m| m.len()),
            Some(2)
        );
        assert_eq!(
            union_members(&Schema::OneOf(vec![reference("A")]), &objects),
            None
        );
        assert_eq!(
            union_members(
                &Schema::OneOf(vec![reference("A"), reference("C")]),
                &objects
            ),
            None
        );
    }
}

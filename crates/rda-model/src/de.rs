//! Small deserialization helpers shared by the generated code.
//!
//! Generated `Deserialize` impls are thin shells around these, so the parsing
//! logic is compiled once instead of once per type.

use std::fmt;
use std::marker::PhantomData;

use serde_core::de::{Error, Visitor};

use crate::decode::{Context, Degradation};
use crate::raw::{RawObject, RawValue};
use crate::str::Str;

/// Reads an integer (any JSON number that fits in an `i64`).
pub(crate) fn int<'de, D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<i64, D::Error> {
    struct IntVisitor;

    impl Visitor<'_> for IntVisitor {
        type Value = i64;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("an integer")
        }

        fn visit_i64<E: Error>(self, value: i64) -> Result<i64, E> {
            Ok(value)
        }

        fn visit_u64<E: Error>(self, value: u64) -> Result<i64, E> {
            i64::try_from(value)
                .map_err(|_| E::custom(format_args!("integer {value} is too large")))
        }
    }

    deserializer.deserialize_i64(IntVisitor)
}

/// Reads a string and converts it with `convert`, without allocating for the
/// borrowed string.
pub(crate) fn string<'de, D, T>(deserializer: D, convert: fn(&str) -> T) -> Result<T, D::Error>
where
    D: serde_core::Deserializer<'de>,
{
    struct StrVisitor<T>(fn(&str) -> T, PhantomData<T>);

    impl<T> Visitor<'_> for StrVisitor<T> {
        type Value = T;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a string")
        }

        fn visit_str<E: Error>(self, value: &str) -> Result<T, E> {
            Ok((self.0)(value))
        }
    }

    deserializer.deserialize_str(StrVisitor(convert, PhantomData))
}

/// The index [`Key`] yields for a field the type does not know.
pub(crate) const OTHER_FIELD: u16 = u16::MAX;

/// Reads an object key and maps it to a field index with a type's own,
/// non-generic lookup function (`OTHER_FIELD` for unknown keys). With the
/// `retain-unknown` feature, an unknown key is remembered in the [`Extra`]
/// so its value can be kept.
pub(crate) struct Key<'a>(pub(crate) fn(&str) -> u16, pub(crate) &'a mut Extra);

impl<'de> serde_core::de::DeserializeSeed<'de> for Key<'_> {
    type Value = u16;

    fn deserialize<D: serde_core::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<u16, D::Error> {
        struct KeyVisitor<'a>(fn(&str) -> u16, &'a mut Extra);

        impl Visitor<'_> for KeyVisitor<'_> {
            type Value = u16;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object key")
            }

            fn visit_str<E: Error>(self, value: &str) -> Result<u16, E> {
                let index = (self.0)(value);
                if index == OTHER_FIELD {
                    self.1.remember(value);
                }
                Ok(index)
            }

            fn visit_bytes<E: Error>(self, value: &[u8]) -> Result<u16, E> {
                match std::str::from_utf8(value) {
                    Ok(value) => self.visit_str(value),
                    Err(_) => Ok(OTHER_FIELD),
                }
            }
        }

        deserializer.deserialize_identifier(KeyVisitor(self.0, self.1))
    }
}

/// Collects a struct's unknown keys for its `extra` field.
///
/// Without the `retain-unknown` feature this is empty and every unknown value
/// is skipped, so the default build pays nothing for it.
#[derive(Default)]
pub(crate) struct Extra {
    #[cfg(feature = "retain-unknown")]
    key: Option<Str>,
    #[cfg(feature = "retain-unknown")]
    entries: Vec<(Str, RawValue)>,
}

impl Extra {
    /// Notes the unknown key whose value comes next.
    fn remember(&mut self, key: &str) {
        #[cfg(feature = "retain-unknown")]
        {
            self.key = Some(Str::new(key));
        }
        #[cfg(not(feature = "retain-unknown"))]
        let _ = (self, key);
    }

    /// Reads the value of an unknown key: kept with the `retain-unknown`
    /// feature, skipped otherwise.
    pub(crate) fn value<'de, A: serde_core::de::MapAccess<'de>>(
        &mut self,
        map: &mut A,
    ) -> Result<(), A::Error> {
        #[cfg(feature = "retain-unknown")]
        if let Some(key) = self.key.take() {
            self.entries.push((key, map.next_value()?));
            return Ok(());
        }
        map.next_value::<serde_core::de::IgnoredAny>()?;
        Ok(())
    }

    /// The value of the `extra` field.
    pub(crate) fn finish(self) -> Option<Box<RawObject>> {
        #[cfg(feature = "retain-unknown")]
        if !self.entries.is_empty() {
            return Some(Box::new(RawObject::from(self.entries)));
        }
        None
    }
}

/// The `extra` field of a union variant, from the keys no variant knows.
/// They are always collected, for the raw object of an unknown variant; a
/// known variant keeps them only with the `retain-unknown` feature.
pub(crate) fn extra(other: Vec<(Str, RawValue)>) -> Option<Box<RawObject>> {
    #[cfg(feature = "retain-unknown")]
    if !other.is_empty() {
        return Some(Box::new(RawObject::from(other)));
    }
    drop(other);
    None
}

/// An object key as a union's superset visitor sees it: a known field index,
/// or the key itself, kept for the raw object of an unknown variant.
pub(crate) enum UnionKey {
    /// A field of some variant.
    Field(u16),
    /// A key no variant knows.
    Other(Str),
}

/// Reads an object key for a union visitor (see [`UnionKey`]).
pub(crate) struct UnionKeySeed(pub(crate) fn(&str) -> u16);

impl<'de> serde_core::de::DeserializeSeed<'de> for UnionKeySeed {
    type Value = UnionKey;

    fn deserialize<D: serde_core::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<UnionKey, D::Error> {
        struct KeyVisitor(fn(&str) -> u16);

        impl Visitor<'_> for KeyVisitor {
            type Value = UnionKey;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object key")
            }

            fn visit_str<E: Error>(self, value: &str) -> Result<UnionKey, E> {
                Ok(match (self.0)(value) {
                    OTHER_FIELD => UnionKey::Other(Str::new(value)),
                    index => UnionKey::Field(index),
                })
            }
        }

        deserializer.deserialize_identifier(KeyVisitor(self.0))
    }
}

/// Encodes a parsed union field back to raw JSON for an unknown variant.
pub(crate) fn to_raw<T: serde_core::Serialize, E: Error>(value: &T) -> Result<RawValue, E> {
    crate::raw::to_raw(value).map_err(E::custom)
}

/// An optional ID where Discord sometimes sends `"0"` for "none" (for
/// example a forum tag without a custom emoji). Zero, `null` and absence all
/// read as `None`.
pub(crate) struct ZeroableId<M>(pub(crate) Option<crate::id::Id<M>>);

impl<'de, M> serde_core::Deserialize<'de> for ZeroableId<M> {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ZeroableVisitor<M>(PhantomData<fn() -> M>);

        impl<'de, M> Visitor<'de> for ZeroableVisitor<M> {
            type Value = ZeroableId<M>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a snowflake ID, \"0\" or null")
            }

            fn visit_u64<E: Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(ZeroableId(crate::id::Id::new(value)))
            }

            fn visit_i64<E: Error>(self, value: i64) -> Result<Self::Value, E> {
                u64::try_from(value)
                    .map_err(|_| E::custom(format_args!("snowflake {value} is negative")))
                    .and_then(|value| self.visit_u64(value))
            }

            fn visit_str<E: Error>(self, value: &str) -> Result<Self::Value, E> {
                value
                    .parse::<u64>()
                    .map_err(|_| E::custom(format_args!("`{value}` is not a snowflake")))
                    .and_then(|value| self.visit_u64(value))
            }

            fn visit_unit<E: Error>(self) -> Result<Self::Value, E> {
                Ok(ZeroableId(None))
            }

            fn visit_none<E: Error>(self) -> Result<Self::Value, E> {
                Ok(ZeroableId(None))
            }

            fn visit_some<D: serde_core::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                deserializer.deserialize_any(self)
            }
        }

        deserializer.deserialize_any(ZeroableVisitor(PhantomData))
    }
}

/// Stands in for a credential in generated `Debug` output: prints
/// `<redacted>`, so a logged object shows that the value is set but not the
/// value itself.
pub(crate) struct Redacted;

impl core::fmt::Debug for Redacted {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Prints a raw JSON value with the values of the listed top-level keys
/// replaced by [`Redacted`], for the `Debug` output of a generated union's
/// `Unknown` variant whose known variants hold credentials. A value that is
/// not an object is printed as it is.
pub(crate) struct RedactedKeys<'a>(pub &'a RawValue, pub &'static [&'static str]);

impl core::fmt::Debug for RedactedKeys<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let RawValue::Object(entries) = self.0 else {
            return core::fmt::Debug::fmt(self.0, f);
        };
        let mut map = f.debug_map();
        for (key, value) in entries {
            if self.1.contains(&key.as_str()) {
                map.entry(key, &Redacted);
            } else {
                map.entry(key, value);
            }
        }
        map.finish()
    }
}

/// Parsing with a [`Context`] that collects what the parse tolerated.
///
/// Generated types implement it with their real parser (their `Deserialize`
/// impl calls it with a context nobody reads); everything else delegates to
/// `Deserialize` and reports nothing.
pub(crate) trait Decode<'de>: Sized {
    /// Parses a value, noting degradations in `cx`.
    fn decode<D: serde_core::Deserializer<'de>>(
        deserializer: D,
        cx: &mut Context,
    ) -> Result<Self, D::Error>;

    /// Parses a value into a box, noting degradations in `cx`.
    ///
    /// The default boxes what [`decode`](Self::decode) returns. Generated
    /// structs and unions override it to box the value where their
    /// visitor builds it: a large payload (a message is several kilobytes)
    /// is then copied into the heap once, and only the pointer travels
    /// back through the deserializer, the seeds and the `Result`s of every
    /// layer of the parse, each of which would otherwise move the whole
    /// value again.
    fn decode_boxed<D: serde_core::Deserializer<'de>>(
        deserializer: D,
        cx: &mut Context,
    ) -> Result<Box<Self>, D::Error> {
        Self::decode(deserializer, cx).map(Box::new)
    }
}

/// How a generated visitor hands over the value it built: as it is, or
/// boxed (see [`Decode::decode_boxed`]). The visitor is generic over this,
/// so the boxed variant is only compiled for the types that are parsed
/// into a box.
pub(crate) trait Wrap<T> {
    /// Wraps the value the visitor built.
    fn wrap(value: T) -> Self;
}

impl<T> Wrap<T> for T {
    #[inline(always)]
    fn wrap(value: T) -> T {
        value
    }
}

impl<T> Wrap<T> for Box<T> {
    #[inline(always)]
    fn wrap(value: T) -> Box<T> {
        Box::new(value)
    }
}

/// A type whose lists are tolerant: in a salvaging parse, an element that
/// does not parse is dropped and counted under [`NAME`](Self::NAME).
pub(crate) trait Named {
    /// The Rust name of the type, for its degradation counts.
    const NAME: &'static str;
}

/// The seed that parses a `T` through [`Decode`] with a context.
pub(crate) struct In<'c, T>(&'c mut Context, PhantomData<fn() -> T>);

impl<'c, T> In<'c, T> {
    pub(crate) fn new(cx: &'c mut Context) -> Self {
        Self(cx, PhantomData)
    }
}

impl<'de, T: Decode<'de>> serde_core::de::DeserializeSeed<'de> for In<'_, T> {
    type Value = T;

    fn deserialize<D: serde_core::Deserializer<'de>>(self, deserializer: D) -> Result<T, D::Error> {
        T::decode(deserializer, self.0)
    }
}

/// Reads the next map value through [`Decode`]; the shorthand generated
/// parsers use for every field.
pub(crate) fn next<'de, T: Decode<'de>, A: serde_core::de::MapAccess<'de>>(
    map: &mut A,
    cx: &mut Context,
) -> Result<T, A::Error> {
    map.next_value_seed(In::<T>::new(cx))
}

/// Types without generated parts: parsed by their `Deserialize` impl.
macro_rules! plain {
    ($($ty:ty),* $(,)?) => {$(
        impl<'de> crate::de::Decode<'de> for $ty {
            fn decode<D: serde_core::Deserializer<'de>>(
                deserializer: D,
                _: &mut crate::decode::Context,
            ) -> Result<Self, D::Error> {
                <$ty as serde_core::Deserialize<'de>>::deserialize(deserializer)
            }
        }
    )*};
}

// Hand-written types of higher modules call `plain!` where they are
// defined.
pub(crate) use plain;

/// `Deserialize` for hand-written types whose real parser is their
/// [`Decode`] impl, the way the generated types do it: the parse runs with
/// a context nobody reads, so a plain serde parse behaves exactly like a
/// reported one and the parser is compiled once. Attributes before a type
/// (its docs) go on its impl.
macro_rules! deserialize_via_decode {
    ($($(#[$meta:meta])* $ty:ty),* $(,)?) => {$(
        $(#[$meta])*
        impl<'de> serde_core::Deserialize<'de> for $ty {
            fn deserialize<D: serde_core::Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Self, D::Error> {
                <$ty as crate::de::Decode<'de>>::decode(
                    deserializer,
                    &mut crate::decode::Context::default(),
                )
            }
        }
    )*};
}

pub(crate) use deserialize_via_decode;

/// `FromJson` for hand-written types that implement [`Decode`], like the
/// generated impls: [`from_json`](crate::json::FromJson::from_json) through
/// [`json::decode`](crate::json::decode) and
/// [`from_json_reported`](crate::json::FromJson::from_json_reported)
/// through [`json::decode_reported`](crate::json::decode_reported), so the
/// type's degradations reach the caller's report. `target` names the type
/// in parse errors.
macro_rules! from_json {
    ($($ty:ty => $target:literal),* $(,)?) => {$(
        impl crate::json::FromJson for $ty {
            fn from_json(json: &mut [u8]) -> Result<Self, crate::json::JsonError> {
                crate::json::decode::<$ty>(json, $target)
            }

            fn from_json_reported(
                json: &[u8],
                report: &mut crate::decode::DecodeReport,
            ) -> Result<Self, crate::json::JsonError> {
                crate::json::decode_reported::<$ty>(json, $target, report)
            }
        }
    )*};
}

pub(crate) use from_json;

/// [`Decode`] for hand-written enums and unions with an `Unknown` variant:
/// parsed by their `Deserialize` impl, and an `Unknown` value is counted as
/// a [`Degradation::UnknownValue`] (enums) or
/// [`Degradation::UnknownVariant`] (unions, for object shapes) under the
/// type's name.
macro_rules! plain_or_unknown {
    ($($ty:ident => $degradation:ident),* $(,)?) => {$(
        impl<'de> crate::de::Decode<'de> for $ty {
            fn decode<D: serde_core::Deserializer<'de>>(
                deserializer: D,
                cx: &mut crate::decode::Context,
            ) -> Result<Self, D::Error> {
                let value = <Self as serde_core::Deserialize<'de>>::deserialize(deserializer)?;
                if let Self::Unknown(..) = &value {
                    cx.note(crate::decode::Degradation::$degradation {
                        type_name: stringify!($ty),
                    });
                }
                Ok(value)
            }
        }
    )*};
}

pub(crate) use plain_or_unknown;

plain!(
    bool,
    i64,
    u32,
    u64,
    f64,
    Str,
    RawValue,
    crate::image_hash::ImageHash,
    crate::permissions::Permissions,
    crate::timestamp::Timestamp,
);

impl<'de, M> Decode<'de> for crate::id::Id<M> {
    fn decode<D: serde_core::Deserializer<'de>>(
        deserializer: D,
        _: &mut Context,
    ) -> Result<Self, D::Error> {
        serde_core::Deserialize::deserialize(deserializer)
    }
}

impl<'de, T: Decode<'de>> Decode<'de> for Box<T> {
    fn decode<D: serde_core::Deserializer<'de>>(
        deserializer: D,
        cx: &mut Context,
    ) -> Result<Self, D::Error> {
        T::decode_boxed(deserializer, cx)
    }
}

impl<'de, T: Decode<'de>> Decode<'de> for Option<T> {
    fn decode<D: serde_core::Deserializer<'de>>(
        deserializer: D,
        cx: &mut Context,
    ) -> Result<Self, D::Error> {
        struct OptionVisitor<'c, T>(&'c mut Context, PhantomData<fn() -> T>);

        impl<'de, T: Decode<'de>> Visitor<'de> for OptionVisitor<'_, T> {
            type Value = Option<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a value or null")
            }

            fn visit_none<E: Error>(self) -> Result<Option<T>, E> {
                Ok(None)
            }

            fn visit_unit<E: Error>(self) -> Result<Option<T>, E> {
                Ok(None)
            }

            fn visit_some<D: serde_core::Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Option<T>, D::Error> {
                T::decode(deserializer, self.0).map(Some)
            }
        }

        deserializer.deserialize_option(OptionVisitor(cx, PhantomData))
    }
}

/// The capacity to reserve for a list: the backend's hint, capped so a
/// hostile hint cannot reserve much memory up front.
fn capacity<T>(hint: Option<usize>) -> usize {
    const MAX_PREALLOCATED_BYTES: usize = 64 * 1024;
    let cap = MAX_PREALLOCATED_BYTES / std::mem::size_of::<T>().max(1);
    hint.unwrap_or(0).min(cap)
}

/// How many elements of a list without a size hint [`collect`] keeps on
/// the stack before it allocates.
const BUFFERED_ELEMENTS: usize = 8;

/// The largest element, in bytes, [`collect`] buffers on the stack; larger
/// ones would make the parser's stack frames large.
const MAX_BUFFERED_ELEMENT_BYTES: usize = 128;

/// Collects the elements `next` yields into a `Vec`, reserving the
/// backend's size `hint` when it gives one.
///
/// `serde_json` gives no hint, and a `Vec` grown one element at a time
/// allocates at 4, 8 and 16 elements (room for 4 even for a single
/// element). Small elements are therefore first buffered on the stack: a
/// list of up to [`BUFFERED_ELEMENTS`] gets one allocation of exactly its
/// length (none when it is empty), a longer one continues in a `Vec` with
/// room for twice as many. Of larger elements only the first is held
/// back, so the most common lists of them, with one element, take room
/// for one.
///
/// # Errors
///
/// The first error of `next`.
pub(crate) fn collect<T, E>(
    hint: Option<usize>,
    mut next: impl FnMut() -> Result<Option<T>, E>,
) -> Result<Vec<T>, E> {
    if hint.is_none() {
        return if std::mem::size_of::<T>() <= MAX_BUFFERED_ELEMENT_BYTES {
            collect_buffered(next)
        } else {
            collect_after_first(next)
        };
    }
    let mut items = Vec::with_capacity(capacity::<T>(hint));
    while let Some(item) = next()? {
        items.push(item);
    }
    Ok(items)
}

/// The first `count` buffered elements, in a `Vec` of exactly that
/// capacity.
fn exactly<T>(count: usize, buffer: [Option<T>; BUFFERED_ELEMENTS]) -> Vec<T> {
    let mut items = Vec::with_capacity(count);
    items.extend(buffer.into_iter().flatten());
    items
}

/// [`collect`] for large elements without a size hint.
#[inline(never)]
fn collect_after_first<T, E>(mut next: impl FnMut() -> Result<Option<T>, E>) -> Result<Vec<T>, E> {
    let Some(first) = next()? else {
        return Ok(Vec::new());
    };
    let Some(second) = next()? else {
        return Ok(vec![first]);
    };
    let mut items = Vec::with_capacity(4);
    items.push(first);
    items.push(second);
    while let Some(item) = next()? {
        items.push(item);
    }
    Ok(items)
}

/// The largest element, in bytes, a list passes by value from the parser.
const MAX_ELEMENT_BYTES_ON_STACK: usize = 4096;

/// Reads a list of very large elements, such as messages (11 KiB each).
///
/// Every function between the list and its element would return the
/// element by value, and without optimizations each keeps several copies in
/// its frame while the element is parsed: a list of messages took half of
/// the 1 MiB stack a Windows program's main thread has. Each element is
/// therefore built in a box and moved into the list once it is complete.
/// The extra allocation is small next to parsing such an element.
#[inline(never)]
fn collect_boxed<'de, T: Decode<'de>, A: serde_core::de::SeqAccess<'de>>(
    mut seq: A,
    cx: &mut Context,
) -> Result<Vec<T>, A::Error> {
    let mut items = Vec::new();
    while let Some(item) = seq.next_element_seed(In::<Box<T>>::new(cx))? {
        push_boxed(&mut items, item);
    }
    Ok(items)
}

/// Moves the element out of its box. Not inlined, so the copy on the stack
/// is gone before the next element is parsed.
#[inline(never)]
#[expect(
    clippy::boxed_local,
    reason = "the caller must not hold the element by value"
)]
fn push_boxed<T>(items: &mut Vec<T>, item: Box<T>) {
    // Like `collect`: room for one element, then for four.
    match items.len() {
        0 => items.reserve_exact(1),
        1 => items.reserve_exact(3),
        _ => {}
    }
    items.push(*item);
}

/// [`collect`] for small elements without a size hint. Not inlined, so
/// only lists that use it pay for the buffer on the stack.
#[inline(never)]
fn collect_buffered<T, E>(mut next: impl FnMut() -> Result<Option<T>, E>) -> Result<Vec<T>, E> {
    let mut buffer: [Option<T>; BUFFERED_ELEMENTS] = std::array::from_fn(|_| None);
    for (count, slot) in buffer.iter_mut().enumerate() {
        match next()? {
            Some(item) => *slot = Some(item),
            None => return Ok(exactly(count, buffer)),
        }
    }
    let Some(more) = next()? else {
        return Ok(exactly(BUFFERED_ELEMENTS, buffer));
    };
    let mut items = Vec::with_capacity(2 * BUFFERED_ELEMENTS);
    items.extend(buffer.into_iter().flatten());
    items.push(more);
    while let Some(item) = next()? {
        items.push(item);
    }
    Ok(items)
}

impl<'de, T: Decode<'de>> Decode<'de> for Vec<T> {
    fn decode<D: serde_core::Deserializer<'de>>(
        deserializer: D,
        cx: &mut Context,
    ) -> Result<Self, D::Error> {
        struct VecVisitor<'c, T>(&'c mut Context, PhantomData<fn() -> T>);

        impl<'de, T: Decode<'de>> Visitor<'de> for VecVisitor<'_, T> {
            type Value = Vec<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list")
            }

            fn visit_seq<A: serde_core::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Vec<T>, A::Error> {
                let cx = self.0;
                if std::mem::size_of::<T>() > MAX_ELEMENT_BYTES_ON_STACK {
                    collect_boxed(seq, cx)
                } else {
                    collect(seq.size_hint(), || seq.next_element_seed(In::<T>::new(cx)))
                }
            }
        }

        deserializer.deserialize_seq(VecVisitor(cx, PhantomData))
    }
}

impl<'de, K: serde_core::Deserialize<'de> + Ord, T: Decode<'de>> Decode<'de>
    for std::collections::BTreeMap<K, T>
{
    fn decode<D: serde_core::Deserializer<'de>>(
        deserializer: D,
        cx: &mut Context,
    ) -> Result<Self, D::Error> {
        struct MapVisitor<'c, K, T>(&'c mut Context, PhantomData<fn() -> (K, T)>);

        impl<'de, K: serde_core::Deserialize<'de> + Ord, T: Decode<'de>> Visitor<'de>
            for MapVisitor<'_, K, T>
        {
            type Value = std::collections::BTreeMap<K, T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: serde_core::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut entries = std::collections::BTreeMap::new();
                while let Some(key) = map.next_key::<K>()? {
                    let value = map.next_value_seed(In::<T>::new(self.0))?;
                    entries.insert(key, value);
                }
                Ok(entries)
            }
        }

        deserializer.deserialize_map(MapVisitor(cx, PhantomData))
    }
}

/// A list whose elements are dropped, not fatal, when they do not parse.
///
/// A strict parse reads it like any list. In a salvaging parse (the second
/// attempt after a strict one failed, see [`Context`]) each element is
/// buffered as a [`RawValue`] and parsed again from its JSON text; one
/// that fails is left out and counted as [`Degradation::DroppedElement`],
/// so one bad channel or member costs that element instead of the whole
/// payload.
pub(crate) struct Tolerant<T>(pub(crate) Vec<T>);

impl<'de, T> Decode<'de> for Tolerant<T>
where
    T: for<'a> Decode<'a> + Named,
{
    fn decode<D: serde_core::Deserializer<'de>>(
        deserializer: D,
        cx: &mut Context,
    ) -> Result<Self, D::Error> {
        if !cx.salvage() {
            return Vec::<T>::decode(deserializer, cx).map(Tolerant);
        }

        struct SalvageVisitor<'c, T>(&'c mut Context, PhantomData<fn() -> T>);

        impl<'de, T: for<'a> Decode<'a> + Named> Visitor<'de> for SalvageVisitor<'_, T> {
            type Value = Tolerant<T>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a list")
            }

            fn visit_seq<A: serde_core::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Tolerant<T>, A::Error> {
                let mut items = Vec::with_capacity(capacity::<T>(seq.size_hint()));
                while let Some(raw) = seq.next_element::<RawValue>()? {
                    // A nested context, so an element that fails halfway
                    // leaves no counts behind but its drop.
                    let mut inner = Context::new(true);
                    match crate::json::reparse::<T>(&raw, &mut inner) {
                        Ok(item) => {
                            self.0.absorb(inner);
                            items.push(item);
                        }
                        Err(_) => self
                            .0
                            .note(Degradation::DroppedElement { type_name: T::NAME }),
                    }
                }
                Ok(Tolerant(items))
            }
        }

        deserializer.deserialize_seq(SalvageVisitor(cx, PhantomData))
    }
}

/// The value of a field a tolerant type expects: the parsed value, or the
/// default when the field did not arrive (counted as
/// [`Degradation::MissingField`]).
pub(crate) fn or_default<T: Default>(
    value: Option<T>,
    cx: &mut Context,
    type_name: &'static str,
    field: &'static str,
) -> T {
    value.unwrap_or_else(|| {
        cx.note(Degradation::MissingField { type_name, field });
        T::default()
    })
}

/// Counts an enum value this version of RDA does not know.
pub(crate) fn unknown_value(cx: &mut Context, type_name: &'static str) {
    cx.note(Degradation::UnknownValue { type_name });
}

/// Counts a union shape this version of RDA does not know.
pub(crate) fn unknown_variant(cx: &mut Context, type_name: &'static str) {
    cx.note(Degradation::UnknownVariant { type_name });
}

/// Parses a union field that was buffered as raw JSON because its type
/// differs between variants, noting degradations in `cx`. `None` stays
/// `None`.
pub(crate) fn from_raw_in<T, E>(raw: Option<RawValue>, cx: &mut Context) -> Result<Option<T>, E>
where
    T: for<'a> Decode<'a>,
    E: Error,
{
    raw.map(|raw| T::decode(raw, cx))
        .transpose()
        .map_err(E::custom)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Collects `count` elements of `T` built by `make` without a size
    /// hint, failing at element `fail_at` when given.
    fn collected<T>(
        count: usize,
        fail_at: Option<usize>,
        make: impl Fn(usize) -> T,
    ) -> Result<Vec<T>, usize> {
        let mut index = 0;
        collect(None, || {
            let current = index;
            index += 1;
            if fail_at == Some(current) {
                return Err(current);
            }
            Ok((current < count).then(|| make(current)))
        })
    }

    #[test]
    fn lists_without_a_hint_are_collected_in_order_and_sized_to_fit() {
        for count in [0, 1, 2, 7, 8, 9, 16, 17, 40] {
            let small = collected(count, None, |index| index as u64).unwrap();
            assert_eq!(small, (0..count as u64).collect::<Vec<_>>());
            if count <= BUFFERED_ELEMENTS {
                assert_eq!(small.capacity(), count, "{count}");
            }
            let large = collected(count, None, |index| [index as u8; 200]).unwrap();
            assert_eq!(large.len(), count);
            assert!(
                large
                    .iter()
                    .enumerate()
                    .all(|(index, item)| item[0] == index as u8)
            );
            if count <= 1 {
                assert_eq!(large.capacity(), count, "{count}");
            }
        }
    }

    #[test]
    fn collecting_stops_at_the_first_error() {
        for fail_at in [0, 1, 5, 8, 9, 20] {
            assert_eq!(collected(30, Some(fail_at), |index| index), Err(fail_at));
            assert_eq!(collected(30, Some(fail_at), |_| [0_u8; 200]), Err(fail_at));
        }
    }

    #[test]
    fn hinted_lists_reserve_the_capped_hint() {
        let mut left = 3;
        let items = collect::<u8, ()>(Some(3), || {
            left -= 1;
            Ok((left >= 0).then_some(1))
        })
        .unwrap();
        assert_eq!(items, [1, 1, 1]);
        assert_eq!(capacity::<u8>(Some(usize::MAX)), 64 * 1024);
    }
}

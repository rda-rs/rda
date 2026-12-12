//! Small deserialization helpers shared by the generated code.
//!
//! Generated `Deserialize` impls are thin shells around these, so the parsing
//! logic is compiled once instead of once per type.

use std::fmt;
use std::marker::PhantomData;

use serde_core::de::{Error, Visitor};

use crate::raw::RawValue;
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
/// non-generic lookup function (`OTHER_FIELD` for unknown keys).
pub(crate) struct Key(pub(crate) fn(&str) -> u16);

impl<'de> serde_core::de::DeserializeSeed<'de> for Key {
    type Value = u16;

    fn deserialize<D: serde_core::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<u16, D::Error> {
        struct KeyVisitor(fn(&str) -> u16);

        impl Visitor<'_> for KeyVisitor {
            type Value = u16;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object key")
            }

            fn visit_str<E: Error>(self, value: &str) -> Result<u16, E> {
                Ok((self.0)(value))
            }

            fn visit_bytes<E: Error>(self, value: &[u8]) -> Result<u16, E> {
                Ok(std::str::from_utf8(value).map_or(OTHER_FIELD, self.0))
            }
        }

        deserializer.deserialize_identifier(KeyVisitor(self.0))
    }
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

/// Parses a union field that was buffered as raw JSON because its type
/// differs between variants. `None` stays `None`.
pub(crate) fn from_raw<T, E>(raw: Option<RawValue>) -> Result<Option<T>, E>
where
    T: serde_core::de::DeserializeOwned,
    E: Error,
{
    raw.map(T::deserialize).transpose().map_err(E::custom)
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

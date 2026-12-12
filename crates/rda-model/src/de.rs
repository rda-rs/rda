//! Small deserialization helpers shared by the generated code.
//!
//! Generated `Deserialize` impls are thin shells around these, so the parsing
//! logic is compiled once instead of once per type.

use std::fmt;
use std::marker::PhantomData;

use serde_core::de::{Error, Visitor};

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

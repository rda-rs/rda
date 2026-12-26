//! Reading typed values out of a [`RawValue`].
//!
//! `RawValue` implements serde's `Deserializer`, so any model type can be parsed
//! from it. The model uses this for union fields whose type depends on a
//! discriminator that may arrive after them.

use serde_core::de::{self, DeserializeSeed, IntoDeserializer, MapAccess, SeqAccess, Visitor};

use super::{RawError, RawValue};
use crate::str::Str;

impl<'de> de::Deserializer<'de> for RawValue {
    type Error = RawError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RawError> {
        match self {
            Self::Null => visitor.visit_unit(),
            Self::Bool(value) => visitor.visit_bool(value),
            Self::Int(value) => visitor.visit_i64(value),
            Self::UInt(value) => visitor.visit_u64(value),
            Self::Float(value) => visitor.visit_f64(value),
            // A heap-allocated string is handed over, so a visitor that
            // keeps it (such as `Str`'s) takes the buffer instead of
            // copying it.
            Self::String(value) if value.is_heap_allocated() => {
                visitor.visit_string(value.into_string())
            }
            Self::String(value) => visitor.visit_str(&value),
            Self::Array(items) => {
                let mut access = Seq(items.into_iter());
                let value = visitor.visit_seq(&mut access)?;
                match access.0.len() {
                    0 => Ok(value),
                    _ => Err(de::Error::custom(
                        "an array has more elements than expected",
                    )),
                }
            }
            Self::Object(entries) => visitor.visit_map(Map {
                entries: entries.into_iter(),
                value: None,
            }),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RawError> {
        match self {
            Self::Null => visitor.visit_none(),
            other => visitor.visit_some(other),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, RawError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, RawError> {
        match self {
            Self::String(value) => visitor.visit_enum(value.as_str().into_deserializer()),
            _ => Err(de::Error::custom("expected a string for an enum")),
        }
    }

    serde_core::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
        unit unit_struct seq tuple tuple_struct map struct identifier ignored_any
    }
}

impl IntoDeserializer<'_, RawError> for RawValue {
    type Deserializer = Self;

    fn into_deserializer(self) -> Self {
        self
    }
}

struct Seq(std::vec::IntoIter<RawValue>);

impl<'de> SeqAccess<'de> for Seq {
    type Error = RawError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, RawError> {
        self.0.next().map(|item| seed.deserialize(item)).transpose()
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.0.len())
    }
}

struct Map {
    entries: std::vec::IntoIter<(Str, RawValue)>,
    value: Option<RawValue>,
}

impl<'de> MapAccess<'de> for Map {
    type Error = RawError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, RawError> {
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        self.value = Some(value);
        seed.deserialize(Key(key)).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, RawError> {
        let value = self
            .value
            .take()
            .ok_or_else(|| de::Error::custom("a map value was requested before its key"))?;
        seed.deserialize(value)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.entries.len())
    }
}

/// Reads a value in place: what the visitor keeps is copied out, and the
/// value itself stays as it is. Gives the same result as the owned
/// deserializer above, without cloning the whole value first.
impl<'de> de::Deserializer<'de> for &RawValue {
    type Error = RawError;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RawError> {
        match self {
            RawValue::Null => visitor.visit_unit(),
            RawValue::Bool(value) => visitor.visit_bool(*value),
            RawValue::Int(value) => visitor.visit_i64(*value),
            RawValue::UInt(value) => visitor.visit_u64(*value),
            RawValue::Float(value) => visitor.visit_f64(*value),
            RawValue::String(value) => visitor.visit_str(value),
            RawValue::Array(items) => {
                let mut access = SeqRef(items.iter());
                let value = visitor.visit_seq(&mut access)?;
                match access.0.len() {
                    0 => Ok(value),
                    _ => Err(de::Error::custom(
                        "an array has more elements than expected",
                    )),
                }
            }
            RawValue::Object(entries) => visitor.visit_map(MapRef {
                entries: entries.iter(),
                value: None,
            }),
        }
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RawError> {
        match self {
            RawValue::Null => visitor.visit_none(),
            other => visitor.visit_some(other),
        }
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, RawError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, RawError> {
        match self {
            RawValue::String(value) => visitor.visit_enum(value.as_str().into_deserializer()),
            _ => Err(de::Error::custom("expected a string for an enum")),
        }
    }

    serde_core::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
        unit unit_struct seq tuple tuple_struct map struct identifier ignored_any
    }
}

/// The deserializer of a key: its text, or a number when the key's type asks
/// for one, as JSON has no keys other than texts (`{"0": …}`).
macro_rules! key_deserializer {
    ([$($generics:tt)*] $name:ty, $key:ident => $text:expr, $any:expr) => {
        impl<'de, $($generics)*> de::Deserializer<'de> for $name {
            type Error = RawError;

            fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RawError> {
                let $key = self.0;
                $any.deserialize_any(visitor)
            }

            fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RawError> {
                let $key = &self.0;
                match $text.parse() {
                    Ok(number) => visitor.visit_i64(number),
                    Err(_) => self.deserialize_any(visitor),
                }
            }

            fn deserialize_newtype_struct<V: Visitor<'de>>(
                self,
                _name: &'static str,
                visitor: V,
            ) -> Result<V::Value, RawError> {
                visitor.visit_newtype_struct(self)
            }

            fn deserialize_enum<V: Visitor<'de>>(
                self,
                name: &'static str,
                variants: &'static [&'static str],
                visitor: V,
            ) -> Result<V::Value, RawError> {
                let $key = self.0;
                $any.deserialize_enum(name, variants, visitor)
            }

            serde_core::forward_to_deserialize_any! {
                bool i8 i16 i32 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
                option unit unit_struct seq tuple tuple_struct map struct identifier ignored_any
            }
        }
    };
}

/// A key that is handed over.
struct Key(Str);
key_deserializer!([] Key, key => key.as_str(), RawValue::String(key));

/// A key that is read in place.
struct KeyRef<'a>(&'a Str);
key_deserializer!(['a] KeyRef<'a>, key => key.as_str(), IntoDeserializer::<RawError>::into_deserializer(key.as_str()));

struct SeqRef<'a>(std::slice::Iter<'a, RawValue>);

impl<'de> SeqAccess<'de> for SeqRef<'_> {
    type Error = RawError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, RawError> {
        self.0.next().map(|item| seed.deserialize(item)).transpose()
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.0.len())
    }
}

struct MapRef<'a> {
    entries: std::slice::Iter<'a, (Str, RawValue)>,
    value: Option<&'a RawValue>,
}

impl<'de> MapAccess<'de> for MapRef<'_> {
    type Error = RawError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, RawError> {
        let Some((key, value)) = self.entries.next() else {
            return Ok(None);
        };
        self.value = Some(value);
        seed.deserialize(KeyRef(key)).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(&mut self, seed: V) -> Result<V::Value, RawError> {
        let value = self
            .value
            .take()
            .ok_or_else(|| de::Error::custom("a map value was requested before its key"))?;
        seed.deserialize(value)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.entries.len())
    }
}

#[cfg(test)]
mod tests {
    use serde_core::Deserialize;

    use super::*;

    #[test]
    fn strings_are_handed_over_whatever_their_length() {
        let long = "a string that is longer than twenty-four bytes";
        let raw: RawValue =
            serde_json::from_str(&format!(r#"["{long}", "short", "{long}", "x"]"#)).unwrap();
        let parsed = <(Str, Str, String, String)>::deserialize(raw).unwrap();
        assert_eq!(
            parsed,
            (long.into(), "short".into(), long.to_owned(), "x".to_owned())
        );
        let error = <(u8,)>::deserialize(RawValue::String(long.into())).unwrap_err();
        assert!(!error.to_string().is_empty());
    }
}

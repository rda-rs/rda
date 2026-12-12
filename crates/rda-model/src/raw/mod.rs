//! [`RawValue`], an owned JSON value for data the model does not type (yet).
//!
//! A few places in the model hold JSON that has no fixed shape or that RDA does not
//! understand yet: the payload of an unknown union variant, fields whose schema is
//! open-ended, and fields typed in a later version of RDA. `RawValue` keeps such data
//! intact so nothing is lost, without exposing the JSON library RDA uses
//! internally.

use std::fmt;

use crate::str::Str;

/// An owned JSON value.
///
/// Objects keep their keys in the order they arrived. Numbers that fit in an
/// `i64` or `u64` are kept exactly; other numbers are stored as `f64`.
///
/// # Examples
///
/// ```
/// use rda_model::raw::RawValue;
///
/// let value: RawValue = serde_json::from_str(r#"{"type": 1, "tags": ["a"]}"#).unwrap();
/// assert_eq!(value.get("type").and_then(RawValue::as_i64), Some(1));
/// assert_eq!(serde_json::to_string(&value).unwrap(), r#"{"type":1,"tags":["a"]}"#);
/// ```
#[derive(Clone, Debug, PartialEq, Default)]
#[non_exhaustive]
pub enum RawValue {
    /// `null`.
    #[default]
    Null,
    /// `true` or `false`.
    Bool(bool),
    /// A negative integer, or any integer that fits in `i64`.
    Int(i64),
    /// A positive integer above `i64::MAX`.
    UInt(u64),
    /// A number with a fraction or exponent, or one too large for `u64`.
    Float(f64),
    /// A string.
    String(Str),
    /// An array.
    Array(Vec<RawValue>),
    /// An object, as key-value pairs in arrival order.
    Object(Vec<(Str, RawValue)>),
}

impl RawValue {
    /// The value of `key` if this is an object that has it.
    pub fn get(&self, key: &str) -> Option<&RawValue> {
        match self {
            Self::Object(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The value as an `i64`, if it is an integer that fits.
    pub fn as_i64(&self) -> Option<i64> {
        match *self {
            Self::Int(value) => Some(value),
            Self::UInt(value) => i64::try_from(value).ok(),
            _ => None,
        }
    }

    /// The value as a string slice, if it is a string.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    /// Whether the value is `null`.
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
}

impl serde_core::Serialize for RawValue {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde_core::ser::{SerializeMap, SerializeSeq};
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(value) => serializer.serialize_bool(*value),
            Self::Int(value) => serializer.serialize_i64(*value),
            Self::UInt(value) => serializer.serialize_u64(*value),
            Self::Float(value) => serializer.serialize_f64(*value),
            Self::String(value) => serializer.serialize_str(value),
            Self::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                items
                    .iter()
                    .try_for_each(|item| seq.serialize_element(item))?;
                seq.end()
            }
            Self::Object(entries) => {
                let mut map = serializer.serialize_map(Some(entries.len()))?;
                entries
                    .iter()
                    .try_for_each(|(k, v)| map.serialize_entry(k, v))?;
                map.end()
            }
        }
    }
}

impl<'de> serde_core::Deserialize<'de> for RawValue {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_any(RawVisitor)
    }
}

struct RawVisitor;

impl<'de> serde_core::de::Visitor<'de> for RawVisitor {
    type Value = RawValue;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_unit<E>(self) -> Result<RawValue, E> {
        Ok(RawValue::Null)
    }

    fn visit_none<E>(self) -> Result<RawValue, E> {
        Ok(RawValue::Null)
    }

    fn visit_some<D: serde_core::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<RawValue, D::Error> {
        deserializer.deserialize_any(self)
    }

    fn visit_bool<E>(self, value: bool) -> Result<RawValue, E> {
        Ok(RawValue::Bool(value))
    }

    fn visit_i64<E>(self, value: i64) -> Result<RawValue, E> {
        Ok(RawValue::Int(value))
    }

    fn visit_u64<E>(self, value: u64) -> Result<RawValue, E> {
        Ok(i64::try_from(value).map_or(RawValue::UInt(value), RawValue::Int))
    }

    fn visit_f64<E>(self, value: f64) -> Result<RawValue, E> {
        Ok(RawValue::Float(value))
    }

    fn visit_str<E>(self, value: &str) -> Result<RawValue, E> {
        Ok(RawValue::String(Str::new(value)))
    }

    fn visit_string<E>(self, value: String) -> Result<RawValue, E> {
        Ok(RawValue::String(Str::from(value)))
    }

    fn visit_seq<A: serde_core::de::SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> Result<RawValue, A::Error> {
        let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(64));
        while let Some(item) = seq.next_element()? {
            items.push(item);
        }
        Ok(RawValue::Array(items))
    }

    fn visit_map<A: serde_core::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<RawValue, A::Error> {
        let mut entries = Vec::with_capacity(map.size_hint().unwrap_or(0).min(64));
        while let Some((key, value)) = map.next_entry::<Str, RawValue>()? {
            entries.push((key, value));
        }
        Ok(RawValue::Object(entries))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_kind() {
        let text = r#"{"n":null,"b":true,"i":-5,"u":18446744073709551615,"f":1.5,"s":"x","a":[1,[]],"o":{}}"#;
        let value: RawValue = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_string(&value).unwrap(), text);
        assert_eq!(value.get("u"), Some(&RawValue::UInt(u64::MAX)));
        assert_eq!(value.get("s").and_then(RawValue::as_str), Some("x"));
        assert!(value.get("n").is_some_and(RawValue::is_null));
        assert_eq!(value.get("missing"), None);
    }
}

//! [`RawValue`], an owned JSON value for data the model does not type (yet).
//!
//! A few places in the model hold JSON that has no fixed shape or that RDA does not
//! understand yet: the payload of an unknown union variant, fields whose schema is
//! open-ended, and fields typed in a later version of RDA. `RawValue` keeps such data
//! intact so nothing is lost, without exposing the JSON library RDA uses
//! internally.

use std::fmt;

use crate::str::Str;

mod de;
mod ser;

pub(crate) use ser::to_raw;

/// An error converting between a [`RawValue`] and a typed value.
///
/// Returned when a `RawValue` is deserialized into a type whose shape it does
/// not match (for example, a string where an integer is expected).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawError(Str);

impl fmt::Display for RawError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RawError {}

impl serde_core::de::Error for RawError {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self(Str::from(message.to_string()))
    }
}

impl serde_core::ser::Error for RawError {
    fn custom<T: fmt::Display>(message: T) -> Self {
        Self(Str::from(message.to_string()))
    }
}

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
///
/// `RawValue` is also a serde `Deserializer`, so a typed value can be read out
/// of it, for example from the `raw` object of an unknown union variant:
///
/// ```
/// use rda_model::raw::RawValue;
/// use serde_core::Deserialize;
///
/// let value: RawValue = serde_json::from_str(r#"{"id": "80351110224678912"}"#).unwrap();
/// let id = value.get("id").cloned().unwrap();
/// let id = rda_model::id::UserId::deserialize(id).unwrap();
/// assert_eq!(id.get(), 80351110224678912);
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

/// Parses any JSON document, for responses without a typed model (the bodies
/// of errors and rate limits, endpoints not in the schema yet).
impl crate::json::FromJson for RawValue {
    fn from_json(json: &mut [u8]) -> Result<Self, crate::json::JsonError> {
        crate::json::parse(json, "RawValue")
    }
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

    /// Converts the value into a model type, such as a
    /// user read from an interaction's resolved data.
    ///
    /// # Errors
    ///
    /// [`RawError`] when the value does not have the type's shape, for
    /// example a missing required field.
    pub fn into_typed<T: serde_core::de::DeserializeOwned>(self) -> Result<T, RawError> {
        T::deserialize(self)
    }

    /// Reads the value as a model type without consuming it, like
    /// [`into_typed`](Self::into_typed) on a clone but without copying the
    /// parts the type does not keep.
    ///
    /// Use it when the value must stay available afterwards, for example
    /// to keep it as sent when it does not parse.
    ///
    /// # Errors
    ///
    /// [`RawError`] when the value does not have the type's shape, for
    /// example a missing required field.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::raw::RawValue;
    /// use rda_model::user::User;
    ///
    /// let raw: RawValue = serde_json::from_str(
    ///     r#"{"id": "80351110224678912", "username": "nelly", "discriminator": "0", "avatar": null}"#,
    /// )
    /// .unwrap();
    /// let user: User = raw.to_typed().unwrap();
    /// assert_eq!(user.username, "nelly");
    /// // The raw value is still there.
    /// assert_eq!(raw.get("username").and_then(RawValue::as_str), Some("nelly"));
    /// ```
    pub fn to_typed<T: serde_core::de::DeserializeOwned>(&self) -> Result<T, RawError> {
        T::deserialize(self)
    }
}

/// The object keys of a response that this version of RDA does not know,
/// with their values in arrival order.
///
/// Every generated response struct has an `extra: Option<Box<RawObject>>`
/// field. It is filled only when the `retain-unknown` feature of `rda-model`
/// is enabled and Discord sent at least one key the struct has no field for;
/// otherwise it is `None`. Use it to read a field Discord added before RDA
/// types it. Do not rely on it for fields RDA already types: those never
/// appear here.
///
/// Serializing a struct writes its `extra` entries after its known fields, so a
/// payload read with `retain-unknown` serializes back without losing keys.
///
/// # Examples
///
/// ```
/// use rda_model::raw::{RawObject, RawValue};
///
/// let object = RawObject::from(vec![("new_field".into(), RawValue::Bool(true))]);
/// assert_eq!(object.get("new_field"), Some(&RawValue::Bool(true)));
/// assert_eq!(object.len(), 1);
/// ```
#[derive(Clone, Debug, PartialEq, Default)]
pub struct RawObject(Vec<(Str, RawValue)>);

impl RawObject {
    /// The value of `key`, if the object has it. When a key appears more than
    /// once, the first occurrence wins.
    pub fn get(&self, key: &str) -> Option<&RawValue> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// The entries in arrival order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &RawValue)> {
        self.0.iter().map(|(k, v)| (&**k, v))
    }

    /// The number of entries.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Whether the object has no entries.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The entries, consuming the object.
    pub fn into_entries(self) -> Vec<(Str, RawValue)> {
        self.0
    }
}

impl From<Vec<(Str, RawValue)>> for RawObject {
    fn from(entries: Vec<(Str, RawValue)>) -> Self {
        Self(entries)
    }
}

impl From<RawObject> for RawValue {
    fn from(object: RawObject) -> Self {
        Self::Object(object.0)
    }
}

impl serde_core::Serialize for RawObject {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde_core::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        self.0
            .iter()
            .try_for_each(|(k, v)| map.serialize_entry(k, v))?;
        map.end()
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
        let hint = seq.size_hint().map(|hint| hint.min(64));
        crate::de::collect(hint, || seq.next_element()).map(RawValue::Array)
    }

    fn visit_map<A: serde_core::de::MapAccess<'de>>(
        self,
        mut map: A,
    ) -> Result<RawValue, A::Error> {
        let hint = map.size_hint().map(|hint| hint.min(64));
        crate::de::collect(hint, || map.next_entry::<Str, RawValue>()).map(RawValue::Object)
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

    #[test]
    fn typed_values_convert_both_ways() {
        use serde_core::Deserialize;

        let text = r#"{"id":"41771983423143936","name":"x","tags":[1,2],"nothing":null}"#;
        let value: RawValue = serde_json::from_str(text).unwrap();
        let back = to_raw(&value).unwrap();
        assert_eq!(back, value);
        let id = crate::id::RoleId::deserialize(value.get("id").cloned().unwrap()).unwrap();
        assert_eq!(id.get(), 41_771_983_423_143_936);
        assert_eq!(
            to_raw(&id).unwrap(),
            RawValue::String(Str::new("41771983423143936"))
        );
        let tags = Vec::<i64>::deserialize(value.get("tags").cloned().unwrap()).unwrap();
        assert_eq!(tags, [1, 2]);
        let nothing = Option::<i64>::deserialize(RawValue::Null).unwrap();
        assert_eq!(nothing, None);
        assert!(i64::deserialize(RawValue::String(Str::new("1"))).is_err());
    }
}

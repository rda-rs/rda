//! Turning typed values back into a [`RawValue`].
//!
//! The model uses this to keep a union's raw object when the variant is unknown:
//! fields already parsed into typed locals are encoded back, so nothing is lost.

use serde_core::ser::{self, Serialize};

use super::{RawError, RawValue};
use crate::str::Str;

/// Encodes `value` as a [`RawValue`].
pub(crate) fn to_raw<T: Serialize + ?Sized>(value: &T) -> Result<RawValue, RawError> {
    value.serialize(RawSerializer)
}

struct RawSerializer;

/// Collects array elements.
pub(crate) struct SeqBuilder(Vec<RawValue>);

/// Collects object entries; `key` holds a key until its value arrives.
pub(crate) struct MapBuilder {
    entries: Vec<(Str, RawValue)>,
    key: Option<Str>,
}

/// Collects the fields of an enum variant: `{"Variant": ...}`.
pub(crate) struct VariantBuilder<B> {
    name: &'static str,
    inner: B,
}

impl ser::Serializer for RawSerializer {
    type Ok = RawValue;
    type Error = RawError;
    type SerializeSeq = SeqBuilder;
    type SerializeTuple = SeqBuilder;
    type SerializeTupleStruct = SeqBuilder;
    type SerializeTupleVariant = VariantBuilder<SeqBuilder>;
    type SerializeMap = MapBuilder;
    type SerializeStruct = MapBuilder;
    type SerializeStructVariant = VariantBuilder<MapBuilder>;

    fn serialize_bool(self, value: bool) -> Result<RawValue, RawError> {
        Ok(RawValue::Bool(value))
    }

    fn serialize_i8(self, value: i8) -> Result<RawValue, RawError> {
        Ok(RawValue::Int(value.into()))
    }

    fn serialize_i16(self, value: i16) -> Result<RawValue, RawError> {
        Ok(RawValue::Int(value.into()))
    }

    fn serialize_i32(self, value: i32) -> Result<RawValue, RawError> {
        Ok(RawValue::Int(value.into()))
    }

    fn serialize_i64(self, value: i64) -> Result<RawValue, RawError> {
        Ok(RawValue::Int(value))
    }

    fn serialize_i128(self, value: i128) -> Result<RawValue, RawError> {
        if let Ok(value) = i64::try_from(value) {
            Ok(RawValue::Int(value))
        } else if let Ok(value) = u64::try_from(value) {
            Ok(RawValue::UInt(value))
        } else {
            Err(ser::Error::custom("integer does not fit in 64 bits"))
        }
    }

    fn serialize_u8(self, value: u8) -> Result<RawValue, RawError> {
        Ok(RawValue::Int(value.into()))
    }

    fn serialize_u16(self, value: u16) -> Result<RawValue, RawError> {
        Ok(RawValue::Int(value.into()))
    }

    fn serialize_u32(self, value: u32) -> Result<RawValue, RawError> {
        Ok(RawValue::Int(value.into()))
    }

    fn serialize_u64(self, value: u64) -> Result<RawValue, RawError> {
        Ok(i64::try_from(value).map_or(RawValue::UInt(value), RawValue::Int))
    }

    fn serialize_u128(self, value: u128) -> Result<RawValue, RawError> {
        u64::try_from(value)
            .map_err(|_| ser::Error::custom("integer does not fit in 64 bits"))
            .and_then(|value| self.serialize_u64(value))
    }

    fn serialize_f32(self, value: f32) -> Result<RawValue, RawError> {
        Ok(RawValue::Float(value.into()))
    }

    fn serialize_f64(self, value: f64) -> Result<RawValue, RawError> {
        Ok(RawValue::Float(value))
    }

    fn serialize_char(self, value: char) -> Result<RawValue, RawError> {
        Ok(RawValue::String(Str::new(value.encode_utf8(&mut [0; 4]))))
    }

    fn serialize_str(self, value: &str) -> Result<RawValue, RawError> {
        Ok(RawValue::String(Str::new(value)))
    }

    fn serialize_bytes(self, value: &[u8]) -> Result<RawValue, RawError> {
        Ok(RawValue::Array(
            value.iter().map(|&b| RawValue::Int(b.into())).collect(),
        ))
    }

    fn serialize_none(self) -> Result<RawValue, RawError> {
        Ok(RawValue::Null)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<RawValue, RawError> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<RawValue, RawError> {
        Ok(RawValue::Null)
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<RawValue, RawError> {
        Ok(RawValue::Null)
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
    ) -> Result<RawValue, RawError> {
        Ok(RawValue::String(Str::new(variant)))
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<RawValue, RawError> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<RawValue, RawError> {
        Ok(RawValue::Object(vec![(Str::new(variant), to_raw(value)?)]))
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<SeqBuilder, RawError> {
        Ok(SeqBuilder(Vec::with_capacity(len.unwrap_or(0))))
    }

    fn serialize_tuple(self, len: usize) -> Result<SeqBuilder, RawError> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        len: usize,
    ) -> Result<SeqBuilder, RawError> {
        self.serialize_seq(Some(len))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<VariantBuilder<SeqBuilder>, RawError> {
        Ok(VariantBuilder {
            name: variant,
            inner: SeqBuilder(Vec::with_capacity(len)),
        })
    }

    fn serialize_map(self, len: Option<usize>) -> Result<MapBuilder, RawError> {
        Ok(MapBuilder {
            entries: Vec::with_capacity(len.unwrap_or(0)),
            key: None,
        })
    }

    fn serialize_struct(self, _name: &'static str, len: usize) -> Result<MapBuilder, RawError> {
        self.serialize_map(Some(len))
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _index: u32,
        variant: &'static str,
        len: usize,
    ) -> Result<VariantBuilder<MapBuilder>, RawError> {
        Ok(VariantBuilder {
            name: variant,
            inner: self.serialize_map(Some(len))?,
        })
    }
}

impl ser::SerializeSeq for SeqBuilder {
    type Ok = RawValue;
    type Error = RawError;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), RawError> {
        self.0.push(to_raw(value)?);
        Ok(())
    }

    fn end(self) -> Result<RawValue, RawError> {
        Ok(RawValue::Array(self.0))
    }
}

impl ser::SerializeTuple for SeqBuilder {
    type Ok = RawValue;
    type Error = RawError;

    fn serialize_element<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), RawError> {
        ser::SerializeSeq::serialize_element(self, value)
    }

    fn end(self) -> Result<RawValue, RawError> {
        ser::SerializeSeq::end(self)
    }
}

impl ser::SerializeTupleStruct for SeqBuilder {
    type Ok = RawValue;
    type Error = RawError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), RawError> {
        ser::SerializeSeq::serialize_element(self, value)
    }

    fn end(self) -> Result<RawValue, RawError> {
        ser::SerializeSeq::end(self)
    }
}

impl ser::SerializeTupleVariant for VariantBuilder<SeqBuilder> {
    type Ok = RawValue;
    type Error = RawError;

    fn serialize_field<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), RawError> {
        ser::SerializeSeq::serialize_element(&mut self.inner, value)
    }

    fn end(self) -> Result<RawValue, RawError> {
        let inner = ser::SerializeSeq::end(self.inner)?;
        Ok(RawValue::Object(vec![(Str::new(self.name), inner)]))
    }
}

impl ser::SerializeMap for MapBuilder {
    type Ok = RawValue;
    type Error = RawError;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), RawError> {
        match to_raw(key)? {
            RawValue::String(key) => {
                self.key = Some(key);
                Ok(())
            }
            _ => Err(ser::Error::custom("object keys must be strings")),
        }
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), RawError> {
        let key = self
            .key
            .take()
            .ok_or_else(|| ser::Error::custom("an object value was given before its key"))?;
        self.entries.push((key, to_raw(value)?));
        Ok(())
    }

    fn end(self) -> Result<RawValue, RawError> {
        Ok(RawValue::Object(self.entries))
    }
}

impl ser::SerializeStruct for MapBuilder {
    type Ok = RawValue;
    type Error = RawError;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), RawError> {
        self.entries.push((Str::new(key), to_raw(value)?));
        Ok(())
    }

    fn end(self) -> Result<RawValue, RawError> {
        Ok(RawValue::Object(self.entries))
    }
}

impl ser::SerializeStructVariant for VariantBuilder<MapBuilder> {
    type Ok = RawValue;
    type Error = RawError;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), RawError> {
        ser::SerializeStruct::serialize_field(&mut self.inner, key, value)
    }

    fn end(self) -> Result<RawValue, RawError> {
        let inner = ser::SerializeStruct::end(self.inner)?;
        Ok(RawValue::Object(vec![(Str::new(self.name), inner)]))
    }
}

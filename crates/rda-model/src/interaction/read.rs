//! Helpers of the tolerant second-stage parse of incoming interactions.
//!
//! Every reader takes the value out of its parent and counts each field it
//! cannot read in [`Reader::unparsed`] instead of failing, so one odd field
//! never costs the rest of the payload. What was tolerated is also noted
//! as a [`Degradation`] for the caller's
//! [`DecodeReport`](crate::decode::DecodeReport): a field that is absent
//! or cannot be read as a missing field of its type, an entry that cannot
//! be read as a dropped element, and values and shapes this version does
//! not know as unknown. The model objects inside (users, members,
//! messages, ...) are parsed with the same report, so their own
//! degradations are counted too.

use std::collections::BTreeMap;

use super::resolved::Parsed;
use crate::de::Decode;
use crate::decode::{Context, DecodeReport, Degradation};
use crate::id::Id;
use crate::permissions::Permissions;
use crate::raw::RawValue;
use crate::str::Str;

/// Reads fields, counts those that could not be read and notes what was
/// tolerated.
#[derive(Debug, Default)]
pub(super) struct Reader {
    /// The number of fields and entries that could not be read.
    pub(super) unparsed: usize,
    /// What the read tolerated, model objects inside included.
    cx: Context,
}

/// A value taken out of an object, with the names of the object's type
/// and of the key it was under, for the degradation counts.
pub(super) struct Field {
    type_name: &'static str,
    key: &'static str,
    value: Option<RawValue>,
}

impl Field {
    /// The value under `key` of an object of `type_name`; `None` when it
    /// is absent or `null`.
    pub(super) fn new(type_name: &'static str, key: &'static str, value: Option<RawValue>) -> Self {
        Self {
            type_name,
            key,
            value: value.filter(|value| !value.is_null()),
        }
    }

    /// Whether the field was absent or `null`.
    pub(super) fn is_none(&self) -> bool {
        self.value.is_none()
    }

    /// The value as it came.
    pub(super) fn into_value(self) -> Option<RawValue> {
        self.value
    }

    /// Takes the value out, keeping the names for a count.
    pub(super) fn take_value(&mut self) -> Option<RawValue> {
        self.value.take()
    }

    /// The same field with another value: what is left of it after a
    /// first look, read on its own.
    pub(super) fn with(&self, value: Option<RawValue>) -> Self {
        Self::new(self.type_name, self.key, value)
    }
}

/// The fields of a JSON object, taken out one by one.
pub(super) struct Fields {
    type_name: &'static str,
    entries: Vec<(Str, RawValue)>,
}

impl Fields {
    /// The fields of `raw`, an object of `type_name`, or `raw` itself when
    /// it is not an object.
    pub(super) fn of(raw: RawValue, type_name: &'static str) -> Result<Self, RawValue> {
        match raw {
            RawValue::Object(entries) => Ok(Self { type_name, entries }),
            other => Err(other),
        }
    }

    /// Takes the value of `key` out.
    pub(super) fn take(&mut self, key: &'static str) -> Field {
        let index = self
            .entries
            .iter()
            .position(|(name, _)| name.as_str() == key);
        let value = index.map(|index| self.entries.swap_remove(index).1);
        Field::new(self.type_name, key, value)
    }
}

impl Reader {
    /// Adds what was tolerated to `report`, and returns the number of
    /// fields and entries that could not be read.
    pub(super) fn finish(self, report: &mut DecodeReport) -> usize {
        report.merge(&self.cx.into_report());
        self.unparsed
    }

    /// Counts `field` as absent or unreadable: it reads as `None` or its
    /// default.
    pub(super) fn skip(&mut self, field: &Field) {
        self.unparsed += 1;
        self.cx.note(Degradation::MissingField {
            type_name: field.type_name,
            field: field.key,
        });
    }

    /// Counts one entry of `type_name` that could not be read: kept raw as
    /// [`Parsed::Unparsed`], or left out when there is nothing to find it
    /// by.
    pub(super) fn drop_entry(&mut self, type_name: &'static str) {
        self.unparsed += 1;
        self.cx.note(Degradation::DroppedElement { type_name });
    }

    /// Notes a value of the enum `type_name` that this version does not
    /// know; it is kept, so it is not counted as unreadable.
    pub(super) fn unknown_value(&mut self, type_name: &'static str) {
        self.cx.note(Degradation::UnknownValue { type_name });
    }

    /// Notes an object shape of `type_name` that this version does not
    /// know; it is kept raw, so it is not counted as unreadable.
    pub(super) fn unknown_variant(&mut self, type_name: &'static str) {
        self.cx.note(Degradation::UnknownVariant { type_name });
    }

    /// Parses a model type from `raw`, noting its own degradations only
    /// when it parses: one that fails halfway leaves nothing behind.
    fn decode<T: for<'de> Decode<'de>>(&mut self, raw: RawValue) -> Option<T> {
        let mut inner = Context::default();
        let value = T::decode(raw, &mut inner).ok()?;
        self.cx.absorb(inner);
        Some(value)
    }

    /// A snowflake ID sent as a string.
    pub(super) fn id<M>(&mut self, field: Field) -> Option<Id<M>> {
        let id = field
            .value
            .as_ref()?
            .as_str()
            .and_then(|text| text.parse().ok());
        if id.is_none() {
            self.skip(&field);
        }
        id
    }

    /// A string.
    pub(super) fn string(&mut self, field: Field) -> Option<String> {
        match field.value {
            None => None,
            Some(RawValue::String(text)) => Some(text.into_string()),
            Some(_) => {
                self.skip(&field);
                None
            }
        }
    }

    /// An integer.
    pub(super) fn int(&mut self, field: Field) -> Option<i64> {
        let number = field.value.as_ref()?.as_i64();
        if number.is_none() {
            self.skip(&field);
        }
        number
    }

    /// A boolean.
    pub(super) fn bool(&mut self, field: Field) -> Option<bool> {
        match field.value {
            None => None,
            Some(RawValue::Bool(flag)) => Some(flag),
            Some(_) => {
                self.skip(&field);
                None
            }
        }
    }

    // discord: developers/topics/permissions.mdx, "Permissions": bit sets
    // are serialized as strings because they can exceed 53 bits.
    /// A permission bit set sent as a string of digits.
    pub(super) fn permissions(&mut self, field: Field) -> Option<Permissions> {
        let bits = field
            .value
            .as_ref()?
            .as_str()
            .and_then(|text| text.parse::<u128>().ok());
        if bits.is_none() {
            self.skip(&field);
        }
        bits.map(Permissions::from_bits_retain)
    }

    /// A field of a model type, such as a timestamp.
    pub(super) fn typed<T: for<'de> Decode<'de>>(&mut self, mut field: Field) -> Option<T> {
        let raw = field.value.take()?;
        let value = self.decode(raw);
        if value.is_none() {
            self.skip(&field);
        }
        value
    }

    /// An object of the model type `type_name`, kept as sent when it
    /// cannot be read.
    pub(super) fn entry<T: for<'de> Decode<'de>>(
        &mut self,
        raw: RawValue,
        type_name: &'static str,
    ) -> Parsed<T> {
        match self.decode(raw.clone()) {
            Some(value) => Parsed::Value(value),
            None => self.unparsed(raw, type_name),
        }
    }

    /// Counts `raw`, an entry of `type_name`, as unreadable and keeps it.
    pub(super) fn unparsed<T>(&mut self, raw: RawValue, type_name: &'static str) -> Parsed<T> {
        self.drop_entry(type_name);
        Parsed::Unparsed(raw)
    }

    /// The items of an array; empty when absent, counted when not an array.
    pub(super) fn list(&mut self, field: Field) -> Vec<RawValue> {
        match field.value {
            None => Vec::new(),
            Some(RawValue::Array(items)) => items,
            Some(_) => {
                self.skip(&field);
                Vec::new()
            }
        }
    }

    /// The strings of an array; other items are left out and counted
    /// against the field.
    pub(super) fn strings(&mut self, mut field: Field) -> Vec<String> {
        let value = field.value.take();
        let items = self.list(field.with(value));
        items
            .into_iter()
            .filter_map(|item| self.string(field.with(Some(item))))
            .collect()
    }

    /// A map from snowflake strings to objects of `type_name`, each read
    /// with `read`. Entries whose key is not an ID are counted and left
    /// out: there is nothing to find them by.
    pub(super) fn map<M, T>(
        &mut self,
        field: Field,
        type_name: &'static str,
        mut read: impl FnMut(&mut Self, RawValue) -> Parsed<T>,
    ) -> BTreeMap<Id<M>, Parsed<T>> {
        let entries = match field.value {
            None => return BTreeMap::new(),
            Some(RawValue::Object(entries)) => entries,
            Some(_) => {
                self.skip(&field);
                return BTreeMap::new();
            }
        };
        let mut map = BTreeMap::new();
        for (key, raw) in entries {
            match key.parse() {
                Ok(id) => {
                    let entry = read(self, raw);
                    map.insert(id, entry);
                }
                Err(_) => self.drop_entry(type_name),
            }
        }
        map
    }

    /// A map from snowflake strings to objects of the model type
    /// `type_name` (see [`map`](Self::map) and [`entry`](Self::entry)).
    pub(super) fn entries<M, T: for<'de> Decode<'de>>(
        &mut self,
        field: Field,
        type_name: &'static str,
    ) -> BTreeMap<Id<M>, Parsed<T>> {
        self.map(field, type_name, |reader, raw| reader.entry(raw, type_name))
    }
}

/// The value of an enum with an `Unknown` variant for `value`, noting a
/// value this version does not know in the [`Reader`].
macro_rules! enum_value {
    ($reader:expr, $ty:ident, $value:expr) => {{
        let value = $ty::from_value($value);
        if let $ty::Unknown(_) = &value {
            $reader.unknown_value(stringify!($ty));
        }
        value
    }};
}

pub(super) use enum_value;

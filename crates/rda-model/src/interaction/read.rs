//! Helpers of the tolerant second-stage parse of incoming interactions.
//!
//! Every reader takes the value out of its parent and counts each field it
//! cannot read in [`Reader::unparsed`] instead of failing, so one odd field
//! never costs the rest of the payload.

use std::collections::BTreeMap;

use serde_core::de::DeserializeOwned;

use super::resolved::Parsed;
use crate::id::Id;
use crate::permissions::Permissions;
use crate::raw::RawValue;
use crate::str::Str;

/// Reads fields and counts those that could not be read.
#[derive(Debug, Default)]
pub(super) struct Reader {
    /// The number of fields and entries that could not be read.
    pub(super) unparsed: usize,
}

/// The fields of a JSON object, taken out one by one.
pub(super) struct Fields(Vec<(Str, RawValue)>);

impl Fields {
    /// The fields of `raw`, or `raw` itself when it is not an object.
    pub(super) fn of(raw: RawValue) -> Result<Self, RawValue> {
        match raw {
            RawValue::Object(entries) => Ok(Self(entries)),
            other => Err(other),
        }
    }

    /// Takes the value of `key` out; `None` when it is absent or `null`.
    pub(super) fn take(&mut self, key: &str) -> Option<RawValue> {
        let index = self.0.iter().position(|(name, _)| name.as_str() == key)?;
        match self.0.swap_remove(index).1 {
            RawValue::Null => None,
            value => Some(value),
        }
    }
}

impl Reader {
    /// Counts one field that could not be read.
    pub(super) fn skip(&mut self) {
        self.unparsed += 1;
    }

    /// A snowflake ID sent as a string.
    pub(super) fn id<M>(&mut self, value: Option<RawValue>) -> Option<Id<M>> {
        let id = value?.as_str().and_then(|text| text.parse().ok());
        if id.is_none() {
            self.skip();
        }
        id
    }

    /// A string.
    pub(super) fn string(&mut self, value: Option<RawValue>) -> Option<String> {
        match value? {
            RawValue::String(text) => Some(text.into_string()),
            _ => {
                self.skip();
                None
            }
        }
    }

    /// An integer.
    pub(super) fn int(&mut self, value: Option<RawValue>) -> Option<i64> {
        let number = value?.as_i64();
        if number.is_none() {
            self.skip();
        }
        number
    }

    /// A boolean.
    pub(super) fn bool(&mut self, value: Option<RawValue>) -> Option<bool> {
        match value? {
            RawValue::Bool(flag) => Some(flag),
            _ => {
                self.skip();
                None
            }
        }
    }

    // discord: developers/topics/permissions.mdx, "Permissions": bit sets
    // are serialized as strings because they can exceed 53 bits.
    /// A permission bit set sent as a string of digits.
    pub(super) fn permissions(&mut self, value: Option<RawValue>) -> Option<Permissions> {
        let bits = value?.as_str().and_then(|text| text.parse::<u128>().ok());
        if bits.is_none() {
            self.skip();
        }
        bits.map(Permissions::from_bits_retain)
    }

    /// A field of a model type, such as a timestamp.
    pub(super) fn typed<T: DeserializeOwned>(&mut self, value: Option<RawValue>) -> Option<T> {
        match value?.into_typed() {
            Ok(value) => Some(value),
            Err(_) => {
                self.skip();
                None
            }
        }
    }

    /// An object of a model type, kept as sent when it cannot be read.
    pub(super) fn entry<T: DeserializeOwned>(&mut self, raw: RawValue) -> Parsed<T> {
        match raw.clone().into_typed() {
            Ok(value) => Parsed::Value(value),
            Err(_) => self.unparsed(raw),
        }
    }

    /// Counts `raw` as unreadable and keeps it.
    pub(super) fn unparsed<T>(&mut self, raw: RawValue) -> Parsed<T> {
        self.skip();
        Parsed::Unparsed(raw)
    }

    /// The items of an array; empty when absent, counted when not an array.
    pub(super) fn list(&mut self, value: Option<RawValue>) -> Vec<RawValue> {
        match value {
            None => Vec::new(),
            Some(RawValue::Array(items)) => items,
            Some(_) => {
                self.skip();
                Vec::new()
            }
        }
    }

    /// The strings of an array; other items are counted and left out.
    pub(super) fn strings(&mut self, value: Option<RawValue>) -> Vec<String> {
        self.list(value)
            .into_iter()
            .filter_map(|item| self.string(Some(item)))
            .collect()
    }

    /// A map from snowflake strings to objects, each read with `read`.
    /// Entries whose key is not an ID are counted and left out: there is
    /// nothing to find them by.
    pub(super) fn map<M, T>(
        &mut self,
        value: Option<RawValue>,
        mut read: impl FnMut(&mut Self, RawValue) -> Parsed<T>,
    ) -> BTreeMap<Id<M>, Parsed<T>> {
        let entries = match value {
            None => return BTreeMap::new(),
            Some(RawValue::Object(entries)) => entries,
            Some(_) => {
                self.skip();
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
                Err(_) => self.skip(),
            }
        }
        map
    }
}

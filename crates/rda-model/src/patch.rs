//! [`Patch`]: a field that can be left out, cleared, or set.

use std::fmt;

/// A field that distinguishes "not sent" from "sent as `null`".
///
/// JSON has two ways to say "no value": leave the key out, or send it with
/// `null`. Discord treats them differently in edit requests and in update
/// events:
///
/// - In a `PATCH` request body, a key that is left out keeps its current
///   value, while `null` clears it. `Option<T>` cannot express both, so
///   clearable fields of edit requests are `Patch<T>`.
/// - In an update event, a key that is missing means "unchanged", and
///   applying the event must not erase what is already known.
///
/// [`Absent`](Patch::Absent) is the default, so a request that sets nothing
/// changes nothing.
///
/// # Examples
///
/// ```
/// use rda_model::patch::Patch;
///
/// let unchanged: Patch<u32> = Patch::default();
/// assert!(unchanged.is_absent());
///
/// let cleared: Patch<u32> = Patch::Null;
/// assert_eq!(cleared.as_set(), None);
///
/// let set = Patch::from(5);
/// assert_eq!(set.as_set(), Some(&5));
/// ```
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Patch<T> {
    /// The key is left out: the value stays as it is.
    #[default]
    Absent,
    /// The key is sent as `null`: the value is cleared.
    Null,
    /// The key is sent with this value.
    Set(T),
}

impl<T> Patch<T> {
    /// Whether the key is left out.
    pub const fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }

    /// The value, if one is set (`None` for both [`Absent`](Self::Absent)
    /// and [`Null`](Self::Null)).
    pub const fn as_set(&self) -> Option<&T> {
        match self {
            Self::Set(value) => Some(value),
            Self::Absent | Self::Null => None,
        }
    }

    /// Applies this patch to a current value: [`Absent`](Self::Absent) keeps
    /// it, [`Null`](Self::Null) clears it, [`Set`](Self::Set) replaces it.
    ///
    /// ```
    /// use rda_model::patch::Patch;
    ///
    /// let mut topic = Some("rules");
    /// Patch::Absent.apply_to(&mut topic);
    /// assert_eq!(topic, Some("rules"));
    /// Patch::Null.apply_to(&mut topic);
    /// assert_eq!(topic, None);
    /// ```
    pub fn apply_to(self, current: &mut Option<T>) {
        match self {
            Self::Absent => {}
            Self::Null => *current = None,
            Self::Set(value) => *current = Some(value),
        }
    }

    /// Converts the value with `f`, keeping absent and null as they are.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Patch<U> {
        match self {
            Self::Absent => Patch::Absent,
            Self::Null => Patch::Null,
            Self::Set(value) => Patch::Set(f(value)),
        }
    }
}

impl<T> From<T> for Patch<T> {
    fn from(value: T) -> Self {
        Self::Set(value)
    }
}

impl<T: fmt::Debug> fmt::Debug for Patch<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => f.write_str("Absent"),
            Self::Null => f.write_str("Null"),
            Self::Set(value) => f.debug_tuple("Set").field(value).finish(),
        }
    }
}

/// Writes `null` for [`Null`](Patch::Null) and the value for
/// [`Set`](Patch::Set). An [`Absent`](Patch::Absent) field must be skipped by
/// the containing object; on its own it is also written as `null`.
impl<T: serde_core::Serialize> serde_core::Serialize for Patch<T> {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Absent | Self::Null => serializer.serialize_none(),
            Self::Set(value) => serializer.serialize_some(value),
        }
    }
}

/// Reads `null` as [`Null`](Patch::Null) and anything else as
/// [`Set`](Patch::Set). A missing key never reaches this impl; the containing
/// object leaves the field at its default, [`Absent`](Patch::Absent).
impl<'de, T: serde_core::Deserialize<'de>> serde_core::Deserialize<'de> for Patch<T> {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Option::<T>::deserialize(deserializer)? {
            Some(value) => Self::Set(value),
            None => Self::Null,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_null_and_values() {
        assert_eq!(serde_json::to_string(&Patch::<u8>::Null).unwrap(), "null");
        assert_eq!(serde_json::to_string(&Patch::Set(3u8)).unwrap(), "3");
    }

    #[test]
    fn deserializes_null_and_values() {
        assert_eq!(
            serde_json::from_str::<Patch<u8>>("null").unwrap(),
            Patch::Null
        );
        assert_eq!(
            serde_json::from_str::<Patch<u8>>("7").unwrap(),
            Patch::Set(7)
        );
    }

    #[test]
    fn maps_and_applies() {
        let mut value = Some(1);
        Patch::Set(2).map(|v| v * 10).apply_to(&mut value);
        assert_eq!(value, Some(20));
    }
}

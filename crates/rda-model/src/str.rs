//! [`Str`], the immutable string type used throughout the model.

use std::borrow::{Borrow, Cow};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;

use compact_str::CompactString;

/// An immutable string that stores short values inline.
///
/// Most strings in Discord's data are short: names, hashes, custom IDs, locale
/// codes. `Str` keeps strings of up to 24 bytes (12 on 32-bit targets) inside the
/// value itself, without a heap allocation, and is 24 bytes wide like a
/// `String`. Longer strings are heap-allocated.
///
/// `Str` dereferences to [`str`](prim@str), so all string methods are available, and it
/// compares equal to `str`, `&str` and `String` with the same contents. The
/// storage strategy is an implementation detail and may change.
///
/// # Examples
///
/// ```
/// use rda_model::str::Str;
///
/// let name = Str::from("general");
/// assert_eq!(name, "general");
/// assert_eq!(name.len(), 7);
/// assert!(name.starts_with("gen"));
/// ```
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Str(CompactString);

impl Str {
    /// Creates a `Str` from a string slice, without allocating for short values.
    pub fn new(text: &str) -> Self {
        Self(CompactString::new(text))
    }

    /// The contents as a string slice.
    #[inline]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// Converts into a `String`, reusing the allocation when there is one.
    pub fn into_string(self) -> String {
        self.0.into_string()
    }

    /// Whether the contents are stored on the heap rather than inline.
    pub(crate) fn is_heap_allocated(&self) -> bool {
        self.0.is_heap_allocated()
    }
}

impl Deref for Str {
    type Target = str;

    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Str {
    #[inline]
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl Borrow<str> for Str {
    #[inline]
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

// Hash like `str`, as `Borrow<str>` requires, so a `HashMap<Str, _>` can be
// looked up with a `&str`.
impl Hash for Str {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl From<&str> for Str {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

impl From<String> for Str {
    fn from(text: String) -> Self {
        Self(CompactString::from(text))
    }
}

/// For what [`truncate`](crate::format::truncate) returns.
impl From<Cow<'_, str>> for Str {
    fn from(text: Cow<'_, str>) -> Self {
        match text {
            Cow::Borrowed(text) => text.into(),
            Cow::Owned(text) => text.into(),
        }
    }
}

impl From<Str> for String {
    fn from(text: Str) -> Self {
        text.into_string()
    }
}

impl PartialEq<str> for Str {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for Str {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl PartialEq<String> for Str {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<Str> for str {
    fn eq(&self, other: &Str) -> bool {
        self == other.as_str()
    }
}

impl PartialEq<Str> for &str {
    fn eq(&self, other: &Str) -> bool {
        *self == other.as_str()
    }
}

impl fmt::Display for Str {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self.as_str(), f)
    }
}

impl fmt::Debug for Str {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl serde_core::Serialize for Str {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> serde_core::Deserialize<'de> for Str {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(StrVisitor)
    }
}

struct StrVisitor;

impl serde_core::de::Visitor<'_> for StrVisitor {
    type Value = Str;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a string")
    }

    fn visit_str<E: serde_core::de::Error>(self, value: &str) -> Result<Str, E> {
        Ok(Str::new(value))
    }

    fn visit_string<E: serde_core::de::Error>(self, value: String) -> Result<Str, E> {
        Ok(Str::from(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn is_as_wide_as_a_string() {
        assert_eq!(size_of::<Str>(), size_of::<String>());
        assert_eq!(size_of::<Option<Str>>(), size_of::<String>());
    }

    #[test]
    fn comparisons_and_lookup() {
        let mut map = HashMap::new();
        map.insert(Str::from("key"), 1);
        assert_eq!(map.get("key"), Some(&1));
        assert_eq!(Str::from(String::from("x")), "x");
        assert_eq!(Str::from(crate::format::truncate("Übermut", 4)), "Übe…");
        assert_eq!("x", Str::from("x"));
        let long = "a string that is longer than twenty-four bytes";
        assert_eq!(Str::from(long).into_string(), long);
    }

    #[test]
    fn serde_round_trip() {
        let value: Str = serde_json::from_str("\"h\\u00e9llo\"").unwrap();
        assert_eq!(value, "héllo");
        assert_eq!(serde_json::to_string(&value).unwrap(), "\"héllo\"");
        assert_eq!(format!("{value:?}"), "\"héllo\"");
    }
}

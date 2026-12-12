//! [`UnknownValue`], the payload of the `Unknown` variant of every generated enum.
//!
//! Discord adds new channel types, message types, component types and other enum
//! values regularly. Every enum in the model has an `Unknown` variant, so a value
//! this version of RDA does not know never makes a payload fail to parse.
//!
//! The value inside is opaque on purpose: you can read it, but you cannot match
//! on it. If code could match `Unknown(5)`, its behaviour would silently change
//! the day RDA learns the name for 5 and starts returning a named variant instead.

use std::fmt;

/// An enum value that this version of RDA does not know, with the raw value
/// Discord sent: an `i64` for integer enums, a [`Str`](crate::str::Str) for string
/// enums.
///
/// It can be inspected with [`get`](Self::get) (for logging, or forwarding the
/// value to Discord unchanged), but it cannot be constructed or destructured
/// outside RDA.
///
/// # Examples
///
/// ```
/// use rda_model::channel::ChannelType;
///
/// let kind: ChannelType = serde_json::from_str("99").unwrap();
/// match kind {
///     ChannelType::GuildText => println!("text channel"),
///     ChannelType::Unknown(value) => assert_eq!(*value.get(), 99),
///     _ => {}
/// }
/// ```
#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnknownValue<T>(T);

impl<T> UnknownValue<T> {
    /// Wraps a raw value. Only the model's own parsers create unknown values.
    pub(crate) const fn new(value: T) -> Self {
        Self(value)
    }

    /// The raw value Discord sent.
    pub const fn get(&self) -> &T {
        &self.0
    }
}

impl<T: fmt::Debug> fmt::Debug for UnknownValue<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "UnknownValue({:?})", self.0)
    }
}

impl<T: fmt::Display> fmt::Display for UnknownValue<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::str::Str;

    #[test]
    fn exposes_but_hides_the_value() {
        let number = UnknownValue::new(5_i64);
        assert_eq!(*number.get(), 5);
        assert_eq!(format!("{number:?}"), "UnknownValue(5)");
        let text = UnknownValue::new(Str::from("NEW"));
        assert_eq!(text.get(), "NEW");
        assert_eq!(text.to_string(), "NEW");
    }
}

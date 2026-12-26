//! What a select menu's values are read as.

use std::fmt;
use std::str::FromStr;

use super::resolved::{Parsed, ResolvedChannel, ResolvedData};
use crate::guild::GuildRole;
use crate::id::Id;
use crate::user::User;

/// A type one value of a select menu can be read as.
///
/// Every type that implements [`FromStr`] is one: `String` and an enum of
/// your own for a string select, an ID such as `UserId` for the others. So
/// are the objects Discord sends along with the chosen IDs: [`User`],
/// [`GuildRole`] and [`ResolvedChannel`] here, and the member types of
/// `rda`. Reading them makes no request.
///
/// # Examples
///
/// ```
/// use rda_model::id::UserId;
/// use rda_model::interaction::{ResolvedData, SelectValue};
/// use rda_model::raw::RawValue;
/// use rda_model::user::User;
///
/// let raw: RawValue = serde_json::from_str(
///     r#"{"users": {"42": {"id": "42", "username": "ada", "discriminator": "0"}}}"#,
/// )
/// .unwrap();
/// let resolved = ResolvedData::from_raw(raw);
/// assert_eq!(UserId::from_select("42", &resolved).unwrap().get(), 42);
/// assert_eq!(User::from_select("42", &resolved).unwrap().username, "ada");
/// assert!(User::from_select("43", &resolved).is_err());
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be read from a select menu",
    label = "not a value of a select menu",
    note = "take `String`, an ID such as `UserId`, `User`, `Member`, `GuildRole`, \
            `ResolvedChannel` or a `#[derive(Choice)]` enum; implement `FromStr` for a type of \
            your own"
)]
pub trait SelectValue: Sized {
    /// Reads the chosen `value`: the option's value for a string select, an
    /// ID for the others, whose object is in `resolved`.
    ///
    /// # Errors
    ///
    /// [`SelectValueError`] when `value` is not one of this type, or its
    /// object is missing.
    fn from_select(value: &str, resolved: &ResolvedData) -> Result<Self, SelectValueError>;
}

/// Why a chosen value could not be read as a [`SelectValue`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SelectValueError {
    /// The value is not one of the type: the menu and the code that reads it
    /// disagree.
    Invalid,
    /// Discord did not send the object with the interaction, or RDA could
    /// not read it.
    Unresolved,
    /// The chosen user is not a member of the server, or the menu was used
    /// outside one.
    NotAMember,
}

impl fmt::Display for SelectValueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Invalid => "the value has another type",
            Self::Unresolved => "Discord did not send the object the value names",
            Self::NotAMember => "the chosen user is not a member of the server",
        })
    }
}

impl std::error::Error for SelectValueError {}

impl<T: FromStr> SelectValue for T {
    fn from_select(value: &str, _: &ResolvedData) -> Result<Self, SelectValueError> {
        value.parse().map_err(|_| SelectValueError::Invalid)
    }
}

macro_rules! objects {
    ($($ty:ty => $map:ident),* $(,)?) => {$(
        impl SelectValue for $ty {
            fn from_select(value: &str, resolved: &ResolvedData) -> Result<Self, SelectValueError> {
                let id: Id<_> = value.parse().map_err(|_| SelectValueError::Invalid)?;
                let found = resolved.$map.get(&id).and_then(Parsed::value);
                found.cloned().ok_or(SelectValueError::Unresolved)
            }
        }
    )*};
}

objects! {
    User => users,
    GuildRole => roles,
    ResolvedChannel => channels,
}

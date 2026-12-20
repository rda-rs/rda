//! Linked roles: server roles that members earn with values your
//! application stores for them, such as a game level or a verified
//! account.
//!
//! A server can require a value from your application for a role. The
//! application declares which values it provides with up to five
//! metadata records, and stores each user's values as their role
//! connection, using an OAuth2 token of the user with the
//! `role_connections.write` scope. Discord then gives the role to the
//! members whose values meet the server's requirement.
//!
//! - [`RoleMetadata`], usually derived with
//!   [`#[derive(RoleConnectionMetadata)]`](macro@RoleConnectionMetadata),
//!   is a struct of those values: its fields are the records
//!   ([`RoleMetadata::records`]) and the values of one user
//!   ([`RoleMetadata::to_connection`]).
#![cfg_attr(
    all(feature = "oauth", not(target_arch = "wasm32")),
    doc = "- [`LinkedRoles`] (feature `oauth`) runs the rest: the verification \
           link users open from Discord, computing a user's values and pushing \
           them with the user's stored token, refreshed when needed."
)]
#![cfg_attr(
    not(all(feature = "oauth", not(target_arch = "wasm32"))),
    doc = "- `LinkedRoles` (feature `oauth`) runs the rest: the verification \
           link users open from Discord, computing a user's values and pushing \
           them with the user's stored token, refreshed when needed."
)]
//!
//! The records serialize to the JSON form Discord takes, so
//! `serde_json::to_string_pretty(&Rank::records())` writes the file
//! `rda linked-roles sync` registers, for deploys that register records
//! from the command line rather than from the bot.
//!
//! # Examples
//!
//! ```
//! use rda::linked_roles::RoleMetadata;
//!
//! #[derive(rda::RoleConnectionMetadata)]
//! struct Rank {
//!     /// Reached at least this level
//!     #[meta(integer_gte, name = "Level", name_localizations("de" = "Stufe"))]
//!     level: i64,
//!     /// Verified their account in the game
//!     #[meta(boolean_eq, name = "Verified")]
//!     verified: bool,
//!     #[meta(platform_username)]
//!     player: String,
//! }
//!
//! let records = Rank::records();
//! assert_eq!(records.len(), 2);
//! assert_eq!(records[0].key(), "level");
//!
//! let rank = Rank { level: 12, verified: true, player: "Nelly".into() };
//! let json = serde_json::to_string(&rank.to_connection()).unwrap();
//! assert_eq!(
//!     json,
//!     r#"{"platform_username":"Nelly","metadata":{"level":"12","verified":"1"}}"#,
//! );
//! ```

use rda_base::rt::{MaybeSend, MaybeSync};
use rda_model::str::Str;
use rda_model::timestamp::Timestamp;

pub use rda_http::oauth::{
    LinkedRolesError, RoleConnection, RoleConnectionMetadata, validate_records,
};
pub use rda_macros::RoleConnectionMetadata;

#[cfg(all(feature = "oauth", not(target_arch = "wasm32")))]
mod manager;
#[cfg(all(feature = "oauth", feature = "gateway", not(target_arch = "wasm32")))]
mod refresh;
#[cfg(all(test, feature = "oauth", not(target_arch = "wasm32")))]
mod tests;

#[cfg(all(feature = "oauth", not(target_arch = "wasm32")))]
pub use self::manager::{Complete, Linked, LinkedRoles};
#[cfg(all(feature = "oauth", feature = "gateway", not(target_arch = "wasm32")))]
pub use self::refresh::{PUSH_JOB, PushJob};

/// A struct of the values an application's linked roles compare: each
/// field is one metadata record, and a value of the struct is one user's
/// role connection.
///
/// Derive it with
/// [`#[derive(RoleConnectionMetadata)]`](macro@RoleConnectionMetadata),
/// which checks Discord's limits at compile time. Implement it by hand
/// when the records are only known at run time; check them then with
/// [`validate_records`].
pub trait RoleMetadata: MaybeSend + MaybeSync + 'static {
    /// The metadata records, in the form
    /// [`Api::update_application_role_connections_metadata`](rda_http::client::Api::update_application_role_connections_metadata)
    /// registers them: at most five, with unique keys.
    fn records() -> Vec<RoleConnectionMetadata>;

    /// This value as a user's role connection: the metadata values under
    /// their keys, and the platform username if the struct has one. The
    /// platform name is added by `LinkedRoles` when it is set there.
    fn to_connection(&self) -> RoleConnection;
}

/// A field type of an `integer_*` record: an integer, or `None` to leave
/// the value out of the role connection (a requirement on it is then not
/// met).
///
/// Implemented for `i8` to `i64`, `u8` to `u32` and `Option` of those;
/// implement it for a newtype of your own.
pub trait IntegerValue {
    /// The value, or `None` for no value.
    fn integer_value(&self) -> Option<i64>;
}

/// A field type of a `boolean_*` record: a `bool`, or `None` to leave the
/// value out. Discord takes booleans as the integers `1` and `0`.
pub trait BooleanValue {
    /// The value, or `None` for no value.
    fn boolean_value(&self) -> Option<bool>;
}

/// A field type of a `datetime_*` record: a [`Timestamp`], or `None` to
/// leave the value out. Servers compare it in days before the current
/// date.
pub trait DatetimeValue {
    /// The value, or `None` for no value.
    fn datetime_value(&self) -> Option<Timestamp>;
}

/// The type of the `#[meta(platform_username)]` field: the user's name on
/// your platform, shown on their Discord profile (at most 100
/// characters). `String`, [`Str`] or an `Option` of either; `None` or an
/// empty name leaves it out.
pub trait PlatformUsername {
    /// The name, or `None` for none.
    fn platform_username(&self) -> Option<Str>;
}

macro_rules! integers {
    ($($ty:ty),*) => {$(
        impl IntegerValue for $ty {
            fn integer_value(&self) -> Option<i64> {
                Some(i64::from(*self))
            }
        }
    )*};
}

integers!(i8, i16, i32, i64, u8, u16, u32);

impl<T: IntegerValue> IntegerValue for Option<T> {
    fn integer_value(&self) -> Option<i64> {
        self.as_ref().and_then(IntegerValue::integer_value)
    }
}

impl BooleanValue for bool {
    fn boolean_value(&self) -> Option<bool> {
        Some(*self)
    }
}

impl<T: BooleanValue> BooleanValue for Option<T> {
    fn boolean_value(&self) -> Option<bool> {
        self.as_ref().and_then(BooleanValue::boolean_value)
    }
}

impl DatetimeValue for Timestamp {
    fn datetime_value(&self) -> Option<Timestamp> {
        Some(*self)
    }
}

impl<T: DatetimeValue> DatetimeValue for Option<T> {
    fn datetime_value(&self) -> Option<Timestamp> {
        self.as_ref().and_then(DatetimeValue::datetime_value)
    }
}

impl PlatformUsername for String {
    fn platform_username(&self) -> Option<Str> {
        (!self.is_empty()).then(|| Str::from(self.as_str()))
    }
}

impl PlatformUsername for Str {
    fn platform_username(&self) -> Option<Str> {
        (!self.is_empty()).then(|| self.clone())
    }
}

impl<T: PlatformUsername> PlatformUsername for Option<T> {
    fn platform_username(&self) -> Option<Str> {
        self.as_ref().and_then(PlatformUsername::platform_username)
    }
}

//! Interactions: interactions and application commands: slash commands, context menus, options and responses.
//!
//! Most types here are generated from Discord's OpenAPI schema. The data of
//! incoming interactions is not in that schema and is written by hand:
//! [`ResolvedData`] with its [`Parsed`] entries.

mod read;
mod resolved;

pub use self::resolved::{Parsed, ResolvedChannel, ResolvedData, ResolvedMember};
pub use crate::generated::interaction::*;

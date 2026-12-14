//! Interactions: interactions and application commands: slash commands, context menus, options and responses.
//!
//! Most types here are generated from Discord's OpenAPI schema. The data of
//! incoming interactions is not in that schema and is written by hand:
//! [`InteractionData`] (with [`CommandData`], [`ComponentData`] and
//! [`ModalSubmitData`]) and [`ResolvedData`], whose parts that cannot be
//! read are kept as [`Parsed::Unparsed`] instead of failing the whole
//! payload.

mod data;
mod read;
mod resolved;

pub use self::data::{
    CommandData, CommandDataOption, ComponentData, InteractionData, ModalComponent, ModalSubmitData,
};
pub use self::resolved::{Parsed, ResolvedChannel, ResolvedData, ResolvedMember};
pub use crate::generated::interaction::*;

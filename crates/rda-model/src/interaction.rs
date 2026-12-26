//! Interactions and application commands: slash commands, context menus,
//! options and responses.
//!
//! Most types here are generated from Discord's OpenAPI schema. The data of
//! incoming interactions is not in that schema and is written by hand:
//! [`InteractionData`] (with [`CommandData`], [`ComponentData`] and
//! [`ModalSubmitData`]) and [`ResolvedData`], whose parts that cannot be
//! read are kept as [`Parsed::Unparsed`] instead of failing the whole
//! payload, and [`InteractionDetails`], the other top-level fields (locales,
//! the app's permissions, the context and the authorizing installations).

mod data;
mod details;
mod read;
mod resolved;
mod select;

pub use self::data::{
    CommandData, CommandDataOption, ComponentData, InteractionData, ModalComponent, ModalSubmitData,
};
pub use self::details::{AuthorizingIntegrationOwners, InteractionDetails};
pub use self::resolved::{Parsed, ResolvedChannel, ResolvedData, ResolvedMember};
pub use self::select::{SelectValue, SelectValueError};
use crate::format::{Mention, Mentionable};
pub use crate::generated::interaction::*;

impl ResolvedChannel {
    /// The channel's mention, `<#id>`: a link to the channel. The same as
    /// [`ChannelId::mention`](crate::id::ChannelId::mention) on [`id`](Self::id).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::interaction::ResolvedChannel;
    ///
    /// fn chosen(channel: &ResolvedChannel) -> String {
    ///     format!("Logs go to {} now.", channel.mention())
    /// }
    /// # let _ = chosen;
    /// ```
    pub fn mention(&self) -> Mention {
        self.id.mention()
    }
}

impl Mentionable for ResolvedChannel {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}

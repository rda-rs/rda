//! What the ready-made plugins share: the settings of each guild, set in
//! code or saved by a command, and small helpers for their messages.

use std::collections::HashMap;

use rda_http::error::{HttpError, codes};
use rda_model::id::GuildId;

use crate::config::{ConfigSection, GuildConfig};
use crate::error::Result;
use crate::event::EventCtx;
use crate::interaction::ctx::Ctx;
use crate::store::Store;

/// Defines a struct that is saved as a JSON object. A field that is missing
/// reads as its default, so fields can be added; one that does not parse is
/// an error, so that saved settings are never reset silently.
macro_rules! saved {
    ($(#[$meta:meta])* struct $name:ident { $($(#[$field_meta:meta])* $field:ident: $type:ty,)* }) => {
        $(#[$meta])*
        #[derive(Clone, Debug, Default, PartialEq)]
        pub(super) struct $name { $($(#[$field_meta])* pub(super) $field: $type,)* }

        impl serde_core::Serialize for $name {
            fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use serde_core::ser::SerializeStruct as _;
                let fields = [$(stringify!($field)),*].len();
                let mut object = serializer.serialize_struct(stringify!($name), fields)?;
                $(object.serialize_field(stringify!($field), &self.$field)?;)*
                object.end()
            }
        }

        impl<'de> serde_core::Deserialize<'de> for $name {
            fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let mut object = std::collections::BTreeMap::<String, serde_json::Value>::deserialize(deserializer)?;
                Ok(Self { $($field: match object.remove(stringify!($field)) {
                    Some(value) => serde_json::from_value(value).map_err(serde_core::de::Error::custom)?,
                    None => Default::default(),
                },)* })
            }
        }
    };
}
pub(super) use saved;

/// A plugin's settings: those given in code, by guild, and with
/// [`command`](Self::command) those a guild saved with the plugin's command,
/// which win.
#[derive(Clone, Debug)]
pub(super) struct Guilds<T> {
    fixed: HashMap<GuildId, T>,
    pub(super) command: bool,
}

impl<T> Default for Guilds<T> {
    fn default() -> Self {
        Self {
            fixed: HashMap::new(),
            command: false,
        }
    }
}

impl<T: ConfigSection + PartialEq> Guilds<T> {
    /// The settings given in code for `guild`, to fill in.
    pub(super) fn fixed(&mut self, guild: GuildId) -> &mut T {
        self.fixed.entry(guild).or_default()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.fixed.is_empty() && !self.command
    }

    /// The settings that apply in `guild`; the default for a guild without
    /// any.
    pub(super) async fn get(&self, ctx: &EventCtx, guild: GuildId) -> Result<T> {
        if self.command {
            let saved = ctx.guild_config::<T>(guild).await?;
            if saved.is_saved() {
                return Ok(saved.get().clone());
            }
        }
        Ok(self.fixed.get(&guild).cloned().unwrap_or_default())
    }

    /// Changes and saves the settings of the guild a command was used in,
    /// and returns them.
    pub(super) async fn change(&self, ctx: &Ctx, change: impl Fn(&mut T)) -> Result<T> {
        let guild = ctx.guild_id()?;
        let store = ctx.state::<Store>()?;
        let mut saved = GuildConfig::<T>::load(&store, guild).await?;
        let first = (!saved.is_saved())
            .then(|| self.fixed.get(&guild))
            .flatten();
        saved
            .update(|settings| {
                // Only for a guild that still has nothing saved: a value
                // another process saved meanwhile is kept.
                if let Some(first) = first
                    && *settings == T::default()
                {
                    *settings = first.clone();
                }
                change(settings);
            })
            .await?;
        Ok(saved.get().clone())
    }
}

/// `text` cut to `limit` characters, with an ellipsis when it was longer.
pub(super) fn cut(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_owned();
    }
    let mut short: String = text.chars().take(limit.saturating_sub(1)).collect();
    short.push('…');
    short
}

/// Success when it failed because the message is gone.
pub(super) fn ignore_unknown(result: Result) -> Result {
    result.or_else(|error| {
        let gone = error.downcast_ref::<HttpError>().and_then(HttpError::code)
            == Some(codes::UNKNOWN_MESSAGE);
        if gone { Ok(()) } else { Err(error) }
    })
}

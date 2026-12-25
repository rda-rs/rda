//! Soundboard builders: a guild's sounds from
//! [`GuildIdExt`](super::GuildIdExt), playing a sound from
//! [`ChannelIdExt`](super::ChannelIdExt).

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{
    SoundboardCreateRequest, SoundboardPatchRequestPartial, SoundboardSoundSendRequest,
};
use rda_http::client::Http;
use rda_model::guild::SoundboardSound;
use rda_model::id::{ChannelId, EmojiId, GuildId, SoundboardSoundId};
use rda_model::limits;
use rda_model::permissions::Permissions;
use rda_model::permissions::preflight::ChannelAction;
use rda_model::utils::args::CustomEmoji;

use super::image::sound_data_uri;
use super::{AsHttp, Gate};
use crate::error::{Error, Result};

// discord: developers/resources/soundboard.mdx, "Create Guild Soundboard
// Sound": name 2-32 characters, volume 0 to 1, at most 512 KiB.
const NAME_MIN: usize = 2;
const NAME_MAX: usize = limits::SOUNDBOARD_SOUND_NAME;
const SOUND_MAX: usize = limits::SOUNDBOARD_SOUND_BYTES;

/// Fails with a user error for a sound name outside 2 to 32 characters.
fn check_name(name: &str) -> Result {
    let length = name.chars().count();
    if !(NAME_MIN..=NAME_MAX).contains(&length) {
        return Err(Error::user(
            "A soundboard sound name has 2 to 32 characters; choose another one.",
        ));
    }
    Ok(())
}

/// Fails with a user error for a volume outside 0 to 1.
fn check_volume(volume: f64) -> Result {
    if !(0.0..=1.0).contains(&volume) {
        return Err(Error::user(
            "A soundboard sound's volume is between 0 and 1.",
        ));
    }
    Ok(())
}

/// The emoji shown with a soundboard sound.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SoundEmoji {
    /// A standard emoji, as its Unicode character.
    Unicode(String),
    /// A custom emoji.
    Custom(EmojiId),
}

impl SoundEmoji {
    /// The emoji written as `text`: a custom one in its message form, else a
    /// standard emoji, taken as it is.
    fn written(text: String) -> Self {
        match CustomEmoji::parse(&text) {
            Some(emoji) => Self::Custom(emoji.id()),
            None => Self::Unicode(text),
        }
    }
}

/// A new guild soundboard sound, from
/// [`GuildIdExt::create_soundboard_sound`](super::GuildIdExt::create_soundboard_sound);
/// await it for the sound.
#[must_use = "no sound is created until it is awaited"]
pub struct CreateSoundboardSound {
    http: Http,
    gate: Gate,
    guild: GuildId,
    name: String,
    sound: Vec<u8>,
    volume: Option<f64>,
    emoji: Option<SoundEmoji>,
    reason: Option<String>,
}

impl CreateSoundboardSound {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        guild: GuildId,
        name: String,
        sound: Vec<u8>,
    ) -> Self {
        Self {
            http,
            gate,
            guild,
            name,
            sound,
            volume: None,
            emoji: None,
            reason: None,
        }
    }

    /// The volume the sound plays at, from 0 to 1 (the default).
    pub fn volume(mut self, volume: f64) -> Self {
        self.volume = Some(volume);
        self
    }

    /// A standard emoji (such as `"🎺"`) shown with the sound, or a custom one
    /// written as in a message (`<:name:id>`, `<a:name:id>`). Overrides an
    /// earlier [`custom_emoji`](Self::custom_emoji).
    pub fn emoji(mut self, emoji: impl Into<String>) -> Self {
        self.emoji = Some(SoundEmoji::written(emoji.into()));
        self
    }

    /// A custom emoji shown with the sound. Overrides an earlier
    /// [`emoji`](Self::emoji).
    pub fn custom_emoji(mut self, emoji: EmojiId) -> Self {
        self.emoji = Some(SoundEmoji::Custom(emoji));
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for CreateSoundboardSound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateSoundboardSound")
            .field("guild", &self.guild)
            .field("name", &self.name)
            .field("sound", &self.sound.len())
            .field("volume", &self.volume)
            .field("emoji", &self.emoji)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateSoundboardSound {
    type Output = Result<SoundboardSound>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Uploads the sound.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name outside 2 to 32
    /// characters, a volume outside 0 to 1, or a file larger than 512 KiB
    /// or that is not an MP3 or Ogg file; a `MissingPermissions` user
    /// error when the preflight knows the bot lacks Create Expressions;
    /// otherwise when Discord rejects it, for example for a sound longer
    /// than 5.2 seconds or a full soundboard.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            check_name(&self.name)?;
            if let Some(volume) = self.volume {
                check_volume(volume)?;
            }
            let sound = sound_data_uri(&self.sound, SOUND_MAX, "soundboard sound")?;
            // discord: developers/resources/soundboard.mdx, "Create Guild
            // Soundboard Sound" (CREATE_GUILD_EXPRESSIONS).
            self.gate
                .guild(self.guild, Permissions::CREATE_GUILD_EXPRESSIONS)?;
            let mut body = SoundboardCreateRequest::new(self.name, sound);
            if let Some(volume) = self.volume {
                body = body.volume(volume);
            }
            match self.emoji {
                Some(SoundEmoji::Unicode(emoji)) => body = body.emoji_name(emoji),
                Some(SoundEmoji::Custom(emoji)) => body = body.emoji_id(emoji),
                None => {}
            }
            let mut request = self
                .http
                .api()
                .create_guild_soundboard_sound(self.guild, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A change to a guild soundboard sound, from
/// [`GuildIdExt::edit_soundboard_sound`](super::GuildIdExt::edit_soundboard_sound);
/// await it for the sound as it is afterwards. Only what is set changes;
/// the sound file itself cannot be changed.
#[must_use = "nothing changes until it is awaited"]
pub struct EditSoundboardSound {
    http: Http,
    gate: Gate,
    guild: GuildId,
    sound: SoundboardSoundId,
    name: Option<String>,
    volume: Option<f64>,
    /// `Some(None)` removes the emoji.
    emoji: Option<Option<SoundEmoji>>,
    reason: Option<String>,
}

impl EditSoundboardSound {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, sound: SoundboardSoundId) -> Self {
        Self {
            http,
            gate,
            guild,
            sound,
            name: None,
            volume: None,
            emoji: None,
            reason: None,
        }
    }

    /// Renames the sound (2 to 32 characters).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Changes the volume, from 0 to 1.
    pub fn volume(mut self, volume: f64) -> Self {
        self.volume = Some(volume);
        self
    }

    /// Shows a standard emoji (such as `"🎺"`) with the sound, or a custom one
    /// written as in a message (`<:name:id>`, `<a:name:id>`), replacing any
    /// emoji it had.
    pub fn emoji(mut self, emoji: impl Into<String>) -> Self {
        self.emoji = Some(Some(SoundEmoji::written(emoji.into())));
        self
    }

    /// Shows a custom emoji with the sound, replacing any emoji it had.
    pub fn custom_emoji(mut self, emoji: EmojiId) -> Self {
        self.emoji = Some(Some(SoundEmoji::Custom(emoji)));
        self
    }

    /// Removes the sound's emoji.
    pub fn clear_emoji(mut self) -> Self {
        self.emoji = Some(None);
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for EditSoundboardSound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditSoundboardSound")
            .field("guild", &self.guild)
            .field("sound", &self.sound)
            .field("name", &self.name)
            .field("volume", &self.volume)
            .field("emoji", &self.emoji)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditSoundboardSound {
    type Output = Result<SoundboardSound>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name outside 2 to 32
    /// characters or a volume outside 0 to 1; a `MissingPermissions` user
    /// error when the preflight knows the bot lacks Manage Expressions
    /// (or Create Expressions for a sound it created); otherwise when
    /// Discord rejects it, for example for an unknown sound.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let mut body = SoundboardPatchRequestPartial::new();
            if let Some(name) = self.name {
                check_name(&name)?;
                body = body.name(name);
            }
            if let Some(volume) = self.volume {
                check_volume(volume)?;
                body = body.volume(volume);
            }
            // The emoji is either a custom one or a standard one: setting
            // one clears the other.
            match self.emoji {
                Some(Some(SoundEmoji::Unicode(emoji))) => {
                    body = body.emoji_name(emoji).clear_emoji_id();
                }
                Some(Some(SoundEmoji::Custom(emoji))) => {
                    body = body.emoji_id(emoji).clear_emoji_name();
                }
                Some(None) => body = body.clear_emoji_id().clear_emoji_name(),
                None => {}
            }
            self.gate.edit_sound(self.guild, self.sound)?;
            let mut request = self
                .http
                .api()
                .update_guild_soundboard_sound(self.guild, self.sound, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            Ok(request.await?)
        })
    }
}

/// A guild soundboard sound deletion, from
/// [`GuildIdExt::delete_soundboard_sound`](super::GuildIdExt::delete_soundboard_sound);
/// await it to delete.
#[must_use = "nothing is deleted until it is awaited"]
pub struct DeleteSoundboardSound {
    http: Http,
    gate: Gate,
    guild: GuildId,
    sound: SoundboardSoundId,
    reason: Option<String>,
}

impl DeleteSoundboardSound {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, sound: SoundboardSoundId) -> Self {
        Self {
            http,
            gate,
            guild,
            sound,
            reason: None,
        }
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }
}

impl fmt::Debug for DeleteSoundboardSound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeleteSoundboardSound")
            .field("guild", &self.guild)
            .field("sound", &self.sound)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for DeleteSoundboardSound {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Deletes the sound.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Expressions (or Create Expressions for a sound it
    /// created); otherwise when Discord rejects it, for example for an
    /// unknown sound.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.gate.edit_sound(self.guild, self.sound)?;
            let mut request = self
                .http
                .api()
                .delete_guild_soundboard_sound(self.guild, self.sound);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            request.await?;
            Ok(())
        })
    }
}

/// A soundboard sound played in a voice channel, from
/// [`ChannelIdExt::send_soundboard_sound`](super::ChannelIdExt::send_soundboard_sound);
/// await it to play.
#[must_use = "nothing plays until it is awaited"]
pub struct SendSoundboardSound {
    http: Http,
    gate: Gate,
    channel: ChannelId,
    sound: SoundboardSoundId,
    source: Option<GuildId>,
}

impl SendSoundboardSound {
    pub(super) fn new(
        http: Http,
        gate: Gate,
        channel: ChannelId,
        sound: SoundboardSoundId,
    ) -> Self {
        Self {
            http,
            gate,
            channel,
            sound,
            source: None,
        }
    }

    /// The guild the sound belongs to, required for a sound of another
    /// guild. Playing it needs the Use External Sounds permission too.
    pub fn from_guild(mut self, guild: GuildId) -> Self {
        self.source = Some(guild);
        self
    }
}

impl fmt::Debug for SendSoundboardSound {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SendSoundboardSound")
            .field("channel", &self.channel)
            .field("sound", &self.sound)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for SendSoundboardSound {
    type Output = Result;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Plays the sound.
    ///
    /// # Errors
    ///
    /// A `MissingPermissions` user error when the preflight knows the bot
    /// lacks Speak or Use Soundboard in the channel; otherwise when
    /// Discord rejects it, for example when the bot is not connected to
    /// the channel, is muted, deafened or suppressed, or lacks Use
    /// External Sounds for a sound of another guild.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            // discord: developers/resources/soundboard.mdx, "Send
            // Soundboard Sound" (SPEAK and USE_SOUNDBOARD; USE_EXTERNAL_SOUNDS
            // for another guild's sound, which the preflight cannot tell
            // from the channel ID alone).
            self.gate.channel(
                self.channel,
                ChannelAction::Require(Permissions::SPEAK | Permissions::USE_SOUNDBOARD),
            )?;
            let mut body = SoundboardSoundSendRequest::new(self.sound);
            if let Some(guild) = self.source {
                body = body.source_guild_id(guild);
            }
            self.http
                .api()
                .send_soundboard_sound(self.channel, body)
                .await?;
            Ok(())
        })
    }
}

/// Fetches Discord's default soundboard sounds, which everyone can play
/// in any guild. Play one with
/// [`ChannelIdExt::send_soundboard_sound`](super::ChannelIdExt::send_soundboard_sound)
/// and its [`sound_id`](SoundboardSound::sound_id).
///
/// Low-level equivalent: [`Api::get_soundboard_default_sounds`](rda_http::client::Api::get_soundboard_default_sounds).
///
/// # Errors
///
/// When Discord rejects the request.
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
/// let sounds = rda::ext::default_soundboard_sounds(&ctx).await?;
/// let names: Vec<_> = sounds.iter().map(|sound| sound.name.to_string()).collect();
/// ctx.reply(names.join(", ")).await?;
/// # Ok(()) }
/// ```
// discord: developers/resources/soundboard.mdx, "List Default Soundboard
// Sounds".
pub fn default_soundboard_sounds(
    via: &impl AsHttp,
) -> BoxFuture<'static, Result<Vec<SoundboardSound>>> {
    let http = via.as_http().clone();
    Box::pin(async move { Ok(http.api().get_soundboard_default_sounds().await?) })
}

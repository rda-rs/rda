//! [`MessageLink`]: a link to a message, read from text.

use std::fmt;
use std::str::FromStr;

use serde_core::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

use super::value::{FromArg, raw_id};
use super::{ArgError, ArgErrorKind};
use crate::id::{ChannelId, GuildId, Id, MessageId};
use crate::str::Str;

/// A link to a message, as the Discord client copies it ("Copy Message
/// Link"): `https://discord.com/channels/{guild}/{channel}/{message}`,
/// with `@me` in place of the server for a message in a DM.
///
/// [`parse`](Self::parse) also accepts the `canary.` and `ptb.` test
/// clients' hosts, `www.discord.com`, the old `discordapp.com` domain,
/// `http://`, a trailing `/` and a link wrapped in `<..>` (the form that
/// suppresses Discord's link preview). The IDs must be 15 to 20 digits.
///
/// It is saved (with `serde`) as the text of the link, so a settings type
/// can hold one.
///
/// The link only says where the message is; whether it exists, and
/// whether the bot can read it, shows when the message is fetched.
///
/// # Examples
///
/// ```
/// use rda_model::utils::args::MessageLink;
///
/// let link = MessageLink::parse(
///     "https://canary.discord.com/channels/81384788765712384/381880193700069377/806164913558781963",
/// )
/// .unwrap();
/// assert_eq!(link.guild_id().unwrap().get(), 81384788765712384);
/// assert_eq!(link.channel_id().get(), 381880193700069377);
/// assert_eq!(link.message_id().get(), 806164913558781963);
/// assert_eq!(
///     link.to_string(),
///     "https://discord.com/channels/81384788765712384/381880193700069377/806164913558781963"
/// );
///
/// let in_dm =
///     MessageLink::parse("https://discord.com/channels/@me/381880193700069377/806164913558781963")
///         .unwrap();
/// assert_eq!(in_dm.guild_id(), None);
/// assert!(MessageLink::parse("https://example.com/channels/1/2/3").is_none());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MessageLink {
    guild: Option<GuildId>,
    channel: ChannelId,
    message: MessageId,
}

// discord: developers/tutorials/hosting-on-cloudflare-workers.mdx (the
// `discord.com/channels/{guild}/{channel}` URL shape),
// developers/change-log.mdx (message links with a third, message ID part)
// and developers/activities/development-guides/local-development.mdx (the
// `canary.` and `ptb.` hosts). `@me` for DMs and the legacy
// `discordapp.com` domain are not in the docs; discord.py's
// MessageConverter accepts both, and the client still produces `@me`.
const HOSTS: [&str; 7] = [
    "discord.com",
    "canary.discord.com",
    "ptb.discord.com",
    "www.discord.com",
    "discordapp.com",
    "canary.discordapp.com",
    "ptb.discordapp.com",
];

/// Which numbers count as the IDs of a link.
#[derive(Clone, Copy)]
enum IdForm {
    /// What people write: 15 to 20 digits.
    Written,
    /// What was saved: every ID, also the small ones of tests.
    Saved,
}

impl IdForm {
    fn read<M>(self, text: &str) -> Option<Id<M>> {
        match self {
            Self::Written => raw_id(text),
            Self::Saved => text.parse().ok(),
        }
    }
}

impl MessageLink {
    /// A link to message `message` in channel `channel` of server `guild`
    /// (`None` for a DM).
    pub const fn new(guild: Option<GuildId>, channel: ChannelId, message: MessageId) -> Self {
        Self {
            guild,
            channel,
            message,
        }
    }

    /// Parses a message link; `None` for anything else (see the
    /// [type docs](Self) for the accepted forms).
    pub fn parse(text: &str) -> Option<Self> {
        Self::read(text, IdForm::Written)
    }

    /// Reads a link whose IDs have the form `form`.
    fn read(text: &str, form: IdForm) -> Option<Self> {
        let text = text
            .strip_prefix('<')
            .and_then(|inner| inner.strip_suffix('>'))
            .unwrap_or(text);
        let rest = text
            .strip_prefix("https://")
            .or_else(|| text.strip_prefix("http://"))?;
        let (host, path) = rest.split_once('/')?;
        if !HOSTS.iter().any(|known| host.eq_ignore_ascii_case(known)) {
            return None;
        }
        let path = path.strip_prefix("channels/")?;
        let path = path.strip_suffix('/').unwrap_or(path);
        let mut parts = path.split('/');
        let (guild, channel, message) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let guild = match guild {
            "@me" => None,
            guild => Some(form.read(guild)?),
        };
        Some(Self {
            guild,
            channel: form.read(channel)?,
            message: form.read(message)?,
        })
    }

    /// The server the message is in; `None` for a message in a DM.
    pub const fn guild_id(&self) -> Option<GuildId> {
        self.guild
    }

    /// The channel (or thread) the message is in.
    pub const fn channel_id(&self) -> ChannelId {
        self.channel
    }

    /// The message.
    pub const fn message_id(&self) -> MessageId {
        self.message
    }
}

/// The link as the Discord client writes it, on `discord.com`.
impl fmt::Display for MessageLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("https://discord.com/channels/")?;
        match self.guild {
            Some(guild) => write!(f, "{guild}")?,
            None => f.write_str("@me")?,
        }
        write!(f, "/{}/{}", self.channel, self.message)
    }
}

impl FromArg for MessageLink {
    const EXPECTED: &'static str = "a message link";

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        Self::parse(text).ok_or(ArgErrorKind::Invalid {
            expected: Self::EXPECTED,
        })
    }
}

/// Reads a link as [`MessageLink::parse`] does.
impl FromStr for MessageLink {
    type Err = ArgError;

    fn from_str(text: &str) -> Result<Self, ArgError> {
        Self::from_arg(text).map_err(|kind| ArgError::new(None, kind, Some(text)))
    }
}

/// Written as the text of the link.
impl Serialize for MessageLink {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Read from the text of the link.
impl<'de> Deserialize<'de> for MessageLink {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = Str::deserialize(deserializer)?;
        Self::read(&text, IdForm::Saved)
            .ok_or_else(|| D::Error::custom(format!("expected a message link, got `{text}`")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_link_reads_back_the_same() {
        let id = |id| Id::<crate::id::marker::GenericMarker>::new(id).unwrap();
        for guild in [Some(id(1).cast()), None] {
            let link = MessageLink::new(guild, id(2).cast(), id(3).cast());
            let json = serde_json::to_string(&link).unwrap();
            assert_eq!(serde_json::from_str::<MessageLink>(&json).unwrap(), link);
        }
        assert!(serde_json::from_str::<MessageLink>("\"rda.rs\"").is_err());
        let error = "rda.rs".parse::<MessageLink>().unwrap_err();
        assert_eq!(error.to_string(), "expected a message link, got `rda.rs`");
    }

    const IDS: &str = "81384788765712384/381880193700069377/806164913558781963";

    #[test]
    fn every_client_host_and_wrapping_is_accepted() {
        for host in HOSTS {
            let link = format!("https://{host}/channels/{IDS}");
            assert!(MessageLink::parse(&link).is_some(), "{link}");
        }
        let expected = MessageLink::parse(&format!("https://discord.com/channels/{IDS}"));
        for text in [
            format!("<https://discord.com/channels/{IDS}>"),
            format!("http://discord.com/channels/{IDS}/"),
            format!("https://Discord.com/channels/{IDS}"),
        ] {
            assert_eq!(MessageLink::parse(&text), expected, "{text}");
        }
    }

    #[test]
    fn other_text_is_refused() {
        for text in [
            "https://discord.com/channels/81384788765712384/381880193700069377",
            "https://discord.com/channels/@me/381880193700069377/1",
            "https://discord.com/channels/1/2/3",
            "https://discord.gg/abc",
            "https://evil.com/discord.com/channels/81384788765712384/381880193700069377/806164913558781963",
            "discord.com/channels/81384788765712384/381880193700069377/806164913558781963",
            "https://discord.com/channels/81384788765712384/381880193700069377/806164913558781963/9",
            "<https://discord.com/channels/81384788765712384/381880193700069377/806164913558781963",
            "",
        ] {
            assert_eq!(MessageLink::parse(text), None, "{text}");
        }
        let error = MessageLink::from_arg("abc").unwrap_err();
        assert_eq!(
            error,
            ArgErrorKind::Invalid {
                expected: "a message link"
            }
        );
    }

    #[test]
    fn display_round_trips() {
        let link = MessageLink::parse(&format!("https://ptb.discord.com/channels/{IDS}")).unwrap();
        assert_eq!(MessageLink::parse(&link.to_string()), Some(link));
        let dm = MessageLink::new(None, link.channel_id(), link.message_id());
        assert!(dm.to_string().contains("/channels/@me/"));
        assert_eq!(MessageLink::parse(&dm.to_string()), Some(dm));
    }
}

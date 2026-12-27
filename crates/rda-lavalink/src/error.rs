//! The error type of the Lavalink client.

use std::fmt;

use rda_http::transport::{TransportError, TransportErrorKind};
use rda_model::gateway::voice::VoiceSendError;
use rda_model::id::GuildId;

/// A Lavalink request or player command failed.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The HTTP request to the node failed: it could not connect, timed
    /// out or broke off.
    Transport(TransportError),
    /// The node answered with an error status.
    #[non_exhaustive]
    Status {
        /// The HTTP status.
        status: u16,
        /// The node's message, when it sent one.
        message: String,
    },
    /// The node's answer could not be read.
    Decode(serde_json::Error),
    /// The node has no session yet (it is connecting or reconnecting), so
    /// it cannot take player commands. Try again shortly.
    NoSession,
    /// No node is connected; check that the Lavalink servers run and the
    /// addresses and passwords are right.
    NoNodes,
    /// No player exists for the guild; [`join`](crate::Lavalink::join) a
    /// voice channel first.
    #[non_exhaustive]
    NoPlayer {
        /// The guild.
        guild: GuildId,
    },
    /// Discord did not send the voice connection details in time after a
    /// join: the bot may lack the Connect permission, the channel may be
    /// full, or the shard was disconnected.
    #[non_exhaustive]
    VoiceTimeout {
        /// The guild.
        guild: GuildId,
    },
    /// The voice state could not be sent to Discord.
    Voice(VoiceSendError),
    /// The Lavalink client is not attached to a running Discord client, so
    /// it cannot join channels.
    NotAttached,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transport(error) => {
                let what = match error.kind() {
                    TransportErrorKind::Connect => {
                        "could not connect to the Lavalink node; check that it runs and its address"
                    }
                    TransportErrorKind::Timeout => "the request to the Lavalink node timed out",
                    TransportErrorKind::BodyTooLarge => {
                        "the Lavalink node's answer was larger than the body limit"
                    }
                    _ => "the HTTP exchange with the Lavalink node failed",
                };
                f.write_str(what)?;
                if let Some(source) = std::error::Error::source(error) {
                    write!(f, ": {source}")?;
                }
                Ok(())
            }
            Self::Status { status: 401, .. } | Self::Status { status: 403, .. } => f.write_str(
                "the Lavalink node rejected the password; use the one in its application.yml",
            ),
            Self::Status { status, message } if message.is_empty() => {
                write!(f, "the Lavalink node answered with status {status}")
            }
            Self::Status { status, message } => {
                write!(
                    f,
                    "the Lavalink node answered with status {status}: {message}"
                )
            }
            Self::Decode(error) => write!(
                f,
                "the Lavalink node's answer could not be read ({error}); check that it runs Lavalink v4"
            ),
            Self::NoSession => f.write_str(
                "the Lavalink node is not connected yet, so it cannot take player commands; try \
                 again shortly",
            ),
            Self::NoNodes => f.write_str(
                "no Lavalink node is connected; check that the servers run and their addresses \
                 and passwords",
            ),
            Self::NoPlayer { guild } => write!(
                f,
                "there is no player in guild {guild}; join a voice channel first"
            ),
            Self::VoiceTimeout { guild } => write!(
                f,
                "Discord sent no voice connection for guild {guild} in time; check that the bot \
                 may connect to the channel and that the channel is not full"
            ),
            Self::Voice(error) => error.fmt(f),
            Self::NotAttached => f.write_str(
                "the Lavalink client is not attached to a running Discord client; add it to the \
                 client builder and start the client before joining channels",
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            Self::Decode(error) => Some(error),
            Self::Voice(error) => Some(error),
            _ => None,
        }
    }
}

impl From<TransportError> for Error {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::Decode(error)
    }
}

impl From<VoiceSendError> for Error {
    fn from(error: VoiceSendError) -> Self {
        Self::Voice(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_say_what_to_do() {
        let wrong_password = Error::Status {
            status: 401,
            message: String::new(),
        };
        assert!(wrong_password.to_string().contains("password"));
        let missing = Error::Status {
            status: 404,
            message: "Session not found".into(),
        };
        assert!(missing.to_string().ends_with("Session not found"));
        let connect = Error::from(TransportError::new(TransportErrorKind::Connect, None));
        assert!(connect.to_string().contains("check that it runs"));
    }
}

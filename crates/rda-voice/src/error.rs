//! Why a call ended, and the errors of joining.

use std::fmt;

use rda_model::gateway::voice::VoiceSendError;
use rda_model::id::GuildId;

/// Why a call's voice connection ended for good.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DisconnectReason {
    /// The bot left: [`Call::leave`](crate::Call::leave) or
    /// [`Voice::leave`](crate::Voice::leave).
    Left,
    /// The bot was disconnected from the channel (by a member, or because
    /// its main gateway session dropped): its voice state shows no channel
    /// although it did not leave, or the voice server closed with 4014 and
    /// no new voice server followed.
    Kicked,
    /// The call was terminated, for example because the channel was
    /// deleted: close code 4022 with no new voice server.
    CallTerminated,
    /// Discord disconnected the bot for exceeding a rate limit (4021).
    /// Joining again is up to the caller.
    RateLimited,
    /// The voice server refused the token (4004). A new join gets fresh
    /// credentials from the main gateway.
    AuthenticationFailed,
    /// The channel requires end-to-end encryption with the DAVE protocol
    /// (4017). Builds with the `dave` feature (the default) support DAVE
    /// and do not see this reason; without the feature, enable it.
    DaveRequired,
    /// The voice server was not found (4011) and no new one was assigned in
    /// time.
    ServerNotFound,
    /// The voice server offered no encryption mode this crate supports.
    UnsupportedEncryption,
    /// The voice server closed the connection because of a protocol error
    /// on our side (4001, 4002, 4003, 4005, 4012, 4016, 4020). This is a
    /// bug in this crate; please report it with the code.
    #[non_exhaustive]
    Protocol {
        /// The close code.
        code: u16,
    },
    /// The voice server could not be reached, or the connection kept
    /// failing after several attempts.
    Unreachable,
    /// The voice server did not answer over UDP, which carries the audio,
    /// although its websocket did. Outgoing UDP is blocked where the bot
    /// runs: allow it in the firewall, or in the settings of the container
    /// or the hosting service.
    NoUdp,
    /// The shard that serves the guild stopped for good.
    ShardClosed,
    /// Nobody else was in the channel for the time set with
    /// [`VoiceBuilder::leave_when_empty`](crate::VoiceBuilder::leave_when_empty).
    Empty,
}

impl fmt::Display for DisconnectReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Left => f.write_str("the bot left the voice channel"),
            Self::Kicked => f.write_str("the bot was disconnected from the voice channel"),
            Self::CallTerminated => {
                f.write_str("the call was terminated (the channel may have been deleted)")
            }
            Self::RateLimited => {
                f.write_str("Discord disconnected the bot for exceeding a voice rate limit")
            }
            Self::AuthenticationFailed => f.write_str(
                "the voice server refused the session token; join again for fresh credentials",
            ),
            Self::DaveRequired => f.write_str(
                "the channel requires end-to-end encryption (DAVE); enable the `dave` feature \
                 of rda-voice",
            ),
            Self::ServerNotFound => {
                f.write_str("no voice server was assigned to the guild in time")
            }
            Self::UnsupportedEncryption => {
                f.write_str("the voice server offered no supported encryption mode")
            }
            Self::Protocol { code } => write!(
                f,
                "the voice server closed the connection with code {code} because of a protocol \
                 error; this is a bug in rda-voice, please report it"
            ),
            Self::Unreachable => f.write_str("the voice server could not be reached"),
            Self::NoUdp => f.write_str(
                "the voice server did not answer over UDP; allow outgoing UDP connections where \
                 the bot runs",
            ),
            Self::ShardClosed => f.write_str("the shard serving the guild stopped"),
            Self::Empty => f.write_str("the bot left because nobody else was in the channel"),
        }
    }
}

/// An error of [`Voice::join`](crate::Voice::join) and
/// [`Voice::leave`](crate::Voice::leave).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VoiceError {
    /// The voice manager has no way to send voice states yet: it was not
    /// given to a running client (`ClientBuilder::voice` in `rda`), or the client has not started.
    NotAttached,
    /// The voice state could not be sent on the main gateway.
    Send(VoiceSendError),
    /// Discord did not answer the join, or the voice connection was not
    /// ready, within the join timeout. The bot leaves the channel again.
    /// A full channel (without `MOVE_MEMBERS`) or missing `CONNECT`
    /// permission are common causes: Discord sends no answer then.
    #[non_exhaustive]
    Timeout {
        /// The guild.
        guild: GuildId,
    },
    /// Discord let the bot join, but the voice server did not answer over
    /// UDP within the join timeout, so there is no way for the audio.
    /// Outgoing UDP is blocked where the bot runs: allow it in the
    /// firewall, or in the settings of the container or the hosting service.
    #[non_exhaustive]
    NoUdp {
        /// The guild.
        guild: GuildId,
    },
    /// The connection ended while joining.
    #[non_exhaustive]
    Disconnected {
        /// The guild.
        guild: GuildId,
        /// Why.
        reason: DisconnectReason,
    },
}

impl fmt::Display for VoiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotAttached => f.write_str(
                "the voice manager is not connected to a running client; add it with \
                 `.voice(..)` on the client builder (or `ClientBuilder::voice_connector`) and \
                 start the client first",
            ),
            Self::Send(error) => write!(f, "could not join voice: {error}"),
            Self::Timeout { guild } => write!(
                f,
                "joining voice in guild {guild} timed out; check that the bot may connect to the \
                 channel and that the channel is not full"
            ),
            Self::NoUdp { guild } => write!(
                f,
                "the voice server of guild {guild} did not answer over UDP; allow outgoing UDP \
                 connections where the bot runs (firewall, container or hosting service)"
            ),
            Self::Disconnected { guild, reason } => {
                write!(f, "the voice connection in guild {guild} ended: {reason}")
            }
        }
    }
}

impl std::error::Error for VoiceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Send(error) => Some(error),
            _ => None,
        }
    }
}

impl From<VoiceSendError> for VoiceError {
    fn from(error: VoiceSendError) -> Self {
        Self::Send(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_say_what_to_do() {
        let guild = GuildId::new(7).unwrap();
        assert!(
            VoiceError::NotAttached
                .to_string()
                .contains("start the client")
        );
        assert!(
            VoiceError::Timeout { guild }
                .to_string()
                .contains("guild 7")
        );
        let dave = VoiceError::Disconnected {
            guild,
            reason: DisconnectReason::DaveRequired,
        };
        assert!(dave.to_string().contains("DAVE"));
        assert!(
            DisconnectReason::Protocol { code: 4016 }
                .to_string()
                .contains("4016")
        );
    }
}

/// Why [`Call::verification_code`](crate::Call::verification_code) found
/// no code.
#[cfg(feature = "dave")]
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum VerificationError {
    /// The call has no voice session right now (it is connecting,
    /// reconnecting or has ended).
    NotConnected,
    /// The call is not end-to-end encrypted (yet): it uses no DAVE, or the
    /// bot is not in the call's MLS group at the moment, for example
    /// while it is the only member or is being added again.
    NotEncrypted,
    /// The user is not a member of the call's MLS group: not in the call,
    /// or not added to the group yet.
    NotInGroup,
    /// Computing the code failed; the message says why.
    Failed(String),
}

#[cfg(feature = "dave")]
impl fmt::Display for VerificationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotConnected => f.write_str("the call has no voice session right now; try again once it is connected"),
            Self::NotEncrypted => f.write_str(
                "the call is not end-to-end encrypted at the moment, so there is nothing to verify",
            ),
            Self::NotInGroup => f.write_str(
                "the user is not in the call's end-to-end encryption group (not in the call, or not added yet)",
            ),
            Self::Failed(error) => write!(f, "the verification code could not be computed: {error}"),
        }
    }
}

#[cfg(feature = "dave")]
impl std::error::Error for VerificationError {}

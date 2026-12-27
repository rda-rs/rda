//! The outgoing command limit of one connection.
//!
//! Discord allows 120 gateway commands per connection in any 60 seconds and
//! closes the connection (code 4008) when it is exceeded. Heartbeats must
//! always get through, so part of the window is reserved for them, one slot
//! for IDENTIFY or RESUME, and two as a margin; user commands (presence,
//! voice state, member requests) get the rest.

use std::collections::VecDeque;
use std::fmt;
use std::time::Duration;

use rda_base::time::Mono;

/// Commands allowed per window and connection.
// discord: discord-api-docs developers/events/gateway.mdx, "Rate Limiting":
// 120 gateway events per connection every 60 seconds.
pub const COMMANDS_PER_WINDOW: u32 = 120;

/// The length of the sliding window.
pub const WINDOW: Duration = Duration::from_secs(60);

/// The largest payload Discord accepts; a larger one closes the connection
/// with a decode error.
// discord: discord-api-docs developers/events/gateway.mdx, "Sending Events":
// payloads must not exceed 4096 bytes.
pub const MAX_PAYLOAD: usize = 4096;

/// At most this many heartbeats are reserved, whatever interval the gateway
/// sends, so a bogus tiny interval cannot starve every other command.
const MAX_RESERVED_HEARTBEATS: u32 = 10;

/// Slots kept back for IDENTIFY or RESUME.
const SESSION_RESERVE: u32 = 1;

/// Slots kept back as a margin.
const MARGIN: u32 = 2;

/// Who is sending, which decides how much of the window it may use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Sender {
    /// A heartbeat: may use the whole window.
    Heartbeat,
    /// IDENTIFY or RESUME: everything except the heartbeat reserve.
    Session,
    /// Any other command: the rest.
    User,
}

/// A gateway command (presence, voice state, member request) could not be
/// sent to a shard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GatewayCommandError {
    /// The serialized command is larger than [`MAX_PAYLOAD`] bytes.
    #[non_exhaustive]
    PayloadTooLarge {
        /// Its size in bytes.
        size: usize,
    },
    /// The sender's share of the window is used up until `retry_at`.
    #[non_exhaustive]
    RateLimited {
        /// When a slot frees up.
        retry_at: Mono,
    },
    /// The shard has no connected session: it is connecting, reconnecting
    /// or waiting to. Send the command again once it is connected.
    SessionInactive,
    /// Too many commands already wait for the shard's outgoing limit.
    QueueFull,
    /// The shard has stopped (or was never started).
    ShardStopped,
    /// Not possible for a shard of another process: only presence updates,
    /// voice state updates and requests for members, channel info and
    /// soundboard sounds are forwarded to it, and what is left of its limit
    /// is not known here.
    Unsupported,
    /// The command could not be handed to the process that runs the shard,
    /// because the broker between them cannot be reached. Try again later.
    Unavailable,
    /// The opcode belongs to the shard itself (heartbeat, IDENTIFY,
    /// RESUME): sending it from outside would break the session.
    #[non_exhaustive]
    ReservedOpcode {
        /// The refused opcode.
        opcode: u8,
    },
    /// The data of a raw command cannot be written as JSON, for example a
    /// map whose keys are not strings.
    NotSerializable,
}

impl fmt::Display for GatewayCommandError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PayloadTooLarge { size } => write!(
                f,
                "the gateway command is {size} bytes, more than Discord's limit of {MAX_PAYLOAD}; send less data per command"
            ),
            Self::RateLimited { .. } => f.write_str(
                "too many gateway commands on this connection; at most 120 per minute are allowed",
            ),
            Self::SessionInactive => f.write_str(
                "the shard is not connected to the gateway right now; try again once it is",
            ),
            Self::QueueFull => f.write_str(
                "too many gateway commands are waiting for this shard; send fewer at once",
            ),
            Self::ShardStopped => f.write_str("the shard is not running; start the client first"),
            Self::Unsupported => f.write_str(
                "the shard runs in a gateway process, which takes only presence updates, voice \
                 state updates and requests for members, channel info and soundboard sounds",
            ),
            Self::Unavailable => f.write_str(
                "the broker to the gateway process cannot be reached; the command was not sent, \
                 try again later",
            ),
            Self::ReservedOpcode { opcode } => write!(
                f,
                "the shard sends opcode {opcode} itself; heartbeats, IDENTIFY and RESUME cannot \
                 be sent as commands"
            ),
            Self::NotSerializable => f.write_str(
                "the data of the gateway command cannot be written as JSON; use a struct, or a \
                 map with string keys",
            ),
        }
    }
}

impl std::error::Error for GatewayCommandError {}

/// Checks a serialized command against [`MAX_PAYLOAD`].
///
/// # Errors
///
/// [`GatewayCommandError::PayloadTooLarge`] when it is too large.
pub fn check_size(payload: &[u8]) -> Result<(), GatewayCommandError> {
    if payload.len() > MAX_PAYLOAD {
        Err(GatewayCommandError::PayloadTooLarge {
            size: payload.len(),
        })
    } else {
        Ok(())
    }
}

/// The send times of one connection's recent commands.
#[derive(Clone, Debug)]
pub struct Outbound {
    sent: VecDeque<Mono>,
    heartbeat_reserve: u32,
}

impl Outbound {
    /// A limiter for a connection whose heartbeat interval is `interval`.
    pub fn new(interval: Duration) -> Self {
        Self {
            sent: VecDeque::with_capacity(COMMANDS_PER_WINDOW as usize),
            heartbeat_reserve: heartbeat_reserve(interval),
        }
    }

    /// How many slots `sender` may use in a window.
    pub fn share(&self, sender: Sender) -> u32 {
        match sender {
            Sender::Heartbeat => COMMANDS_PER_WINDOW,
            Sender::Session => COMMANDS_PER_WINDOW - self.heartbeat_reserve,
            Sender::User => COMMANDS_PER_WINDOW - self.heartbeat_reserve - SESSION_RESERVE - MARGIN,
        }
    }

    /// Takes a slot for `sender` at `now`.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::RateLimited`] when its share is used up.
    pub fn try_acquire(&mut self, sender: Sender, now: Mono) -> Result<(), GatewayCommandError> {
        while let Some(first) = self.sent.front() {
            if now.saturating_duration_since(*first) >= WINDOW {
                self.sent.pop_front();
            } else {
                break;
            }
        }
        let share = self.share(sender) as usize;
        if self.sent.len() >= share {
            // The slot that frees up first for this share.
            let index = self.sent.len() - share;
            let retry_at = self.sent[index].saturating_add(WINDOW);
            return Err(GatewayCommandError::RateLimited { retry_at });
        }
        self.sent.push_back(now);
        Ok(())
    }

    /// How many more commands `sender` may send at `now`, before
    /// [`try_acquire`](Self::try_acquire) refuses it.
    pub fn left(&self, sender: Sender, now: Mono) -> u32 {
        let recent = self
            .sent
            .iter()
            .filter(|sent| now.saturating_duration_since(**sent) < WINDOW)
            .count();
        let recent = u32::try_from(recent).unwrap_or(u32::MAX);
        self.share(sender).saturating_sub(recent)
    }

    /// Gives back the last slot taken, for a command whose write failed.
    pub fn refund(&mut self) {
        self.sent.pop_back();
    }
}

fn heartbeat_reserve(interval: Duration) -> u32 {
    let millis = interval.as_millis().max(1);
    let per_window = WINDOW.as_millis().div_ceil(millis);
    u32::try_from(per_window + 1)
        .unwrap_or(u32::MAX)
        .min(MAX_RESERVED_HEARTBEATS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(ms: u64) -> Mono {
        Mono::from_nanos(ms * 1_000_000)
    }

    #[test]
    fn shares_follow_the_heartbeat_interval() {
        let limiter = Outbound::new(Duration::from_millis(41_250));
        // ceil(60 / 41.25) + 1 = 3 heartbeats reserved.
        assert_eq!(limiter.share(Sender::Session), 117);
        assert_eq!(limiter.share(Sender::User), 114);
        let tiny = Outbound::new(Duration::from_millis(1));
        assert_eq!(
            tiny.share(Sender::Session),
            110,
            "at most ten heartbeats are reserved"
        );
    }

    #[test]
    fn user_commands_cannot_take_the_reserved_slots() {
        let mut limiter = Outbound::new(Duration::from_millis(41_250));
        for i in 0..114 {
            limiter.try_acquire(Sender::User, at(i)).unwrap();
        }
        assert_eq!(
            limiter.try_acquire(Sender::User, at(200)),
            Err(GatewayCommandError::RateLimited {
                retry_at: at(60_000)
            })
        );
        limiter.try_acquire(Sender::Session, at(201)).unwrap();
        for _ in 0..5 {
            limiter.try_acquire(Sender::Heartbeat, at(202)).unwrap();
        }
        assert!(
            limiter.try_acquire(Sender::Heartbeat, at(203)).is_err(),
            "120 in total"
        );
        // The first command leaves the window after 60 s.
        limiter.try_acquire(Sender::Heartbeat, at(60_000)).unwrap();
    }

    #[test]
    fn what_is_left_leaves_out_the_reserve_and_old_commands() {
        let mut limiter = Outbound::new(Duration::from_millis(41_250));
        assert_eq!(limiter.left(Sender::User, at(0)), 114);
        for i in 0..114 {
            assert_eq!(limiter.left(Sender::User, at(i)), 114 - i as u32);
            limiter.try_acquire(Sender::User, at(i)).unwrap();
        }
        assert_eq!(limiter.left(Sender::User, at(200)), 0);
        assert_eq!(limiter.left(Sender::Session, at(200)), 3);
        assert_eq!(limiter.left(Sender::User, at(60_004)), 5);
    }

    #[test]
    fn refunds_and_size_checks() {
        let mut limiter = Outbound::new(Duration::from_secs(40));
        limiter.try_acquire(Sender::User, at(0)).unwrap();
        limiter.refund();
        for i in 0..limiter.share(Sender::User) {
            limiter.try_acquire(Sender::User, at(u64::from(i))).unwrap();
        }
        assert!(check_size(&[b'x'; MAX_PAYLOAD]).is_ok());
        assert_eq!(
            check_size(&[b'x'; MAX_PAYLOAD + 1]),
            Err(GatewayCommandError::PayloadTooLarge {
                size: MAX_PAYLOAD + 1
            })
        );
    }
}

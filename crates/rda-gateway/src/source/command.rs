//! Gateway commands from workers to the process that runs the shards.
//!
//! A worker has no gateway connection, yet a bot changes its presence,
//! requests guild members and joins voice channels through one. In a split
//! deployment these commands travel the other way through the broker: the
//! worker publishes each as a [`ShardCommand`] to the shard's command
//! channel, and the gateway process sends it on the shard, within the
//! connection's outgoing limit like any command of its own. The answers
//! (`GUILD_MEMBERS_CHUNK`, `VOICE_STATE_UPDATE`, ...) come back as events
//! through the event stream.
//!
//! On the worker, [`remote_shards`] makes ordinary
//! [`ShardHandle`]s whose commands go to a [`CommandSink`], so code written
//! for shards in the same process (`set_presence`, `request_members`,
//! voice) works unchanged. On the gateway process, [`decode`] reads a
//! command back and [`deliver`] sends it on the shard's handle.
//!
//! Only presence updates (opcode 3), voice state updates (opcode 4) and
//! requests for members (opcode 8), soundboard sounds (opcode 31) and
//! channel information (opcode 43) are forwarded; the gateway process
//! refuses anything else, so a worker can never make it identify, resume or
//! heartbeat. Commands are signed with the same [`EnvelopeKeys`] as
//! envelopes, under a different leading byte, so neither can be passed off
//! as the other.

use std::fmt;
use std::future::{Future, poll_fn};
use std::sync::Arc;
use std::task::Poll;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};
use rda_model::id::GuildId;
use rda_rt::tokio::Cancellation;
use serde_json::Value;

use super::codec::{self, DecodeError, EnvelopeKeys, FLAG_MAC, Reader};
use crate::shard::command::{BotPresence, voice_state_from_payload};
use crate::shard::control::{self, CommandKind as Queued, Request, ShardControl, ShardHandle};
use crate::shard::outbound::{GatewayCommandError, check_size};

/// The leading byte of an encoded command: a different value from an
/// envelope's version byte, so a signed envelope never decodes as a
/// command or the other way round.
const TAG: u8 = 0xC1;
/// No reply partition (`u32::MAX` on the wire).
const NO_PARTITION: u32 = u32::MAX;

/// What a [`ShardCommand`] asks the shard to do, from its opcode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CommandKind {
    /// Opcode 3: change the bot's presence on the shard.
    Presence,
    /// Opcode 4: join, move or leave a voice channel.
    VoiceState,
    /// Opcode 8: request guild members; answered by `GUILD_MEMBERS_CHUNK`
    /// events carrying the request's nonce.
    RequestMembers,
    /// Opcode 31: request the soundboard sounds of guilds; answered by a
    /// `SOUNDBOARD_SOUNDS` event per guild.
    RequestSoundboardSounds,
    /// Opcode 43: request the voice status and call start of a guild's
    /// channels; answered by a `CHANNEL_INFO` event.
    RequestChannelInfo,
}

impl CommandKind {
    /// The kind of a serialized command with opcode `op`; `None` for an
    /// opcode a worker may not send.
    // discord: discord-api-docs developers/topics/opcodes-and-status-codes.mdx,
    // "Gateway Opcodes": 3 Presence Update, 4 Voice State Update, 8 Request
    // Guild Members, 31 Request Soundboard Sounds, 43 Request Channel Info.
    pub fn from_opcode(op: u8) -> Option<Self> {
        match op {
            3 => Some(Self::Presence),
            4 => Some(Self::VoiceState),
            8 => Some(Self::RequestMembers),
            31 => Some(Self::RequestSoundboardSounds),
            43 => Some(Self::RequestChannelInfo),
            _ => None,
        }
    }

    /// The command's gateway opcode.
    pub fn opcode(self) -> u8 {
        match self {
            Self::Presence => 3,
            Self::VoiceState => 4,
            Self::RequestMembers => 8,
            Self::RequestSoundboardSounds => 31,
            Self::RequestChannelInfo => 43,
        }
    }

    fn byte(self) -> u8 {
        self.opcode()
    }
}

/// One gateway command on its way from a worker to the shard that sends
/// it.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ShardCommand {
    /// The shard to send it on.
    pub shard: u32,
    /// What it does; always matches the payload's opcode.
    pub kind: CommandKind,
    /// The serialized gateway command, `{"op":..,"d":..}`, at most 4096
    /// bytes.
    pub payload: Bytes,
    /// When the worker sent it (the worker's wall clock). The gateway
    /// process drops one that waited over a minute, except a presence update.
    pub sent_at: Wall,
    /// For a member request: the partition the answer's chunks should be
    /// published to, one the requesting worker reads, instead of the
    /// guild's. `None` publishes them as usual.
    pub reply_partition: Option<u32>,
}

impl ShardCommand {
    /// The serialized command `payload` for `shard`, sent at `sent_at`.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::PayloadTooLarge`] for a payload over 4096 bytes;
    /// [`GatewayCommandError::Unsupported`] when it is not a JSON object whose
    /// `op` is 3, 4, 8, 31 or 43.
    pub fn new(shard: u32, payload: Bytes, sent_at: Wall) -> Result<Self, GatewayCommandError> {
        check_size(&payload)?;
        let kind = parse(&payload)
            .and_then(|value| value.get("op").and_then(Value::as_u64))
            .and_then(|op| u8::try_from(op).ok())
            .and_then(CommandKind::from_opcode)
            .ok_or(GatewayCommandError::Unsupported)?;
        Ok(Self {
            shard,
            kind,
            payload,
            sent_at,
            reply_partition: None,
        })
    }

    /// Asks for a member request's chunks in `partition`.
    #[must_use]
    pub fn reply_partition(mut self, partition: u32) -> Self {
        self.reply_partition = Some(partition);
        self
    }

    /// The guild a voice state, member or channel information request is
    /// for.
    pub fn guild_id(&self) -> Option<GuildId> {
        let value = parse(&self.payload)?;
        let guild = value.get("d")?.get("guild_id")?;
        guild
            .as_str()
            .and_then(|id| id.parse().ok())
            .or_else(|| GuildId::new(guild.as_u64()?))
    }

    /// A member request's nonce, the one its chunks carry.
    pub fn nonce(&self) -> Option<String> {
        if self.kind != CommandKind::RequestMembers {
            return None;
        }
        let value = parse(&self.payload)?;
        value
            .get("d")?
            .get("nonce")?
            .as_str()
            .map(ToOwned::to_owned)
    }
}

impl fmt::Debug for ShardCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The payload may hold a presence text or user IDs; its size is
        // enough here.
        f.debug_struct("ShardCommand")
            .field("shard", &self.shard)
            .field("kind", &self.kind)
            .field("bytes", &self.payload.len())
            .field("reply_partition", &self.reply_partition)
            .finish_non_exhaustive()
    }
}

fn parse(payload: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(payload)
        .ok()
        .filter(Value::is_object)
}

/// Writes `command`, signed with the signing key of `keys` when given.
pub fn encode(command: &ShardCommand, keys: Option<&EnvelopeKeys>) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + command.payload.len());
    out.push(TAG);
    out.push(if keys.is_some() { FLAG_MAC } else { 0 });
    out.push(command.kind.byte());
    out.extend_from_slice(&command.shard.to_be_bytes());
    out.extend_from_slice(&command.sent_at.as_unix_millis().to_be_bytes());
    out.extend_from_slice(
        &command
            .reply_partition
            .unwrap_or(NO_PARTITION)
            .to_be_bytes(),
    );
    // At most 4096 bytes, checked when the command was made.
    let len = u32::try_from(command.payload.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&command.payload);
    if let Some(keys) = keys {
        codec::sign(&mut out, keys);
    }
    out
}

/// Reads a command written by [`encode`]. With `keys`, it must carry a
/// valid MAC under one of them. The payload is checked again (size and
/// opcode), so a command that decodes is one a shard may send.
///
/// # Errors
///
/// [`DecodeError`] says why the bytes are not a usable command.
pub fn decode(bytes: &[u8], keys: Option<&EnvelopeKeys>) -> Result<ShardCommand, DecodeError> {
    let mut reader = Reader::new(bytes);
    let tag = reader.u8()?;
    if tag != TAG {
        return Err(DecodeError::Version(tag));
    }
    let flags = reader.u8()?;
    let kind = reader.u8()?;
    let shard = u32::from_be_bytes(reader.array()?);
    let sent_at = Wall::from_unix_millis(i64::from_be_bytes(reader.array()?));
    let reply_partition = match u32::from_be_bytes(reader.array()?) {
        NO_PARTITION => None,
        partition => Some(partition),
    };
    let len = u32::from_be_bytes(reader.array()?) as usize;
    let payload = Bytes::copy_from_slice(reader.take(len)?);
    codec::verify(&mut reader, flags & FLAG_MAC != 0, keys)?;
    let command = ShardCommand::new(shard, payload, sent_at).map_err(|_| DecodeError::Malformed)?;
    if command.kind.byte() != kind {
        return Err(DecodeError::Malformed);
    }
    Ok(ShardCommand {
        reply_partition,
        ..command
    })
}

/// Where a worker's gateway commands go: the broker's command channel of
/// each shard.
pub trait CommandSink: Send + Sync + 'static {
    /// How many shards the gateway processes run in total, once one of
    /// them has said so; `None` before (or while the broker cannot be
    /// reached).
    fn shard_count(&self) -> BoxFuture<'_, Option<u32>>;

    /// Publishes `command` to its shard's command channel. Completes once
    /// the broker stored it; the gateway process sends it later.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::Unavailable`] when the broker cannot be reached.
    fn send(&self, command: ShardCommand) -> BoxFuture<'_, Result<(), GatewayCommandError>>;
}

/// Handles for the `total` shards of the gateway processes whose commands
/// go to `sink`, and the future that forwards them: run it until `cancel`
/// fires (the handles then report their shards as stopped).
///
/// Commands of one shard are forwarded in order, one at a time. A handle's
/// `set_presence`, `request_members` and `update_voice_state` complete
/// when the broker stored the command, not when the shard sent it.
/// Reconnect requests are not forwarded: a worker does not run the shards,
/// so [`ShardHandle::reconnect`] on these handles does nothing.
pub fn remote_shards(
    total: u32,
    sink: Arc<dyn CommandSink>,
    clock: Arc<dyn Clock>,
    cancel: Cancellation,
) -> (Vec<ShardHandle>, impl Future<Output = ()> + Send + 'static) {
    let (handles, mut controls): (Vec<ShardHandle>, Vec<Option<ShardControl>>) = (0..total)
        .map(|_| {
            let (handle, control) = control::channel();
            (handle, Some(control))
        })
        .unzip();
    let forwarding = async move {
        let mut next = 0;
        loop {
            let received = tokio::select! {
                () = cancel.cancelled() => return,
                received = poll_fn(|cx| poll_any(&mut controls, &mut next, cx)) => received,
            };
            let Some((shard, request)) = received else {
                // Every handle is gone.
                return;
            };
            let (kind, reply) = match request {
                Request::Command { kind, reply } => (kind, reply),
                Request::Reconnect(how) => {
                    tracing::warn!(
                        shard,
                        ?how,
                        "a worker cannot reconnect the gateway process's shards; ignored"
                    );
                    continue;
                }
                Request::CommandsLeft(reply) => {
                    let _ = reply.send(Err(GatewayCommandError::Unsupported));
                    continue;
                }
            };
            let payload = match kind {
                Queued::Presence(_, payload)
                | Queued::Voice(_, payload)
                | Queued::Send(payload) => payload,
            };
            let outcome = match ShardCommand::new(shard, payload, clock.wall()) {
                Ok(command) => tokio::select! {
                    () = cancel.cancelled() => Err(GatewayCommandError::ShardStopped),
                    sent = sink.send(command) => sent,
                },
                Err(error) => Err(error),
            };
            let _ = reply.send(outcome);
        }
    };
    (handles, forwarding)
}

/// The next request of any control, starting after the one served last so
/// no shard starves the others; `None` once every handle is gone.
fn poll_any(
    controls: &mut [Option<ShardControl>],
    next: &mut usize,
    cx: &mut std::task::Context<'_>,
) -> Poll<Option<(u32, Request)>> {
    let count = controls.len();
    let mut open = false;
    for step in 0..count {
        let index = (*next + step) % count;
        let Some(control) = &mut controls[index] else {
            continue;
        };
        match control.poll_recv(cx) {
            Poll::Ready(Some(request)) => {
                *next = (index + 1) % count;
                let shard = u32::try_from(index).unwrap_or(u32::MAX);
                return Poll::Ready(Some((shard, request)));
            }
            Poll::Ready(None) => controls[index] = None,
            Poll::Pending => open = true,
        }
    }
    if open {
        Poll::Pending
    } else {
        Poll::Ready(None)
    }
}

/// Sends `command` on `handle`, the shard it names, as if a handler of this
/// process had: a presence goes into the shard's presence slot (and becomes
/// the one it identifies with), a voice state is queued and also survives a
/// reconnect of the shard, and anything else waits for the outgoing limit.
///
/// # Errors
///
/// The [`GatewayCommandError`] the shard reports; [`GatewayCommandError::Unsupported`]
/// for a presence or voice state payload that does not read back as one.
pub async fn deliver(
    handle: &ShardHandle,
    command: ShardCommand,
) -> Result<(), GatewayCommandError> {
    let kind = match command.kind {
        CommandKind::Presence => {
            let presence = BotPresence::from_payload(&command.payload)
                .ok_or(GatewayCommandError::Unsupported)?;
            Queued::Presence(presence, command.payload)
        }
        CommandKind::VoiceState => {
            let state = voice_state_from_payload(&command.payload)
                .ok_or(GatewayCommandError::Unsupported)?;
            return handle.queue_voice_state(&state);
        }
        CommandKind::RequestMembers
        | CommandKind::RequestSoundboardSounds
        | CommandKind::RequestChannelInfo => Queued::Send(command.payload),
    };
    handle.command(kind).await
}

#[cfg(test)]
mod tests {
    use rda_model::gateway::PresenceStatus;
    use rda_model::gateway::voice::VoiceStateRequest;
    use rda_model::id::{ChannelId, GuildId};
    use rda_rt::tokio::RealClock;
    use tokio::sync::Mutex;

    use super::*;
    use crate::shard::command::{BotActivity, MemberRequest};

    fn keys(id: u32, fill: u8) -> EnvelopeKeys {
        EnvelopeKeys::new(id, [fill; 32]).unwrap()
    }

    fn members() -> ShardCommand {
        let request = MemberRequest::query(GuildId::new(41).unwrap(), "ab", 10).nonce("n-1");
        ShardCommand::new(3, request.payload().unwrap(), Wall::from_unix_millis(1_000))
            .unwrap()
            .reply_partition(17)
    }

    #[test]
    fn commands_round_trip_with_and_without_a_mac() {
        let command = members();
        assert_eq!(command.kind, CommandKind::RequestMembers);
        assert_eq!(command.guild_id(), GuildId::new(41));
        assert_eq!(command.nonce().as_deref(), Some("n-1"));
        assert_eq!(decode(&encode(&command, None), None).unwrap(), command);
        let signed = encode(&command, Some(&keys(1, 7)));
        assert_eq!(decode(&signed, Some(&keys(1, 7))).unwrap(), command);
        assert_eq!(
            decode(&signed, Some(&keys(1, 8))),
            Err(DecodeError::Unauthenticated)
        );
        assert_eq!(
            decode(&encode(&command, None), Some(&keys(1, 7))),
            Err(DecodeError::Unauthenticated),
            "unsigned commands are refused when keys are set"
        );
    }

    #[test]
    fn only_presence_voice_and_member_commands_are_accepted() {
        let at = Wall::UNIX_EPOCH;
        let identify = Bytes::from_static(br#"{"op":2,"d":{"token":"x"}}"#);
        assert_eq!(
            ShardCommand::new(0, identify, at),
            Err(GatewayCommandError::Unsupported)
        );
        assert_eq!(
            ShardCommand::new(0, Bytes::from_static(b"[3]"), at),
            Err(GatewayCommandError::Unsupported)
        );
        let voice = VoiceStateRequest::join(GuildId::new(5).unwrap(), ChannelId::new(6).unwrap());
        let voice = ShardCommand::new(
            0,
            crate::shard::command::voice_state_payload(&voice).unwrap(),
            at,
        )
        .unwrap();
        assert_eq!(voice.kind, CommandKind::VoiceState);
        assert_eq!(voice.guild_id(), GuildId::new(5));
        assert_eq!(voice.nonce(), None);
        // A forged kind byte that disagrees with the payload is refused.
        let mut bytes = encode(&voice, None);
        bytes[2] = 8;
        assert_eq!(decode(&bytes, None), Err(DecodeError::Malformed));
        // An envelope is not a command.
        assert_eq!(decode(&[1, 0, 0], None), Err(DecodeError::Version(1)));
    }

    struct Recorded(Mutex<Vec<ShardCommand>>);

    impl CommandSink for Recorded {
        fn shard_count(&self) -> BoxFuture<'_, Option<u32>> {
            Box::pin(async { Some(2) })
        }

        fn send(&self, command: ShardCommand) -> BoxFuture<'_, Result<(), GatewayCommandError>> {
            Box::pin(async move {
                self.0.lock().await.push(command);
                Ok(())
            })
        }
    }

    #[tokio::test]
    async fn remote_handles_forward_commands_to_the_sink() {
        let sink = Arc::new(Recorded(Mutex::new(Vec::new())));
        let cancel = Cancellation::new();
        let (handles, forwarding) =
            remote_shards(2, sink.clone(), Arc::new(RealClock::new()), cancel.clone());
        let running = tokio::spawn(forwarding);
        let presence =
            BotPresence::new(PresenceStatus::Idle).activity(BotActivity::watching("the logs"));
        handles[1].set_presence(presence.clone()).await.unwrap();
        let request = MemberRequest::all(GuildId::new(9).unwrap());
        handles[0].request_members(&request).await.unwrap();
        let sent = sink.0.lock().await.clone();
        assert_eq!(sent.len(), 2);
        assert_eq!((sent[0].shard, sent[0].kind), (1, CommandKind::Presence));
        assert_eq!(
            BotPresence::from_payload(&sent[0].payload),
            Some(presence),
            "the presence reads back"
        );
        assert_eq!(
            (sent[1].shard, sent[1].kind),
            (0, CommandKind::RequestMembers)
        );
        cancel.cancel();
        running.await.unwrap();
        assert_eq!(
            handles[0].request_members(&request).await,
            Err(GatewayCommandError::ShardStopped)
        );
    }

    #[tokio::test]
    async fn delivered_commands_reach_the_shard() {
        let (handle, mut control) = control::channel();
        let presence = BotPresence::online().activity(BotActivity::playing("chess"));
        let command = ShardCommand::new(0, presence.payload().unwrap(), Wall::UNIX_EPOCH).unwrap();
        let delivering = tokio::spawn(async move { deliver(&handle, command).await });
        let Some(Request::Command {
            kind: Queued::Presence(got, _),
            reply,
        }) = poll_fn(|cx| control.poll_recv(cx)).await
        else {
            panic!("expected a presence");
        };
        assert_eq!(got, presence);
        reply.send(Ok(())).unwrap();
        assert_eq!(delivering.await.unwrap(), Ok(()));
    }

    /// What RDA 0.1.1 sent for [`members`], without keys and signed with
    /// `keys(1, 7)`. Workers and gateway processes are not updated at the
    /// same moment. When the test below fails, the format changed: give the
    /// new one its own leading byte, and go on reading this one.
    const RELEASED: &[u8] = b"\
        \xc1\0\x08\
        \0\0\0\x03\
        \0\0\0\0\0\0\x03\xe8\
        \0\0\0\x11\
        \0\0\0D\
        {\"d\":{\"guild_id\":\"41\",\"limit\":10,\"nonce\":\"n-1\",\"query\":\"ab\"},\"op\":8}";
    const RELEASED_SIGNED: &[u8] = b"\
        \xc1\x02\x08\
        \0\0\0\x03\
        \0\0\0\0\0\0\x03\xe8\
        \0\0\0\x11\
        \0\0\0D\
        {\"d\":{\"guild_id\":\"41\",\"limit\":10,\"nonce\":\"n-1\",\"query\":\"ab\"},\"op\":8}\
        \0\0\0\x01\xcc\xe5\xcd]kL\xfc\x88\x1dJxu}g)\xd2";

    #[test]
    fn commands_of_the_released_version_are_read_and_written() {
        let keys = keys(1, 7);
        assert_eq!(decode(RELEASED, None).unwrap(), members());
        assert_eq!(decode(RELEASED_SIGNED, Some(&keys)).unwrap(), members());
        assert_eq!(encode(&members(), None), RELEASED);
        assert_eq!(encode(&members(), Some(&keys)), RELEASED_SIGNED);
    }
}

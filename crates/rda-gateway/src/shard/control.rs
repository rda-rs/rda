//! Requests to a running shard from outside its task: a forced reconnect,
//! a stop, a presence update or another gateway command.
//!
//! [`channel`] makes a [`ShardHandle`], which any task can hold and clone,
//! and a [`ShardControl`], which goes into
//! [`ShardOptions::control`](super::task::ShardOptions::control). The shard
//! task reads the requests while it runs; once it stops, requests fail.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bytes::Bytes;
use rda_rt::tokio::Cancellation;
use tokio::sync::{mpsc, oneshot};

use crate::pipeline::watermark::Progress;

use super::command::{
    BotPresence, ChannelInfoRequest, MemberRequest, SoundboardSoundsRequest, VoiceStateRequest,
    voice_state_payload,
};
use super::outbound::{GatewayCommandError, check_size};
use super::outbox::Reply;

/// How a requested reconnect continues.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Reconnect {
    /// Close the connection keeping the session, and resume it on a new
    /// one: Discord replays the events sent in between, so none are lost.
    /// When there is no session to resume (the shard never reached
    /// `READY`, or Discord invalidated it), the shard identifies instead.
    Resume,
    /// Close the connection ending the session, and start a new one with
    /// IDENTIFY. Events sent in between are lost, the bot briefly shows as
    /// offline, and every identify uses one of the bot's daily session
    /// starts. Use it when the session itself is suspect, for example a
    /// cache that drifted from what Discord reports.
    Identify,
}

impl Reconnect {
    /// The close code the shard closes its connection with.
    pub(crate) const fn close_code(self) -> u16 {
        // discord: discord-api-docs developers/events/gateway.mdx,
        // "Disconnecting": closing with 1000 or 1001 invalidates the
        // session; any other code keeps it so it can be resumed.
        match self {
            Self::Resume => 4000,
            Self::Identify => 1000,
        }
    }
}

/// A request to the shard task.
#[derive(Debug)]
pub(crate) enum Request {
    /// Close the connection and reconnect.
    Reconnect(Reconnect),
    /// Send a command; the outcome goes to `reply`.
    Command { kind: CommandKind, reply: Reply },
    /// Tell how many commands may be sent now.
    CommandsLeft(oneshot::Sender<Result<u32, GatewayCommandError>>),
}

/// What a [`Request::Command`] sends.
#[derive(Debug)]
pub(crate) enum CommandKind {
    /// A presence update and its serialized opcode 3 payload.
    Presence(BotPresence, Bytes),
    /// The bot's voice state for a guild and its serialized opcode 4
    /// payload, which nobody waits for: it is kept until a session can take
    /// it.
    Voice(VoiceStateRequest, Bytes),
    /// Any other serialized command.
    Send(Bytes),
}

/// Makes a handle to send requests to a shard, and the end the shard task
/// reads them from.
pub fn channel() -> (ShardHandle, ShardControl) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let latency = Arc::new(AtomicU64::new(NO_LATENCY));
    let stop = Cancellation::new();
    let progress = Arc::new(OnceLock::new());
    (
        ShardHandle {
            sender,
            latency: Arc::clone(&latency),
            stop: stop.clone(),
            progress: Arc::clone(&progress),
        },
        ShardControl {
            receiver,
            latency,
            stop,
            progress,
        },
    )
}

/// The value of the latency slot before the first measurement.
const NO_LATENCY: u64 = u64::MAX;

/// Sends requests to one running shard. Cheap to clone; made by
/// [`channel`].
#[derive(Clone, Debug)]
pub struct ShardHandle {
    sender: mpsc::UnboundedSender<Request>,
    /// The last heartbeat latency in nanoseconds, written by the shard
    /// task; [`NO_LATENCY`] until the first one.
    latency: Arc<AtomicU64>,
    /// Fired by [`stop`](Self::stop). A token rather than a request in the
    /// queue, so a stop is seen at once wherever the task waits, ahead of
    /// queued commands.
    stop: Cancellation,
    /// Set by the shard task when it starts.
    progress: Arc<OnceLock<Progress>>,
}

impl ShardHandle {
    /// Whether every handler is done with the event with the sequence number
    /// `seq` of the current session; `None` while the shard has not received
    /// it. For the test client of `rda-test`.
    #[doc(hidden)]
    pub fn is_handled(&self, seq: u64) -> Option<bool> {
        self.progress.get()?.is_done(seq)
    }

    /// The shard's last measured heartbeat latency: the time between
    /// sending a heartbeat and Discord's acknowledgement (opcode 11).
    ///
    /// `None` until the shard has received its first acknowledgement,
    /// which happens within one heartbeat interval (about 41 seconds) of
    /// connecting, and for a handle whose shard never runs. After a
    /// disconnect the value of the last connection stays until the next
    /// acknowledgement.
    pub fn latency(&self) -> Option<Duration> {
        match self.latency.load(Ordering::Relaxed) {
            NO_LATENCY => None,
            nanos => Some(Duration::from_nanos(nanos)),
        }
    }

    /// Asks the shard to close its connection and reconnect, resuming the
    /// session or starting a new one as `how` says.
    ///
    /// The request is acted on as soon as the shard task gets to it. A
    /// connected shard closes its connection at once and reconnects
    /// without the usual backoff; a request is not counted as a failure,
    /// so it never makes the shard give up. A shard that is already
    /// reconnecting continues doing so: [`Reconnect::Identify`] then makes
    /// it identify instead of resuming, and [`Reconnect::Resume`] changes
    /// nothing.
    ///
    /// Returns `false` when the shard has stopped (or its options were
    /// dropped without running it), so the request goes nowhere.
    pub fn reconnect(&self, how: Reconnect) -> bool {
        self.sender.send(Request::Reconnect(how)).is_ok()
    }

    /// Asks the shard to stop for good: it closes its connection with
    /// close code 1000, which ends the session so that it can no longer be
    /// resumed, and its task returns
    /// [`ShardExit::Stopped`](super::task::ShardExit::Stopped) with the
    /// session epoch it reached. Nothing is
    /// left in its [`SessionPark`](crate::persist::SessionPark), even if it
    /// has one.
    ///
    /// Use it when this process must stop working on the shard while the
    /// rest of the process goes on, for example when it lost the lease
    /// that made the shard its own: another process may take the shard
    /// over, and two connections must not deliver the same events. To
    /// stop a whole process, cancel the shards' cancellation instead,
    /// which keeps their sessions resumable.
    ///
    /// The stop is seen at once wherever the shard is: connected, waiting
    /// to reconnect or waiting for a session start. Requests sent after it
    /// fail as the shard stops. Stopping a shard twice changes nothing.
    ///
    /// Returns `false` when the shard had already stopped (or its options
    /// were dropped without running it).
    pub fn stop(&self) -> bool {
        self.stop.cancel();
        !self.sender.is_closed()
    }

    /// Changes the bot's presence on this shard.
    ///
    /// The presence is not queued: it waits in a single slot until the
    /// shard can send it, and a newer presence replaces one not yet sent.
    /// The shard sends at most one presence per 15 seconds on average
    /// (five back to back), within the connection's outgoing limit. It
    /// also becomes the presence the shard identifies with from now on, so
    /// a new session keeps it. While the shard is disconnected the
    /// presence goes out once it is connected again.
    ///
    /// Completes as soon as the shard has taken the presence, before it
    /// is sent.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::PayloadTooLarge`] for a presence over 4096 bytes
    /// serialized, and [`GatewayCommandError::ShardStopped`] when the shard is not
    /// running.
    pub async fn set_presence(&self, presence: BotPresence) -> Result<(), GatewayCommandError> {
        let payload = presence.payload()?;
        self.command(CommandKind::Presence(presence, payload)).await
    }

    /// Sends a request for guild members (opcode 8) on this shard. The
    /// answer arrives as `GUILD_MEMBERS_CHUNK` events with the request's
    /// nonce.
    ///
    /// The request is sent as it is: check it with
    /// [`MemberRequest::validate`] first, and send it on the shard of its
    /// guild. It waits for the connection's outgoing limit, and completes
    /// once it was written to the connection.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::PayloadTooLarge`] for a request over 4096 bytes,
    /// [`GatewayCommandError::SessionInactive`] when the shard is not connected
    /// or the connection ended before the request went out,
    /// [`GatewayCommandError::QueueFull`] when too many commands wait, and
    /// [`GatewayCommandError::ShardStopped`] when the shard is not running.
    /// In a worker that gets its events from a broker,
    /// [`GatewayCommandError::Unavailable`] when the broker cannot be
    /// reached.
    pub async fn request_members(
        &self,
        request: &MemberRequest,
    ) -> Result<(), GatewayCommandError> {
        let payload = request.payload()?;
        self.command(CommandKind::Send(payload)).await
    }

    /// Asks for the voice status and call start of a guild's channels
    /// (opcode 43) on this shard, which must be the guild's. The answer
    /// arrives as a `CHANNEL_INFO` event.
    ///
    /// # Errors
    ///
    /// As [`request_members`](Self::request_members).
    pub async fn request_channel_info(
        &self,
        request: &ChannelInfoRequest,
    ) -> Result<(), GatewayCommandError> {
        let payload = request.payload()?;
        self.command(CommandKind::Send(payload)).await
    }

    /// Asks for the soundboard sounds of guilds of this shard (opcode 31).
    /// The answers arrive as one `SOUNDBOARD_SOUNDS` event per guild.
    ///
    /// # Errors
    ///
    /// As [`request_members`](Self::request_members).
    pub async fn request_soundboard_sounds(
        &self,
        request: &SoundboardSoundsRequest,
    ) -> Result<(), GatewayCommandError> {
        let payload = request.payload()?;
        self.command(CommandKind::Send(payload)).await
    }

    /// Sends the bot's voice state for a guild (opcode 4) on this shard,
    /// and waits until it was written to the connection. Send it on the
    /// shard of its guild.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::SessionInactive`] when the shard is not connected or
    /// the connection ended before the command went out,
    /// [`GatewayCommandError::QueueFull`] when too many commands wait, and
    /// [`GatewayCommandError::ShardStopped`] when the shard is not running.
    /// In a worker that gets its events from a broker,
    /// [`GatewayCommandError::Unavailable`] when the broker cannot be
    /// reached.
    pub async fn update_voice_state(
        &self,
        request: &VoiceStateRequest,
    ) -> Result<(), GatewayCommandError> {
        let payload = voice_state_payload(request)?;
        self.command(CommandKind::Send(payload)).await
    }

    /// Sends any gateway command on this shard: `{"op": opcode, "d": data}`.
    /// For a command Discord added that this version has no method for;
    /// use the other methods for the ones it has.
    ///
    /// It waits for the connection's outgoing limit like every command, in
    /// the order the commands came, and completes once it was written to
    /// the connection. That is no answer from Discord: a command it does
    /// not accept makes it close the connection (code 4001 or 4002), and
    /// the shard reconnects. A presence (opcode 3) sent this way is not
    /// paced and not kept for the next session, unlike with
    /// [`set_presence`](Self::set_presence).
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::ReservedOpcode`] for the opcodes the shard
    /// sends itself: 1 (heartbeat), 2 (IDENTIFY) and 6 (RESUME).
    /// [`GatewayCommandError::NotSerializable`] when `data` cannot be
    /// written as JSON, and [`GatewayCommandError::PayloadTooLarge`] when
    /// the command is larger than 4096 bytes. Otherwise as
    /// [`request_members`](Self::request_members). Events that come from a
    /// broker have no shard here: only a presence update (3), a voice state
    /// update (4) and the requests for members (8), soundboard sounds (31)
    /// and channel info (43) are forwarded, and anything else fails with
    /// [`GatewayCommandError::Unsupported`].
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(shard: rda_gateway::shard::control::ShardHandle)
    /// #     -> Result<(), rda_gateway::shard::outbound::GatewayCommandError> {
    /// use std::collections::BTreeMap;
    ///
    /// // Opcode 31, "Request Soundboard Sounds".
    /// let data = BTreeMap::from([("guild_ids", ["613425648685547541"])]);
    /// shard.send_raw(31, &data).await?;
    /// # Ok(()) }
    /// ```
    pub fn send_raw(
        &self,
        opcode: u8,
        data: &(impl serde::Serialize + ?Sized),
    ) -> impl Future<Output = Result<(), GatewayCommandError>> + Send {
        // Outside the future, which would need `data` to be `Sync`.
        let payload = raw_payload(opcode, data);
        async move { self.command(CommandKind::Send(payload?)).await }
    }

    /// How many more commands the shard could send right now without
    /// waiting for its connection's outgoing limit.
    ///
    /// Discord allows 120 per connection in any 60 seconds. What the shard
    /// keeps for its own heartbeats and RESUME is not counted, and the
    /// commands that wait already are taken off. For spreading optional
    /// work, such as member requests for many guilds, so that a voice join
    /// does not have to wait behind it. The number is a snapshot: other
    /// tasks may use the rest first.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::SessionInactive`] while the shard is not
    /// connected, [`GatewayCommandError::ShardStopped`] when it is not
    /// running, and [`GatewayCommandError::Unsupported`] when the shard runs
    /// in another process, which has the limit.
    // discord: developers/events/gateway.mdx, "Rate Limiting".
    pub async fn commands_left(&self) -> Result<u32, GatewayCommandError> {
        let (reply, answer) = oneshot::channel();
        self.sender
            .send(Request::CommandsLeft(reply))
            .map_err(|_| GatewayCommandError::ShardStopped)?;
        answer
            .await
            .unwrap_or(Err(GatewayCommandError::ShardStopped))
    }

    /// Queues the bot's voice state for a guild (opcode 4) on this shard
    /// and returns at once, without waiting for the outcome. For callers
    /// that cannot wait, such as a voice backend reacting to an event; the
    /// answer to a join is a pair of voice events, which they wait for
    /// anyway.
    ///
    /// While the shard is disconnected the voice state waits, and goes out
    /// once the shard has a session again. A newer state for the guild
    /// replaces those that still wait, except that a join keeps a leave
    /// before it, since the two together give the bot a new voice session.
    ///
    /// # Errors
    ///
    /// [`GatewayCommandError::ShardStopped`] when the shard is not running.
    pub fn queue_voice_state(
        &self,
        request: &VoiceStateRequest,
    ) -> Result<(), GatewayCommandError> {
        let payload = voice_state_payload(request)?;
        // Nobody waits for the outcome: the dropped receiver makes the
        // shard's reply a no-op.
        let (reply, _outcome) = oneshot::channel();
        self.sender
            .send(Request::Command {
                kind: CommandKind::Voice(*request, payload),
                reply,
            })
            .map_err(|_| GatewayCommandError::ShardStopped)
    }

    pub(crate) async fn command(&self, kind: CommandKind) -> Result<(), GatewayCommandError> {
        let (reply, outcome) = oneshot::channel();
        self.sender
            .send(Request::Command { kind, reply })
            .map_err(|_| GatewayCommandError::ShardStopped)?;
        outcome
            .await
            .unwrap_or(Err(GatewayCommandError::ShardStopped))
    }

    /// Completes once the shard has stopped reading requests, for example
    /// because another generation of shards took its place.
    pub async fn closed(&self) {
        self.sender.closed().await;
    }

    /// Whether the shard has stopped reading requests.
    pub fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }
}

/// The shard task's end of [`channel`]; give it to
/// [`ShardOptions::control`](super::task::ShardOptions::control).
#[derive(Debug)]
pub struct ShardControl {
    receiver: mpsc::UnboundedReceiver<Request>,
    latency: Arc<AtomicU64>,
    stop: Cancellation,
    progress: Arc<OnceLock<Progress>>,
}

impl ShardControl {
    /// Makes `progress` what [`ShardHandle::is_handled`] looks at.
    pub(crate) fn publish_progress(&self, progress: Progress) {
        let _ = self.progress.set(progress);
    }

    /// Fires when a handle asks the shard to stop
    /// ([`ShardHandle::stop`]).
    pub(crate) fn stop_signal(&self) -> Cancellation {
        self.stop.clone()
    }

    /// Makes `latency` the value [`ShardHandle::latency`] reports.
    pub(crate) fn record_latency(&self, latency: Duration) {
        let nanos = u64::try_from(latency.as_nanos()).unwrap_or(NO_LATENCY - 1);
        self.latency
            .store(nanos.min(NO_LATENCY - 1), Ordering::Relaxed);
    }
}

#[cfg(feature = "unstable-event-source")]
impl ShardControl {
    /// Polls for the next request; `None` once every handle is gone.
    pub(crate) fn poll_recv(
        &mut self,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Request>> {
        self.receiver.poll_recv(cx)
    }
}

/// The next request from `control`. Never completes when there is no
/// control, or once every [`ShardHandle`] is gone (then `control` is set to
/// `None`).
pub(crate) async fn requested(control: &mut Option<ShardControl>) -> Request {
    if let Some(inner) = control {
        if let Some(request) = inner.receiver.recv().await {
            return request;
        }
        *control = None;
    }
    std::future::pending().await
}

/// The payload of [`ShardHandle::send_raw`].
fn raw_payload(
    opcode: u8,
    data: &(impl serde::Serialize + ?Sized),
) -> Result<Bytes, GatewayCommandError> {
    // discord: developers/topics/opcodes-and-status-codes.mdx, "Gateway
    // Opcodes".
    if matches!(opcode, 1 | 2 | 6) {
        return Err(GatewayCommandError::ReservedOpcode { opcode });
    }
    let payload = serde_json::to_value(data)
        .and_then(|data| serde_json::to_vec(&serde_json::json!({ "op": opcode, "d": data })))
        .map_err(|_| GatewayCommandError::NotSerializable)?;
    check_size(&payload)?;
    Ok(Bytes::from(payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn requests_arrive_in_order_until_the_shard_stops() {
        let (handle, control) = channel();
        let mut control = Some(control);
        assert!(handle.reconnect(Reconnect::Resume));
        assert!(handle.clone().reconnect(Reconnect::Identify));
        assert!(matches!(
            requested(&mut control).await,
            Request::Reconnect(Reconnect::Resume)
        ));
        assert!(matches!(
            requested(&mut control).await,
            Request::Reconnect(Reconnect::Identify)
        ));
        assert_eq!(handle.latency(), None);
        if let Some(control) = &control {
            control.record_latency(Duration::from_millis(42));
        }
        assert_eq!(handle.latency(), Some(Duration::from_millis(42)));
        drop(control);
        assert!(handle.is_closed());
        assert!(!handle.reconnect(Reconnect::Resume));
        assert_eq!(
            handle.set_presence(BotPresence::online()).await,
            Err(GatewayCommandError::ShardStopped)
        );
    }

    #[tokio::test]
    async fn raw_commands_cannot_break_the_session() {
        let (handle, control) = channel();
        for opcode in [1, 2, 6] {
            assert_eq!(
                handle.send_raw(opcode, &()).await,
                Err(GatewayCommandError::ReservedOpcode { opcode })
            );
        }
        assert!(matches!(
            handle.send_raw(31, &"x".repeat(5000)).await,
            Err(GatewayCommandError::PayloadTooLarge { .. })
        ));
        let odd = std::collections::BTreeMap::from([([1, 2], 3)]);
        assert_eq!(
            handle.send_raw(31, &odd).await,
            Err(GatewayCommandError::NotSerializable)
        );
        let mut control = Some(control);
        let sending = tokio::spawn(async move { handle.send_raw(31, &["7"]).await });
        let Request::Command {
            kind: CommandKind::Send(payload),
            reply,
        } = requested(&mut control).await
        else {
            panic!("a command was sent");
        };
        let sent: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(sent, serde_json::json!({ "op": 31, "d": ["7"] }));
        reply.send(Ok(())).unwrap();
        assert_eq!(sending.await.unwrap(), Ok(()));
    }

    #[tokio::test]
    async fn commands_carry_their_payload_and_wait_for_the_outcome() {
        use rda_model::id::GuildId;

        let (handle, control) = channel();
        let mut control = Some(control);
        let request = MemberRequest::all(GuildId::new(1).unwrap());
        let sending = tokio::spawn({
            let handle = handle.clone();
            async move { handle.request_members(&request).await }
        });
        let Request::Command {
            kind: CommandKind::Send(payload),
            reply,
        } = requested(&mut control).await
        else {
            panic!("expected a command");
        };
        assert!(payload.starts_with(br#"{"#), "serialized");
        reply
            .send(Err(GatewayCommandError::SessionInactive))
            .unwrap();
        assert_eq!(
            sending.await.unwrap(),
            Err(GatewayCommandError::SessionInactive)
        );

        let presence = tokio::spawn({
            let handle = handle.clone();
            async move { handle.set_presence(BotPresence::online()).await }
        });
        let Request::Command {
            kind: CommandKind::Presence(..),
            reply,
        } = requested(&mut control).await
        else {
            panic!("expected a presence");
        };
        drop(reply);
        assert_eq!(
            presence.await.unwrap(),
            Err(GatewayCommandError::ShardStopped),
            "a dropped reply means the shard stopped"
        );
    }

    #[tokio::test]
    async fn voice_states_are_sent_or_queued() {
        use rda_model::id::{ChannelId, GuildId};

        let (handle, control) = channel();
        let mut control = Some(control);
        let join = VoiceStateRequest::join(GuildId::new(1).unwrap(), ChannelId::new(2).unwrap());
        handle.queue_voice_state(&join).unwrap();
        let Request::Command {
            kind: CommandKind::Voice(state, payload),
            reply,
        } = requested(&mut control).await
        else {
            panic!("expected a voice state");
        };
        assert_eq!(state, join);
        assert_eq!(payload, voice_state_payload(&join).unwrap());
        // Nobody waits for a queued command's outcome.
        assert!(reply.send(Ok(())).is_err());

        let sending = tokio::spawn({
            let handle = handle.clone();
            async move { handle.update_voice_state(&join).await }
        });
        let Request::Command { reply, .. } = requested(&mut control).await else {
            panic!("expected a command");
        };
        reply.send(Ok(())).unwrap();
        assert_eq!(sending.await.unwrap(), Ok(()));
        drop(control);
        assert_eq!(
            handle.queue_voice_state(&join),
            Err(GatewayCommandError::ShardStopped)
        );
    }

    #[test]
    fn a_control_without_handles_waits_forever() {
        use std::future::Future;
        use std::task::{Context, Waker};

        let (handle, control) = channel();
        let mut control = Some(control);
        drop(handle);
        {
            let mut waiting = std::pin::pin!(requested(&mut control));
            let poll = waiting
                .as_mut()
                .poll(&mut Context::from_waker(Waker::noop()));
            assert!(poll.is_pending());
        }
        assert!(control.is_none());
    }

    #[test]
    fn close_codes_keep_or_end_the_session() {
        assert_eq!(Reconnect::Resume.close_code(), 4000);
        assert_eq!(Reconnect::Identify.close_code(), 1000);
    }
}

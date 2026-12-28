//! The voice manager: joins and leaves channels and keeps one call per
//! guild.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use rda_base::metrics::MetricsSink;
use rda_base::time::Clock;
use rda_model::gateway::VoiceServerUpdate;
use rda_model::gateway::voice::{
    ShardSessionChange, VoiceConnector, VoiceShardSender, VoiceStateRequest,
};
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::voice::VoiceState;
use tokio::sync::oneshot;

use crate::call::{self, Call, CallState, Control, Joining, Settings};
use crate::error::{DisconnectReason, VoiceError};
use crate::metrics::Metrics;
use crate::pool::{DEFAULT_CALLS_PER_THREAD, MixerPool};

#[derive(Default)]
struct State {
    sender: Option<Arc<dyn VoiceShardSender>>,
    user: Option<UserId>,
    calls: HashMap<GuildId, Call>,
    /// The number of the last join.
    joins: u64,
}

struct Inner {
    clock: Arc<dyn Clock>,
    /// Whether `clock` was set by the user (mixer threads then time
    /// frames on the caller's runtime, where its timers live).
    custom_clock: bool,
    join_timeout: Duration,
    reconnect_timeout: Duration,
    leave_when_empty: Option<Duration>,
    plain: bool,
    #[cfg(feature = "receive")]
    receive: bool,
    /// The players of a [`FakeVoice`](crate::testing::FakeVoice).
    #[cfg(feature = "test-util")]
    fake: Option<Arc<crate::testing::Players>>,
    metrics: Arc<Metrics>,
    mixers: Arc<MixerPool>,
    state: Mutex<State>,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The voice manager: joins voice channels and plays audio in them,
/// one [`Call`] per guild.
///
/// It is a [`VoiceConnector`]: give it to the `rda` client with
/// `ClientBuilder::voice(voice)` (feature `voice` of `rda`), which hands
/// it the bot's voice events and a way to send voice states and provides
/// it to handlers as `State<Voice>`. Used without
/// `rda`, call the [`VoiceConnector`] methods yourself. Cheap to clone.
///
/// # Examples
///
/// ```no_run
/// # async fn example(
/// #     voice: rda_voice::Voice,
/// #     guild: rda_model::id::GuildId,
/// #     channel: rda_model::id::ChannelId,
/// # ) -> Result<(), Box<dyn std::error::Error>> {
/// use rda_voice::input::OggOpus;
///
/// let call = voice.join(guild, channel).await?;
/// call.play(OggOpus::new(std::fs::read("music.opus")?)?);
/// # Ok(()) }
/// ```
#[derive(Clone)]
pub struct Voice {
    inner: Arc<Inner>,
}

impl fmt::Debug for Voice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Voice")
            .field("calls", &self.inner.state().calls.len())
            .finish_non_exhaustive()
    }
}

impl Default for Voice {
    fn default() -> Self {
        Self::new()
    }
}

/// Settings of a [`Voice`] manager.
#[derive(Clone)]
pub struct VoiceBuilder {
    clock: Option<Arc<dyn Clock>>,
    join_timeout: Duration,
    reconnect_timeout: Duration,
    leave_when_empty: Option<Duration>,
    plain: bool,
    #[cfg(feature = "receive")]
    receive: bool,
    #[cfg(feature = "test-util")]
    fake: Option<Arc<crate::testing::Players>>,
    metrics: Option<Arc<dyn MetricsSink>>,
    calls_per_mixer_thread: usize,
}

impl fmt::Debug for VoiceBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceBuilder")
            .field("join_timeout", &self.join_timeout)
            .field("reconnect_timeout", &self.reconnect_timeout)
            .finish_non_exhaustive()
    }
}

impl VoiceBuilder {
    /// The clock that times heartbeats, frames and timeouts. Default: the
    /// real clock.
    ///
    /// With the real clock, each call's mixer thread times its frames on
    /// a timer of its own, independent of the application's runtime. With
    /// a clock set here (a test clock, for example), the mixer threads
    /// wait on that clock through the runtime that calls
    /// [`Voice::join`], so its timers drive them.
    #[must_use]
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// How long [`Voice::join`] waits for Discord's answer and the voice
    /// connection. Default 10 seconds.
    ///
    /// A call that was connected and lost its connection has more time: see
    /// [`reconnect_timeout`](Self::reconnect_timeout).
    #[must_use]
    pub fn join_timeout(mut self, timeout: Duration) -> Self {
        self.join_timeout = timeout;
        self
    }

    /// How long a call that lost its voice connection waits for Discord to
    /// give it a new one, before it ends with
    /// [`DisconnectReason::Unreachable`]. Default 90 seconds.
    ///
    /// Until then the call is [`Reconnecting`](CallState::Reconnecting): its
    /// tracks and its queue are kept, and go on once it is connected again.
    /// Time in which the bot knows that it has no connection to Discord's
    /// gateway does not count, since Discord cannot answer then. A lost
    /// network is noticed there only after up to one and a half minutes,
    /// which is why the default is not shorter.
    #[must_use]
    pub fn reconnect_timeout(mut self, timeout: Duration) -> Self {
        self.reconnect_timeout = timeout;
        self
    }

    /// Lets calls receive the other members' audio. Off by default: the
    /// bot joins deafened and Discord sends it no audio.
    ///
    /// With it on the bot joins undeafened, calls report who speaks
    /// ([`CallEvent::SpeakingStart`](crate::CallEvent::SpeakingStart)),
    /// and a [`Recording`](crate::receive::Recording) with the members'
    /// consent can take their audio.
    #[cfg(feature = "receive")]
    #[must_use]
    pub fn receive(self) -> Self {
        self.receive_if(true)
    }

    /// Lets calls receive audio like [`receive`](Self::receive) if
    /// `condition` is true and joins deafened (the default) if it is
    /// false. Use it when a setting of the bot decides whether it listens.
    #[cfg(feature = "receive")]
    #[must_use]
    pub fn receive_if(mut self, condition: bool) -> Self {
        self.receive = condition;
        self
    }

    /// Lets the bot leave a voice channel in which it has been alone for
    /// `after` ([`DisconnectReason::Empty`](crate::DisconnectReason::Empty)).
    /// Off by default: the bot stays until it leaves or is disconnected.
    ///
    /// When someone joins in time, the bot stays, and the time starts
    /// again when they leave. The voice server tells who is in the call,
    /// so this needs no cache; other bots count as members, because the
    /// voice server does not tell them apart.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use rda_voice::Voice;
    ///
    /// let voice = Voice::builder()
    ///     .leave_when_empty(Duration::from_secs(5 * 60))
    ///     .build();
    /// ```
    #[must_use]
    pub fn leave_when_empty(mut self, after: Duration) -> Self {
        self.leave_when_empty = Some(after);
        self
    }

    /// Reports the manager's metrics (`rda_voice_*`, see
    /// [`rda_base::metrics`]) to `sink`. Default: none, unless the `rda`
    /// client the manager is given to attaches its own registry (see
    /// [`Voice::attach_metrics`]).
    #[must_use]
    pub fn metrics(mut self, sink: Arc<dyn MetricsSink>) -> Self {
        self.metrics = Some(sink);
        self
    }

    /// How many calls share a mixer thread before the manager starts
    /// another one. Default 16; 0 counts as 1.
    ///
    /// The audio of calls (pacing, mixing, encoding, encryption) runs on
    /// a few OS threads of the manager, separate from the application's
    /// runtime. Threads start as calls need them, up to the number of CPU
    /// cores; beyond that, calls go to the least busy thread. Lower the
    /// number when calls mix many tracks or encode a lot (each such call
    /// takes more of a thread's 20 ms per frame), raise it for calls that
    /// mostly play single Opus tracks, which are sent without encoding.
    #[must_use]
    pub fn calls_per_mixer_thread(mut self, calls: usize) -> Self {
        self.calls_per_mixer_thread = calls;
        self
    }

    #[cfg(test)]
    pub(crate) fn plain(mut self) -> Self {
        self.plain = true;
        self
    }

    /// Lets `players` play in place of a voice connection.
    #[cfg(feature = "test-util")]
    pub(crate) fn fake(mut self, players: Arc<crate::testing::Players>) -> Self {
        self.fake = Some(players);
        self
    }

    /// Builds the manager.
    pub fn build(self) -> Voice {
        let metrics = Arc::new(Metrics::default());
        if let Some(sink) = self.metrics {
            metrics.attach(sink);
        }
        Voice {
            inner: Arc::new(Inner {
                custom_clock: self.clock.is_some(),
                clock: self
                    .clock
                    .unwrap_or_else(|| Arc::new(rda_rt::tokio::RealClock::new())),
                join_timeout: self.join_timeout,
                reconnect_timeout: self.reconnect_timeout,
                leave_when_empty: self.leave_when_empty,
                plain: self.plain,
                #[cfg(feature = "receive")]
                receive: self.receive,
                #[cfg(feature = "test-util")]
                fake: self.fake,
                metrics,
                mixers: Arc::new(MixerPool::with_cores(self.calls_per_mixer_thread)),
                state: Mutex::new(State::default()),
            }),
        }
    }
}

impl Voice {
    /// A manager with the default settings.
    pub fn new() -> Self {
        Self::builder().build()
    }

    /// Starts a builder.
    pub fn builder() -> VoiceBuilder {
        VoiceBuilder {
            clock: None,
            join_timeout: Duration::from_secs(10),
            reconnect_timeout: Duration::from_secs(90),
            leave_when_empty: None,
            plain: false,
            #[cfg(feature = "receive")]
            receive: false,
            #[cfg(feature = "test-util")]
            fake: None,
            metrics: None,
            calls_per_mixer_thread: DEFAULT_CALLS_PER_THREAD,
        }
    }

    /// Reports the manager's metrics (`rda_voice_*`, see
    /// [`rda_base::metrics`]) to `sink` if it has no sink yet; returns
    /// whether `sink` is now the manager's. A sink, once set, stays for the
    /// life of the manager and covers its calls, also those already
    /// running.
    ///
    /// The `rda` client calls this with its own registry when it is
    /// built, so a manager given to it reports to the bot's `/metrics`
    /// endpoint unless [`VoiceBuilder::metrics`] set a sink of its own.
    pub fn attach_metrics(&self, sink: Arc<dyn MetricsSink>) -> bool {
        self.inner.metrics.attach(sink)
    }

    /// The call in `guild`, if the bot joined voice there through this
    /// manager and the call has not ended.
    pub fn call(&self, guild: GuildId) -> Option<Call> {
        self.inner.state().calls.get(&guild).cloned()
    }

    /// The calls that have not ended, by guild ID: for example to save every
    /// queue before the bot stops.
    ///
    /// The list is of this moment; it does not change when calls start or
    /// end later.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn example(voice: rda_voice::Voice) {
    /// for call in voice.calls() {
    ///     println!("{}: {} songs wait", call.guild_id(), call.queue().upcoming().len());
    /// }
    /// # }
    /// ```
    pub fn calls(&self) -> Vec<Call> {
        let mut calls: Vec<Call> = self.inner.state().calls.values().cloned().collect();
        calls.retain(|call| !matches!(call.state(), CallState::Disconnected(_)));
        calls.sort_by_key(Call::guild_id);
        calls
    }

    /// Joins `channel` of `guild` (or moves the guild's call there) and
    /// returns the call once its voice connection is ready: in an end-to-end
    /// encrypted call, once the bot is in the call's DAVE group and has a
    /// key, or after about two seconds without one (alone in the call).
    /// The bot joins deafened, unless the manager receives audio
    /// ([`VoiceBuilder::receive`]).
    ///
    /// When the call is connected in `channel` already, this returns at once
    /// and changes nothing, so a play command can call it every time.
    ///
    /// # When a join fails
    ///
    /// Discord does not answer when the channel is full or the bot may not
    /// connect to it. A call that was connected in another channel then goes
    /// on there: its tracks and its queue are not lost. Without such a call
    /// the bot leaves. The same happens when the returned future is dropped
    /// before it is done.
    ///
    /// # Errors
    ///
    /// - [`VoiceError::NotAttached`] before the client runs (no voice state
    ///   sender, or the bot's user ID is not known yet).
    /// - [`VoiceError::Send`] when the voice state cannot be sent.
    /// - [`VoiceError::Timeout`] when Discord does not answer or the
    ///   connection is not ready within the join timeout.
    /// - [`VoiceError::NoUdp`] when Discord answered, but the voice server
    ///   did not over UDP: a firewall keeps the bot from sending audio.
    /// - [`VoiceError::Disconnected`] when the connection ends while
    ///   joining, for example with [`DisconnectReason::DaveRequired`](crate::DisconnectReason::DaveRequired).
    pub async fn join(&self, guild: GuildId, channel: ChannelId) -> Result<Call, VoiceError> {
        let joined = self.join_or_start(guild, channel).await?;
        Ok(joined.call)
    }

    /// Like [`join`](Self::join), but also tells whether this started a new
    /// call: for what is done once per call, such as announcing its songs or
    /// setting the volume of its queue.
    ///
    /// Of several members who start the music at the same moment, exactly one
    /// gets a new call. [`Joined::is_new`] describes when a call is new.
    ///
    /// # Errors
    ///
    /// As [`join`](Self::join).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # use rda_model::id::{ChannelId, GuildId};
    /// # async fn example(voice: rda_voice::Voice, guild: GuildId, channel: ChannelId)
    /// # -> Result<(), rda_voice::VoiceError> {
    /// use rda_voice::CallEvent;
    ///
    /// let joined = voice.join_or_start(guild, channel).await?;
    /// if joined.is_new {
    ///     let mut events = joined.call.events();
    ///     tokio::spawn(async move {
    ///         // Ends with the call.
    ///         while let Some(event) = events.next().await {
    ///             if let CallEvent::SongStart { song, .. } = event {
    ///                 println!("now playing {}", song.title());
    ///             }
    ///         }
    ///     });
    /// }
    /// # Ok(()) }
    /// ```
    pub async fn join_or_start(
        &self,
        guild: GuildId,
        channel: ChannelId,
    ) -> Result<Joined, VoiceError> {
        let (sender, pending, joining) = loop {
            let (sender, call, number) = {
                let mut state = self.inner.state();
                let sender = state.sender.clone().ok_or(VoiceError::NotAttached)?;
                let user = state.user.ok_or(VoiceError::NotAttached)?;
                let running = state
                    .calls
                    .get(&guild)
                    .filter(|call| !matches!(call.state(), CallState::Disconnected(_)));
                let call = match running {
                    Some(call) => call.clone(),
                    None => {
                        let call = self.spawn(guild, user);
                        state.calls.insert(guild, call.clone());
                        call
                    }
                };
                state.joins += 1;
                (sender, call, state.joins)
            };
            let (ack, acked) = oneshot::channel();
            call.send(Control::Join {
                channel,
                number,
                ack,
            });
            // From here on the join is undone when this future is dropped.
            let pending = Pending {
                call,
                number: Some(number),
            };
            match acked.await {
                Ok(joining) => break (sender, pending, joining),
                // A call that ended before it heard of the join does not
                // answer, and the next round starts another one.
                Err(_) if matches!(pending.call.state(), CallState::Disconnected(_)) => {}
                Err(_) => {
                    let reason = DisconnectReason::Left;
                    return Err(VoiceError::Disconnected { guild, reason });
                }
            }
        };
        let call = pending.call.clone();
        if joining == Joining::There {
            return Ok(Joined::new(pending.keep()));
        }
        if joining == Joining::Send {
            let (mute, deaf) = call.own().flags();
            let state = VoiceStateRequest::join(guild, channel);
            if let Err(error) = sender.update_voice_state(state.self_mute(mute).self_deaf(deaf)) {
                pending.undo().await;
                return Err(error.into());
            }
        }
        let settled = tokio::select! {
            settled = call.settled() => Some(settled),
            () = self.inner.clock.sleep(self.inner.join_timeout) => None,
        };
        match settled {
            Some(CallState::Disconnected(reason)) => {
                Err(VoiceError::Disconnected { guild, reason })
            }
            Some(_) => Ok(Joined::new(pending.keep())),
            None => {
                let no_udp = call.own().awaits_udp();
                pending.undo().await;
                // It may have gone back to the very channel.
                if call.state() == CallState::Connected && call.channel_id() == Some(channel) {
                    return Ok(Joined::new(call));
                }
                Err(if no_udp {
                    VoiceError::NoUdp { guild }
                } else {
                    VoiceError::Timeout { guild }
                })
            }
        }
    }

    /// Leaves voice in `guild` and ends its call. Without a call it only
    /// sends the leave, so it also takes the bot out of a channel it joined
    /// another way.
    ///
    /// # Errors
    ///
    /// [`VoiceError::NotAttached`] or [`VoiceError::Send`] when there is
    /// no call and the leave cannot be sent.
    pub async fn leave(&self, guild: GuildId) -> Result<(), VoiceError> {
        let (call, sender) = {
            let state = self.inner.state();
            (state.calls.get(&guild).cloned(), state.sender.clone())
        };
        match call {
            Some(call) => {
                call.leave().await;
                Ok(())
            }
            None => {
                let sender = sender.ok_or(VoiceError::NotAttached)?;
                Ok(sender.update_voice_state(VoiceStateRequest::leave(guild))?)
            }
        }
    }

    fn spawn(&self, guild: GuildId, user: UserId) -> Call {
        let weak: Weak<Inner> = Arc::downgrade(&self.inner);
        let ended = weak.clone();
        call::spawn(Settings {
            guild,
            user,
            clock: Arc::clone(&self.inner.clock),
            runtime: self
                .inner
                .custom_clock
                .then(tokio::runtime::Handle::try_current)
                .and_then(Result::ok),
            join_timeout: self.inner.join_timeout,
            reconnect_timeout: self.inner.reconnect_timeout,
            leave_when_empty: self.inner.leave_when_empty,
            plain: self.inner.plain,
            #[cfg(feature = "test-util")]
            fake: self.inner.fake.clone(),
            metrics: Arc::clone(&self.inner.metrics),
            mixers: Arc::clone(&self.inner.mixers),
            sender: Arc::new(move || weak.upgrade()?.state().sender.clone()),
            on_end: Box::new(move || {
                if let Some(inner) = ended.upgrade() {
                    let mut state = inner.state();
                    // A later call of the guild may have taken the slot.
                    if state
                        .calls
                        .get(&guild)
                        .is_some_and(|call| matches!(call.state(), CallState::Disconnected(_)))
                    {
                        state.calls.remove(&guild);
                    }
                }
            }),
            #[cfg(feature = "receive")]
            receive: self.inner.receive,
        })
    }

    /// Uses `sender` for good, and `user` as the bot's.
    #[cfg(feature = "test-util")]
    pub(crate) fn pretend(&self, sender: Arc<dyn VoiceShardSender>, user: UserId) {
        let mut state = self.inner.state();
        state.sender = Some(sender);
        state.user = Some(user);
    }

    /// A way to the manager that does not keep it alive.
    #[cfg(feature = "test-util")]
    pub(crate) fn weak(&self) -> impl Fn() -> Option<Self> + Send + Sync + 'static {
        let inner = Arc::downgrade(&self.inner);
        move || inner.upgrade().map(|inner| Self { inner })
    }

    /// Hands `control` to the call of `guild`, if any.
    fn forward(&self, guild: GuildId, control: Control) {
        if let Some(call) = self.inner.state().calls.get(&guild) {
            call.send(control);
        }
    }
}

/// A call the bot has joined, from [`Voice::join_or_start`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Joined {
    /// The call.
    pub call: Call,
    /// Whether no join returned this call before, by this method or by
    /// [`Voice::join`].
    ///
    /// A call stays the same one when it moves to another channel and when it
    /// reconnects. Once it has ended ([`CallState::Disconnected`]), the next
    /// join starts a new one.
    pub is_new: bool,
}

impl Joined {
    /// A join of `call` that succeeded. The first one gets it as new, also
    /// when the join that started the call was given up meanwhile.
    fn new(call: Call) -> Self {
        let is_new = call.own().is_first_join();
        Self { call, is_new }
    }
}

/// A join until it has succeeded. Dropped before, for example because the
/// caller stopped waiting, it is undone.
struct Pending {
    call: Call,
    number: Option<u64>,
}

impl Pending {
    fn keep(mut self) -> Call {
        self.number = None;
        self.call.clone()
    }

    async fn undo(mut self) {
        if let Some(undone) = self.fail() {
            let _ = undone.await;
        }
    }

    fn fail(&mut self) -> Option<oneshot::Receiver<()>> {
        let number = self.number.take()?;
        let (done, undone) = oneshot::channel();
        self.call.send(Control::JoinFailed { number, done });
        Some(undone)
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.fail();
    }
}

impl VoiceConnector for Voice {
    fn attach(&self, sender: Arc<dyn VoiceShardSender>) {
        // A made-up voice has a sender of its own, and a client it is given to
        // must not send its joins to Discord.
        #[cfg(feature = "test-util")]
        if self.inner.fake.is_some() {
            return;
        }
        self.inner.state().sender = Some(sender);
    }

    fn on_voice_state(&self, state: &VoiceState) {
        let Some(guild) = state.guild_id else {
            return;
        };
        if self
            .inner
            .state()
            .user
            .is_some_and(|user| user != state.user_id)
        {
            return;
        }
        self.forward(
            guild,
            Control::VoiceState {
                channel: state.channel_id,
                session_id: state.session_id.to_string(),
            },
        );
    }

    fn on_voice_server(&self, server: &VoiceServerUpdate) {
        self.forward(
            server.guild_id,
            Control::Server {
                token: server.token.to_string(),
                endpoint: server.endpoint.as_ref().map(ToString::to_string),
            },
        );
    }

    fn on_shard_session(&self, shard: u32, change: ShardSessionChange) {
        let mut state = self.inner.state();
        if let ShardSessionChange::Reidentified { user_id, .. } = change {
            // The voice states of a made-up voice are not those of the bot
            // that a test gives it to.
            #[cfg(feature = "test-util")]
            let made_up = self.inner.fake.is_some();
            #[cfg(not(feature = "test-util"))]
            let made_up = false;
            if !made_up {
                state.user = Some(user_id);
            }
        }
        let control = || match change {
            // A new main gateway session ends the old one's voice
            // connections: join again for new ones.
            ShardSessionChange::Reidentified { .. } => Some(Control::Rejoin),
            ShardSessionChange::Resumed => Some(Control::ShardResumed),
            ShardSessionChange::Offline => Some(Control::ShardOffline),
            ShardSessionChange::Closed => Some(Control::ShardClosed),
            _ => None,
        };
        let sender = state.sender.clone();
        let on_shard: Vec<Call> = state
            .calls
            .iter()
            .filter(|(guild, _)| {
                sender
                    .as_ref()
                    .and_then(|sender| sender.shard_of(**guild))
                    .is_none_or(|of| of == shard)
            })
            .map(|(_, call)| call.clone())
            .collect();
        drop(state);
        for call in on_shard {
            if let Some(control) = control() {
                call.send(control);
            }
        }
    }
}

#[cfg(all(test, feature = "receive"))]
mod tests {
    use super::*;

    #[test]
    fn receive_with_a_condition_matches_the_plain_setter() {
        assert!(Voice::builder().receive_if(true).receive);
        assert!(!Voice::builder().receive().receive_if(false).receive);
    }
}

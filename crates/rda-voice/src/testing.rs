//! [`FakeVoice`]: voice channels for tests, without Discord and without a
//! voice server (feature `test-util`).
//!
//! It gives a [`Voice`] like the real one: joins, moves, the queue, volumes
//! and events work as in a real call. Only nothing is sent, and time does not
//! pass by itself: a song plays until the test says that it has ended, so a
//! test of a long queue takes no time.
//!
//! Bots get it from `rda-test` (feature `voice`) as `rda_test::voice`.
//!
//! # Examples
//!
//! ```
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use rda_model::id::{ChannelId, GuildId};
//! use rda_voice::input::{self, Input};
//! use rda_voice::queue::Song;
//! use rda_voice::testing::FakeVoice;
//!
//! let fake = FakeVoice::new();
//! let guild = GuildId::new(1).unwrap();
//!
//! // What the bot does, with `fake.voice()` as its `State<Voice>`:
//! let song = |title: &str| {
//!     Song::new(title, || async { Ok(Input::from(input::frames([[0xF8, 0xFF, 0xFE]]))) })
//! };
//! let call = fake.voice().join(guild, ChannelId::new(2).unwrap()).await?;
//! call.queue().extend([song("Ode to Joy"), song("The Blue Danube")]);
//!
//! // What the test does:
//! assert_eq!(fake.next_song(1).await.title(), "Ode to Joy");
//! fake.finish(1).await;
//! assert_eq!(fake.next_song(1).await.title(), "The Blue Danube");
//! fake.kick(1);
//! # Ok(()) }
//! ```

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::time::Clock;
use rda_model::gateway::VoiceServerUpdate;
use rda_model::gateway::voice::{
    VoiceConnector, VoiceSendError, VoiceShardSender, VoiceStateRequest,
};
use rda_model::id::marker::{ChannelMarker, GuildMarker};
use rda_model::id::{ChannelId, GuildId, ToId, UserId};
use rda_model::voice::VoiceState;
use rda_rt::tokio::RealClock;
use serde_json::json;
use tokio::sync::{Notify, broadcast, mpsc, oneshot};

use crate::call::CallEvent;
use crate::input::InputError;
use crate::mixer::{Command, Mixer};
use crate::pacer::FRAME;
use crate::queue::Song;
use crate::track::{TrackEnd, TrackHandle};
use crate::voice::Voice;

/// How long [`FakeVoice::next_song`] and [`FakeVoice::next_track`] wait.
const PATIENCE: Duration = Duration::from_secs(10);

/// The bot in the voice states.
const BOT: UserId = match UserId::new(1) {
    Some(id) => id,
    None => unreachable!(),
};

/// Voice channels for a test; see the [module](self). Clones share them.
///
/// Servers and channels are plain numbers here, as in the rest of
/// `rda-test`. The methods panic for the number 0, which is no ID.
#[derive(Clone)]
pub struct FakeVoice {
    voice: Voice,
    players: Arc<Players>,
    server: Arc<Server>,
}

impl fmt::Debug for FakeVoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeVoice")
            .field("voice", &self.voice)
            .finish_non_exhaustive()
    }
}

impl Default for FakeVoice {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeVoice {
    /// Voice channels that every join succeeds in.
    #[must_use]
    pub fn new() -> Self {
        let players = Arc::new(Players::default());
        let voice = Voice::builder().fake(Arc::clone(&players)).build();
        let server = Arc::new(Server {
            voice: Box::new(voice.weak()),
            silent: AtomicBool::new(false),
            tokens: AtomicU64::new(0),
        });
        voice.pretend(Arc::clone(&server) as Arc<dyn VoiceShardSender>, BOT);
        Self {
            voice,
            players,
            server,
        }
    }

    /// The voice to give to the bot, as the state of a router or with
    /// `ClientBuilder::voice`. A client it is given to does not ask Discord
    /// for voice.
    #[must_use]
    pub fn voice(&self) -> Voice {
        self.voice.clone()
    }

    /// Lets Discord not answer joins and moves from now on, as when the bot
    /// may not connect to the channel: [`Voice::join`] fails with
    /// [`VoiceError::Timeout`](crate::VoiceError::Timeout) after 10 seconds,
    /// which a test on a paused clock does not notice. `false` makes them
    /// work again.
    pub fn refuse_joins(&self, refuse: bool) {
        self.server.silent.store(refuse, Ordering::SeqCst);
    }

    /// The next song a queue of `guild` starts, or has started since the
    /// last time this was asked.
    ///
    /// # Panics
    ///
    /// When none starts within 10 seconds.
    pub async fn next_song(&self, guild: impl ToId<GuildMarker>) -> Song {
        let guild = guild.to_id();
        let songs = |calls: &mut Played| calls.songs.pop_front();
        self.players.next(guild, "song", songs).await
    }

    /// The next track that starts in `guild`, a song of the queue or any
    /// other, or has started since the last time this was asked. Its
    /// [`TrackHandle`] tells the volume, the length and whether it is paused.
    ///
    /// # Panics
    ///
    /// When none starts within 10 seconds.
    pub async fn next_track(&self, guild: impl ToId<GuildMarker>) -> TrackHandle {
        let guild = guild.to_id();
        let tracks = |calls: &mut Played| calls.tracks.pop_front();
        self.players.next(guild, "track", tracks).await
    }

    /// Lets everything that plays in `guild` come to its end
    /// ([`TrackEnd::Finished`]), except what is paused.
    pub async fn finish(&self, guild: impl ToId<GuildMarker>) {
        self.tell(guild.to_id(), |done| Ask::End(TrackEnd::Finished, done))
            .await;
    }

    /// Lets everything that plays in `guild` fail
    /// ([`TrackEnd::Failed`]), except what is paused.
    pub async fn fail(&self, guild: impl ToId<GuildMarker>, error: InputError) {
        self.tell(guild.to_id(), |done| {
            Ask::End(TrackEnd::Failed(error), done)
        })
        .await;
    }

    /// Lets the audio in `guild` play for `time`, in 20 ms steps, to see
    /// positions, fades and crossfades. It stops early when nothing plays any
    /// more, as between two songs.
    pub async fn play_for(&self, guild: impl ToId<GuildMarker>, time: Duration) {
        self.tell(guild.to_id(), |done| Ask::Play(time, done)).await;
    }

    /// Takes the bot out of its channel in `guild`, as a moderator does: the
    /// call ends with
    /// [`DisconnectReason::Kicked`](crate::DisconnectReason::Kicked).
    pub fn kick(&self, guild: impl ToId<GuildMarker>) {
        let guild = guild.to_id();
        self.server.state(guild, None);
    }

    /// Moves the bot to `channel` in `guild`, as a moderator does.
    ///
    /// # Panics
    ///
    /// When `guild` or `channel` is 0, which is no ID.
    pub fn move_to(&self, guild: impl ToId<GuildMarker>, channel: impl ToId<ChannelMarker>) {
        let guild = guild.to_id();
        let channel = channel.to_id();
        self.server.state(guild, Some(channel));
        self.server.server(guild, true);
    }

    /// Takes the voice server of `guild` away: the call is
    /// [`Reconnecting`](crate::CallState::Reconnecting) and ends after 90
    /// seconds unless there is a new one ([`reconnect`](Self::reconnect)). A
    /// test on a paused clock does not notice the wait.
    pub fn lose_connection(&self, guild: impl ToId<GuildMarker>) {
        let guild = guild.to_id();
        self.server.server(guild, false);
    }

    /// Gives `guild` a new voice server.
    pub fn reconnect(&self, guild: impl ToId<GuildMarker>) {
        let guild = guild.to_id();
        self.server.server(guild, true);
    }

    async fn tell(&self, guild: GuildId, ask: impl FnOnce(oneshot::Sender<()>) -> Ask) {
        let (done, wait) = oneshot::channel();
        match self.players.lock().players.get(&guild) {
            Some(player) => {
                let _ = player.send(ask(done));
            }
            // Nothing plays in a guild without a call.
            None => return,
        }
        let _ = wait.await;
    }
}

/// Answers the bot's voice states as Discord does.
struct Server {
    voice: Box<dyn Fn() -> Option<Voice> + Send + Sync>,
    /// Joins get no answer.
    silent: AtomicBool,
    tokens: AtomicU64,
}

impl Server {
    // discord: resources/voice.mdx, "Voice State Object".
    fn state(&self, guild: GuildId, channel: Option<ChannelId>) {
        let state: VoiceState = serde_json::from_value(json!({
            "guild_id": guild, "channel_id": channel, "user_id": BOT.to_string(),
            "session_id": "test", "deaf": false, "mute": false, "self_deaf": true,
            "self_mute": false, "self_video": false, "suppress": false,
            "request_to_speak_timestamp": null,
        }))
        .expect("a valid voice state");
        if let Some(voice) = (self.voice)() {
            voice.on_voice_state(&state);
        }
    }

    // discord: developers/events/gateway-events.mdx, "Voice Server Update": without an
    // endpoint the server went away and another one is looked for.
    fn server(&self, guild: GuildId, there: bool) {
        let token = self.tokens.fetch_add(1, Ordering::Relaxed);
        let update: VoiceServerUpdate = serde_json::from_value(json!({
            "guild_id": guild, "token": format!("token-{token}"),
            "endpoint": there.then_some("voice.invalid"),
        }))
        .expect("a valid voice server update");
        if let Some(voice) = (self.voice)() {
            voice.on_voice_server(&update);
        }
    }
}

impl VoiceShardSender for Server {
    fn update_voice_state(&self, state: VoiceStateRequest) -> Result<(), VoiceSendError> {
        let (guild, channel) = (state.guild_id, state.channel_id);
        if channel.is_none() || !self.silent.load(Ordering::SeqCst) {
            self.state(guild, channel);
            if channel.is_some() {
                self.server(guild, true);
            }
        }
        Ok(())
    }

    fn shard_of(&self, _: GuildId) -> Option<u32> {
        Some(0)
    }
}

/// The players of the calls, which take the place of the mixer threads.
#[derive(Default)]
pub(crate) struct Players {
    state: Mutex<State>,
    /// Wakes those who wait for a song or a track.
    started: Notify,
}

#[derive(Default)]
struct State {
    players: HashMap<GuildId, mpsc::UnboundedSender<Ask>>,
    played: HashMap<GuildId, Played>,
}

/// What started and was not asked for yet.
#[derive(Default)]
struct Played {
    songs: VecDeque<Song>,
    tracks: VecDeque<TrackHandle>,
}

/// What the test asks of a player.
enum Ask {
    End(TrackEnd, oneshot::Sender<()>),
    Play(Duration, oneshot::Sender<()>),
}

impl Players {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn next<T>(
        &self,
        guild: GuildId,
        what: &str,
        take: impl Fn(&mut Played) -> Option<T>,
    ) -> T {
        let find = async {
            loop {
                let started = self.started.notified();
                if let Some(found) = self.lock().played.get_mut(&guild).and_then(&take) {
                    return found;
                }
                started.await;
            }
        };
        tokio::select! {
            found = find => found,
            () = RealClock::new().sleep(PATIENCE) => {
                panic!("no {what} started in guild {guild} within {PATIENCE:?}")
            }
        }
    }

    /// Hands `command` to `mixer`, and remembers a track it starts. Returns
    /// `true` when the call ended.
    fn command(
        &self,
        guild: GuildId,
        mixer: &mut Mixer,
        command: Command,
        handles: &mpsc::WeakUnboundedSender<Command>,
        events: &broadcast::Sender<CallEvent>,
    ) -> bool {
        if let Command::Shutdown(done) = command {
            mixer.end_all(TrackEnd::Stopped);
            report(mixer, events);
            let _ = done.send(());
            return true;
        }
        if let (Command::Play { track, .. }, Some(handles)) = (&command, handles.upgrade()) {
            let track = track.handle(handles);
            let mut state = self.lock();
            let played = state.played.entry(guild).or_default();
            played.tracks.push_back(track);
            self.started.notify_waiters();
        }
        mixer.command(command);
        false
    }

    /// Plays the tracks of a call of `guild`, until the call ends.
    pub(crate) fn play(
        self: &Arc<Self>,
        guild: GuildId,
        mut commands: mpsc::UnboundedReceiver<Command>,
        mixer: &mpsc::UnboundedSender<Command>,
        events: broadcast::Sender<CallEvent>,
    ) {
        let (player, mut asks) = mpsc::unbounded_channel();
        self.lock().players.insert(guild, player);
        let mut reports = events.subscribe();
        let players = Arc::clone(self);
        // Weak: a strong one would keep the call's commands open.
        let handles = mixer.downgrade();
        tokio::spawn(async move {
            let mut mixer = Mixer::new();
            loop {
                // In this order, so that a test's wish finds the tracks that
                // were started before it.
                tokio::select! {
                    biased;
                    command = commands.recv() => match command {
                        None => return,
                        Some(command) => {
                            if players.command(guild, &mut mixer, command, &handles, &events) {
                                return;
                            }
                        }
                    },
                    event = reports.recv() => {
                        if let Ok(CallEvent::SongStart { song }) = event {
                            let mut state = players.lock();
                            state.played.entry(guild).or_default().songs.push_back(song);
                            players.started.notify_waiters();
                        }
                    }
                    Some(ask) = asks.recv() => match ask {
                        Ask::End(end, done) => {
                            mixer.end_live(&end);
                            report(&mut mixer, &events);
                            let _ = done.send(());
                        }
                        Ask::Play(time, done) => {
                            let frames = time.as_nanos().div_ceil(FRAME.as_nanos());
                            for _ in 0..frames {
                                mixer.frame();
                                report(&mut mixer, &events);
                                let over = !mixer.has_audio();
                                // Lets a queue go over to its next song.
                                tokio::task::yield_now().await;
                                while let Ok(command) = commands.try_recv() {
                                    if players.command(guild, &mut mixer, command, &handles, &events) {
                                        return;
                                    }
                                }
                                if over {
                                    break;
                                }
                            }
                            let _ = done.send(());
                        }
                    },
                }
                report(&mut mixer, &events);
            }
        });
    }
}

/// Reports the tracks that ended.
fn report(mixer: &mut Mixer, events: &broadcast::Sender<CallEvent>) {
    for (track, reason) in mixer.drain_ended() {
        let _ = events.send(CallEvent::TrackEnd { track, reason });
    }
}

#[cfg(test)]
mod tests;

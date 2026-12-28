//! The player of one guild.

use std::fmt;
use std::future::IntoFuture;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_model::id::{ChannelId, GuildId};
use rda_model::patch::Patch;
use serde_json::Value;

use crate::client::Lavalink;
use crate::error::Error;
use crate::model::filters::Filters;
use crate::model::message::TrackEndReason;
use crate::model::player::{PlayerInfo, PlayerUpdate, TrackUpdate};
use crate::model::track::Track;
use crate::queue::{Queue, Repeat};

/// The highest player volume Lavalink accepts.
// lavalink: lavalink.dev/api/rest, "Update Player": volume 0 to 1000.
pub const MAX_VOLUME: u16 = 1000;

/// Controls the playback of one guild: a handle, cheap to clone.
///
/// Get one from [`Lavalink::join`] (or [`Lavalink::player`] later). Each
/// command is one REST request to the player's node and returns the
/// player as the node reports it afterwards. A player that moved to
/// another node (its node went down) is controlled the same way.
#[derive(Clone)]
pub struct Player {
    client: Lavalink,
    guild: GuildId,
}

impl fmt::Debug for Player {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Player")
            .field("guild", &self.guild)
            .finish_non_exhaustive()
    }
}

/// What [`Player::enqueue`] did with a track.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Enqueued {
    /// Nothing was playing, so the track started right away.
    Playing,
    /// A track is playing, so this one waits in the queue.
    #[non_exhaustive]
    Queued {
        /// Its place in the queue: 1 plays next.
        position: usize,
    },
}

/// What a player is doing, as the client last heard.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct PlayerSnapshot {
    /// The voice channel.
    pub channel_id: Option<ChannelId>,
    /// The node it plays on.
    pub node: String,
    /// The track, if one plays.
    pub track: Option<Track>,
    /// The position in it, estimated from the node's last report.
    pub position: Duration,
    /// Whether it is paused.
    pub paused: bool,
    /// Its volume.
    pub volume: u16,
    /// Whether the node is connected to the Discord voice server.
    pub connected: bool,
    /// The round trip between the node and the Discord voice server; `None`
    /// while it is not connected.
    pub ping: Option<Duration>,
    /// The filters that are on.
    pub filters: Filters,
    /// What happens when the track finishes.
    pub repeat: Repeat,
}

/// A track to play, from [`Player::play`]; await it to play it.
#[must_use = "nothing plays until it is awaited"]
pub struct Play<'a> {
    player: &'a Player,
    track: Track,
    start_at: Option<Duration>,
    end_at: Option<Duration>,
    paused: bool,
}

impl Play<'_> {
    /// Starts at `position` instead of the beginning: to go on where a
    /// listener stopped, or to skip an intro.
    pub fn start_at(mut self, position: Duration) -> Self {
        self.start_at = Some(position);
        self
    }

    /// Ends the track at `position`, as if it were over there: the next
    /// queued track starts.
    pub fn end_at(mut self, position: Duration) -> Self {
        self.end_at = Some(position);
        self
    }

    /// Loads the track without playing it yet;
    /// [`resume`](Player::resume) starts it.
    pub fn paused(mut self) -> Self {
        self.paused = true;
        self
    }

    /// Attaches `user_data`, which comes back in the track's events (for
    /// example who asked for it), instead of the track's own.
    pub fn user_data(mut self, user_data: Value) -> Self {
        self.track.user_data = user_data;
        self
    }

    async fn send(self) -> Result<PlayerInfo, Error> {
        let Self { player, track, .. } = &self;
        let guild = player.guild;
        // The current track at once: the event that it has ended can
        // overtake the node's answer.
        let change = player
            .client
            .with_slot_mut(guild, |slot| slot.replace(track.clone()))
            .ok_or(Error::NoPlayer { guild })?;
        let mut update = play_update(track);
        update.position = self.start_at;
        update.end_time = self.end_at.map_or(Patch::Absent, Patch::Set);
        update.paused = Some(self.paused);
        let played = player.send(update).await;
        if played.is_ok() {
            player
                .client
                .with_slot_mut(guild, |slot| slot.replaced(change));
        } else {
            player.take_back(change, None);
        }
        played
    }
}

impl fmt::Debug for Play<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Play")
            .field("guild", &self.player.guild)
            .field("track", &self.track.info.title)
            .field("start_at", &self.start_at)
            .field("end_at", &self.end_at)
            .field("paused", &self.paused)
            .finish_non_exhaustive()
    }
}

impl<'a> IntoFuture for Play<'a> {
    type Output = Result<PlayerInfo, Error>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    /// Plays the track.
    ///
    /// # Errors
    ///
    /// [`Error::NoPlayer`] after the player was destroyed,
    /// [`Error::NoSession`] while its node reconnects, or the request's
    /// error.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.send())
    }
}

/// The update that plays `track`.
fn play_update(track: &Track) -> PlayerUpdate {
    PlayerUpdate {
        track: Some(TrackUpdate::Play {
            encoded: track.encoded.clone(),
            user_data: track.user_data.clone(),
        }),
        paused: Some(false),
        ..PlayerUpdate::default()
    }
}

impl Player {
    pub(crate) fn new(client: Lavalink, guild: GuildId) -> Self {
        Self { client, guild }
    }

    /// The player's guild.
    pub fn guild_id(&self) -> GuildId {
        self.guild
    }

    /// What the player is doing, or `None` once it was destroyed.
    pub fn snapshot(&self) -> Option<PlayerSnapshot> {
        let now = self.client.inner.clock.mono();
        self.client.with_slot(self.guild, |slot| PlayerSnapshot {
            channel_id: slot.channel,
            node: self.client.node_name(slot.node).to_owned(),
            track: slot.track.clone(),
            position: slot.position(now),
            paused: slot.paused,
            volume: slot.volume,
            connected: slot.state.connected,
            ping: slot.state.ping,
            filters: slot.filters.clone().unwrap_or_default(),
            repeat: slot.queue.repeat(),
        })
    }

    async fn send(&self, update: PlayerUpdate) -> Result<PlayerInfo, Error> {
        self.client.update(self.guild, update).await
    }

    /// Plays `track` now, replacing the current one (which ends with
    /// [`Replaced`](crate::model::TrackEndReason::Replaced)), and unpauses.
    /// Its [`user_data`](Track::user_data) is sent along. When this fails,
    /// the current track plays on.
    ///
    /// Await it, or say first where to start and to end, or what to attach
    /// to the track ([`Play::user_data`]):
    ///
    /// ```no_run
    /// # async fn run(player: rda_lavalink::Player, track: rda_lavalink::model::Track)
    /// # -> Result<(), rda_lavalink::Error> {
    /// use std::time::Duration;
    ///
    /// player.play(&track).start_at(Duration::from_secs(90)).await?;
    /// # Ok(()) }
    /// ```
    pub fn play(&self, track: &Track) -> Play<'_> {
        Play {
            player: self,
            track: track.clone(),
            start_at: None,
            end_at: None,
            paused: false,
        }
    }

    /// Sends `track`, which is the current one already, to the node.
    pub(crate) async fn start(&self, track: &Track) -> Result<PlayerInfo, Error> {
        self.send(play_update(track)).await
    }

    /// Pauses playback; a player that is paused already stays so.
    /// [`resume`](Self::resume) goes on where it stopped.
    ///
    /// # Errors
    ///
    /// As [`play`](Self::play).
    pub async fn pause(&self) -> Result<PlayerInfo, Error> {
        self.set_paused(true).await
    }

    /// Goes on after [`pause`](Self::pause), or starts a track that was
    /// started [`paused`](Play::paused). A player that plays goes on.
    ///
    /// # Errors
    ///
    /// As [`play`](Self::play).
    pub async fn resume(&self) -> Result<PlayerInfo, Error> {
        self.set_paused(false).await
    }

    async fn set_paused(&self, paused: bool) -> Result<PlayerInfo, Error> {
        self.send(PlayerUpdate {
            paused: Some(paused),
            ..PlayerUpdate::default()
        })
        .await
    }

    /// Jumps to `position` in the current track. Lavalink ignores it for a
    /// track that is not seekable (see [`TrackInfo::is_seekable`]).
    ///
    /// [`TrackInfo::is_seekable`]: crate::model::TrackInfo::is_seekable
    ///
    /// # Errors
    ///
    /// As [`play`](Self::play).
    pub async fn seek(&self, position: Duration) -> Result<PlayerInfo, Error> {
        self.send(PlayerUpdate {
            position: Some(position),
            ..PlayerUpdate::default()
        })
        .await
    }

    /// Sets the volume: 100 is unchanged, 0 silent, up to [`MAX_VOLUME`]
    /// (values above are clamped). Above 100 the sound may clip.
    ///
    /// # Errors
    ///
    /// As [`play`](Self::play).
    pub async fn set_volume(&self, volume: u16) -> Result<PlayerInfo, Error> {
        self.send(PlayerUpdate {
            volume: Some(volume.min(MAX_VOLUME)),
            ..PlayerUpdate::default()
        })
        .await
    }

    /// Replaces all filters; `Filters::default()` turns them off.
    ///
    /// # Errors
    ///
    /// As [`play`](Self::play).
    pub async fn set_filters(&self, filters: Filters) -> Result<PlayerInfo, Error> {
        self.send(PlayerUpdate {
            filters: Some(filters),
            ..PlayerUpdate::default()
        })
        .await
    }

    /// Stops the current track (it ends with
    /// [`Stopped`](crate::model::TrackEndReason::Stopped)) and empties the
    /// player's [queue](Self::enqueue). The player stays in the channel.
    ///
    /// # Errors
    ///
    /// As [`play`](Self::play). The queue is emptied even then.
    pub async fn stop(&self) -> Result<PlayerInfo, Error> {
        self.client
            .with_slot_mut(self.guild, |slot| slot.queue.clear());
        self.stop_track().await
    }

    async fn stop_track(&self) -> Result<PlayerInfo, Error> {
        self.send(PlayerUpdate {
            track: Some(TrackUpdate::Stop),
            ..PlayerUpdate::default()
        })
        .await
    }

    /// Plays `track` now when nothing plays and nothing waits, or puts it at
    /// the end of the player's queue: the usual `/play` of a music bot.
    ///
    /// When tracks wait although nothing plays, because the node could not
    /// play the last one, the first of them starts.
    ///
    /// Every player has a built-in [`Queue`]. When a track finishes (or
    /// fails to load), the next queued track starts by itself, honouring
    /// the [repeat mode](Self::set_repeat); after [`stop`](Self::stop), a
    /// replacing [`play`](Self::play) or [`skip`](Self::skip) the code
    /// that changed the track decides, as with [`Queue::advance`]. The
    /// queue lives as long as the player: [`destroy`](Self::destroy),
    /// [`Lavalink::leave`] or a disconnect from the channel drop it, and
    /// it moves with the player when its node goes down. A track's
    /// [`user_data`](Track::user_data) is sent along when it plays.
    ///
    /// Not using the built-in queue costs nothing: a player whose queue is
    /// empty and whose repeat mode is off never starts a track by itself.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(player: rda_lavalink::Player, track: rda_lavalink::model::Track)
    /// # -> Result<(), rda_lavalink::Error> {
    /// use rda_lavalink::player::Enqueued;
    ///
    /// let title = track.info.title.clone();
    /// let answer = match player.enqueue(track).await? {
    ///     Enqueued::Playing => format!("Playing **{title}**"),
    ///     Enqueued::Queued { position, .. } => format!("Queued **{title}** at #{position}"),
    ///     _ => format!("Added **{title}**"),
    /// };
    /// # let _ = answer;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// [`Error::NoPlayer`] after the player was destroyed; when the track
    /// should start, the errors of [`play`](Self::play) (it is then not
    /// queued either).
    pub async fn enqueue(&self, track: Track) -> Result<Enqueued, Error> {
        self.enqueue_all([track]).await
    }

    /// Adds `tracks` like [`enqueue`](Self::enqueue), in order, such as the
    /// tracks of a playlist: the first starts when nothing plays or waits, the
    /// rest wait. The result describes the first track; nothing happens for no
    /// tracks (the result is then `Queued` at the place after the last).
    ///
    /// # Examples
    ///
    /// The whole playlist for a link to one, otherwise one track. Not
    /// [`LoadResult::tracks`](crate::model::LoadResult::tracks) for
    /// everything: those of a search are the matches, of which a member wants
    /// one.
    ///
    /// ```no_run
    /// # async fn run(lavalink: rda_lavalink::Lavalink, player: rda_lavalink::Player, query: &str)
    /// # -> Result<(), rda_lavalink::Error> {
    /// use rda_lavalink::model::LoadResult;
    ///
    /// match lavalink.load(query).await? {
    ///     LoadResult::Playlist(playlist) => {
    ///         player.enqueue_all(playlist.tracks).await?;
    ///     }
    ///     found => {
    ///         player.enqueue_all(found.first().cloned()).await?;
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`enqueue`](Self::enqueue); when the first track fails to start,
    /// the others stay queued.
    pub async fn enqueue_all(
        &self,
        tracks: impl IntoIterator<Item = Track>,
    ) -> Result<Enqueued, Error> {
        let mut tracks = tracks.into_iter();
        let first = tracks.next();
        let mut waiting = None;
        let (start, result) = self
            .client
            .with_slot_mut(self.guild, |slot| {
                let Some(first) = first else {
                    let position = slot.queue.len() + 1;
                    return (None, Enqueued::Queued { position });
                };
                if slot.track.is_none() && slot.queue.is_empty() {
                    // Held as the current track at once, so a track
                    // enqueued meanwhile waits behind it.
                    slot.set_track(Some(first.clone()));
                    slot.queue.extend(tracks);
                    (Some(first), Enqueued::Playing)
                } else {
                    slot.queue.push(first);
                    if slot.track.is_none() {
                        // Those that waited longer come first.
                        waiting = slot.queue.pop();
                        slot.set_track(waiting.clone());
                    }
                    let position = slot.queue.len();
                    slot.queue.extend(tracks);
                    (None, Enqueued::Queued { position })
                }
            })
            .ok_or(Error::NoPlayer { guild: self.guild })?;
        if let Some(track) = waiting {
            self.client.play_next(self.guild, track);
        }
        if let Some(track) = start
            && let Err(error) = self.start(&track).await
        {
            self.client.with_slot_mut(self.guild, |slot| {
                if slot.plays(&track) {
                    slot.set_track(None);
                }
            });
            return Err(error);
        }
        Ok(result)
    }

    /// Skips the current track: plays the next queued one and returns it,
    /// or stops and returns `None` when the queue is empty. With
    /// [`Repeat::Queue`] the skipped track goes to the end of the queue;
    /// [`Repeat::Track`] does not hold a skip back.
    ///
    /// # Errors
    ///
    /// [`Error::NoPlayer`] after the player was destroyed, otherwise as
    /// [`play`](Self::play): the current track then plays on and the next one
    /// is first in the queue again.
    pub async fn skip(&self) -> Result<Option<Track>, Error> {
        let next = self
            .client
            .with_slot_mut(self.guild, |slot| {
                if slot.queue.repeat() == Repeat::Queue
                    && let Some(current) = slot.track.clone()
                {
                    slot.queue.push(current);
                }
                let next = slot.queue.pop()?;
                let change = slot.replace(next.clone());
                Some((next, change))
            })
            .ok_or(Error::NoPlayer { guild: self.guild })?;
        match next {
            Some((track, change)) => {
                if let Err(error) = self.start(&track).await {
                    self.take_back(change, Some(track));
                    return Err(error);
                }
                self.client
                    .with_slot_mut(self.guild, |slot| slot.replaced(change));
                Ok(Some(track))
            }
            None => {
                self.stop_track().await?;
                Ok(None)
            }
        }
    }

    /// Undoes the replacement `change` of the current track, which the node
    /// did not take: the track before it still plays, or has ended meanwhile.
    /// `skipped_to` is the track of a skip; it goes back to the queue.
    fn take_back(&self, change: u64, skipped_to: Option<Track>) {
        let start = self.client.with_slot_mut(self.guild, |slot| {
            let skipped = slot.skipped.take_if(|skipped| skipped.change == change);
            if slot.track_changes != change {
                // Something else was played meanwhile.
                return None;
            }
            if let (Some(_), Some(skipped)) = (&skipped_to, &skipped)
                && slot.queue.repeat() == Repeat::Queue
                && slot
                    .queue
                    .iter()
                    .last()
                    .is_some_and(|last| last.encoded == skipped.track.encoded)
            {
                slot.queue.remove(slot.queue.len() - 1);
            }
            match (skipped, skipped_to) {
                (Some(skipped), next) if !skipped.ended => {
                    slot.set_track(Some(skipped.track));
                    slot.end_time = skipped.end_time;
                    if let Some(next) = next {
                        slot.queue.push_next(next);
                    }
                    None
                }
                (Some(_), Some(next)) => Some(next),
                (Some(skipped), None) => {
                    let finished = TrackEndReason::Finished;
                    let next = slot.queue.advance(Some(&skipped.track), &finished);
                    slot.set_track(next.clone());
                    next
                }
                (None, next) => {
                    slot.set_track(None);
                    if let Some(next) = next {
                        slot.queue.push_next(next);
                    }
                    None
                }
            }
        });
        if let Some(next) = start.flatten() {
            self.client.play_next(self.guild, next);
        }
    }

    /// The track playing (or paused) now, as the client last heard;
    /// `None` when nothing plays or the player was destroyed.
    pub fn now_playing(&self) -> Option<Track> {
        self.client
            .with_slot(self.guild, |slot| slot.track.clone())
            .flatten()
    }

    /// The queued tracks, next first; empty after the player was
    /// destroyed.
    pub fn queue(&self) -> Vec<Track> {
        self.client
            .with_slot(self.guild, |slot| slot.queue.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Changes the player's queue with `change`, such as removing a track
    /// (`|queue| queue.remove(2)`) or emptying it (`Queue::clear`), and
    /// returns its result; `None` after the player was destroyed. Runs
    /// under the client's lock: keep it short and do not wait in it.
    pub fn with_queue<T>(&self, change: impl FnOnce(&mut Queue) -> T) -> Option<T> {
        self.client
            .with_slot_mut(self.guild, |slot| change(&mut slot.queue))
    }

    /// Sets what happens when a track finishes: play the queue once
    /// ([`Repeat::Off`], the default), repeat the track, or put finished
    /// tracks back at the end of the queue. Does nothing after the player
    /// was destroyed.
    pub fn set_repeat(&self, repeat: Repeat) {
        self.with_queue(|queue| queue.set_repeat(repeat));
    }

    /// Destroys the player and leaves the voice channel; same as
    /// [`Lavalink::leave`].
    ///
    /// # Errors
    ///
    /// [`Error::Voice`] when the leave cannot be sent to Discord.
    pub async fn destroy(&self) -> Result<(), Error> {
        self.client.leave(self.guild).await
    }
}

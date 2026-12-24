//! The mixer: turns a call's tracks into one Opus frame every 20 ms.
//!
//! A single playing Opus track at volume 1.0 is passed through: its frames
//! are sent as they are, without decoding or encoding. Anything else (PCM
//! tracks, several tracks at once, another volume, an equalizer) is decoded,
//! filtered, scaled, summed, clipped and encoded again (feature `mixer`). Without the
//! feature only Opus tracks exist and the newest playing one is sent.
//!
//! [`Mixer::frame`] is the hot path. It allocates nothing once warmed up:
//! buffers are allocated with the mixer and with each track, and a track's
//! controls are atomics (see [`track`](crate::track)).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::oneshot;

#[cfg(feature = "mixer")]
use crate::codec::{Decoder, Encoder, FRAME_LEN, MAX_PACKET_BYTES, MAX_PACKET_LEN};
#[cfg(feature = "mixer")]
use crate::equalizer::Filters;
use crate::gateway::connection::Session;
#[cfg(feature = "mixer")]
use crate::input::PcmSource;
use crate::input::{Input, InputError, InputKind, OpusSource, SeekError};
use crate::pacer::FRAME;
use crate::track::{Shared, TrackEnd, TrackId};

/// What a call's handles ask of its mixer.
pub(crate) enum Command {
    /// Plays `track`; with `only`, every other track ends
    /// ([`TrackEnd::Replaced`]).
    Play { track: Track, only: bool },
    /// Ends every track ([`TrackEnd::Stopped`]).
    StopAll,
    /// Pauses or resumes the whole call.
    Pause(bool),
    Seek {
        track: TrackId,
        position: Duration,
        reply: oneshot::Sender<Result<(), SeekError>>,
    },
    /// Changes a track's volume to `volume` over a time, and then ends it
    /// with `stop`.
    Fade {
        track: TrackId,
        volume: f32,
        over: Duration,
        stop: bool,
    },
    /// Encodes from now on with this many bits per second.
    #[cfg(feature = "mixer")]
    Bitrate(u32),
    /// Changes how a track sounds; `None` leaves it as it is in the input.
    #[cfg(feature = "mixer")]
    Equalize {
        track: TrackId,
        filters: Option<Filters>,
    },
    /// A track's controls changed.
    Changed,
    /// Send over this new session (from the call's driver).
    Connect(Box<Session>),
    /// The session is gone: stop sending, keep the tracks.
    Disconnect,
    /// The call ended: close the audio, end the tracks, stop the thread,
    /// then answer.
    Shutdown(oneshot::Sender<()>),
}

/// The room reserved for frames of Opus input.
const FRAME_CAPACITY: usize = 1500;
/// Tracks a mixer has room for before it allocates.
const TRACK_CAPACITY: usize = 8;

/// Decoded audio of an Opus track not mixed yet.
#[cfg(feature = "mixer")]
struct Decoded {
    decoder: Decoder,
    pcm: Vec<f32>,
    start: usize,
    end: usize,
}

enum Source {
    Opus {
        source: Box<dyn OpusSource>,
        /// Holds the next frame while decoding.
        #[cfg(feature = "mixer")]
        frame: Vec<u8>,
        #[cfg(feature = "mixer")]
        decoded: Option<Decoded>,
    },
    #[cfg(feature = "mixer")]
    Pcm(Box<dyn PcmSource>),
}

/// A change of a track's volume over several frames.
struct Fade {
    from: f32,
    to: f32,
    /// Frames played since it started, of `frames`.
    frame: u32,
    /// At least 1.
    frames: u32,
    /// Whether the track ends with it.
    stop: bool,
}

impl Fade {
    /// The volume at the start of `frame`.
    fn at(&self, frame: u32) -> f32 {
        if frame >= self.frames {
            return self.to;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "a rounding error in the volume is not audible"
        )]
        let part = frame as f32 / self.frames as f32;
        self.from + (self.to - self.from) * part
    }
}

/// A track as the mixer owns it.
pub(crate) struct Track {
    id: TrackId,
    shared: Arc<Shared>,
    source: Source,
    fade: Option<Fade>,
    /// Where it starts.
    pub(crate) start_at: Duration,
    /// How long it plays, as far as that is known.
    #[cfg(feature = "test-util")]
    pub(crate) length: Option<Duration>,
    #[cfg(feature = "mixer")]
    pub(crate) filters: Option<Filters>,
    /// The source's underruns counted so far.
    #[cfg(feature = "mixer")]
    underruns: u64,
}

impl Drop for Track {
    fn drop(&mut self) {
        // A track dropped without a recorded end (the call ended) was
        // stopped; handles waiting for the end learn it.
        self.shared.finish(TrackEnd::Stopped);
    }
}

impl Track {
    /// A track playing `input`, with everything it needs allocated now
    /// (not on the mixer's hot path).
    pub(crate) fn new(id: TrackId, shared: Arc<Shared>, input: Input) -> Self {
        let source = match input.kind {
            InputKind::Opus(source) => Source::Opus {
                source,
                #[cfg(feature = "mixer")]
                frame: Vec::with_capacity(FRAME_CAPACITY),
                #[cfg(feature = "mixer")]
                decoded: Decoder::new()
                    .inspect_err(|error| tracing::warn!(%error, "no decoder for a track"))
                    .ok()
                    .map(|decoder| Decoded {
                        decoder,
                        pcm: vec![0.0; MAX_PACKET_LEN],
                        start: 0,
                        end: 0,
                    }),
            },
            #[cfg(feature = "mixer")]
            InputKind::Pcm(source) => Source::Pcm(source),
        };
        Self {
            id,
            shared,
            source,
            fade: None,
            start_at: Duration::ZERO,
            #[cfg(feature = "test-util")]
            length: None,
            #[cfg(feature = "mixer")]
            filters: None,
            #[cfg(feature = "mixer")]
            underruns: 0,
        }
    }

    /// Starts a fade from the current volume.
    pub(crate) fn fade_to(&mut self, volume: f32, over: Duration, stop: bool) {
        let from = self.shared.volume();
        let frames = u32::try_from(over.as_nanos().div_ceil(FRAME.as_nanos())).unwrap_or(u32::MAX);
        if frames == 0 || (stop && self.shared.is_paused()) {
            self.fade = None;
            self.shared.move_volume(from, volume);
            if stop {
                self.shared.request_stop();
            }
            return;
        }
        self.fade = Some(Fade {
            from,
            to: volume,
            frame: 0,
            frames,
            stop,
        });
    }

    /// The volumes at the start and at the end of the next frame; moves a
    /// running fade on by that frame.
    fn volumes(&mut self) -> (f32, f32) {
        if let Some(fade) = &mut self.fade {
            let start = fade.at(fade.frame);
            let end = fade.at(fade.frame + 1);
            if self.shared.move_volume(start, end) {
                fade.frame += 1;
                if fade.frame >= fade.frames {
                    if fade.stop {
                        self.shared.request_stop();
                    }
                    self.fade = None;
                }
                return (start, end);
            }
            // A handle set another volume.
            self.fade = None;
        }
        let volume = self.shared.volume();
        (volume, volume)
    }

    /// The source's underruns since the last call.
    #[cfg(feature = "mixer")]
    fn new_underruns(&mut self) -> u64 {
        let Source::Pcm(source) = &self.source else {
            return 0;
        };
        let total = source.underruns();
        let new = total.saturating_sub(self.underruns);
        self.underruns = total;
        new
    }

    /// Whether the track takes part in the next frame.
    fn is_live(&self) -> bool {
        !self.shared.is_paused()
    }

    /// Goes back to the start at the end of the input, if the track repeats;
    /// `false` when it ends. `heard` says that this playback already gave
    /// audio to the frame being made.
    fn again(&mut self, heard: bool) -> Result<bool, InputError> {
        // An input without audio would go round without an end.
        if !heard && self.shared.at_start() || self.shared.repeats() == 0 {
            return Ok(false);
        }
        match self.seek(Duration::ZERO) {
            // Counted once the position is back at the start: the other way
            // round, a queue could see the last playback at its end and blend
            // over a playback too early.
            Ok(()) => Ok(self.shared.take_repeat()),
            Err(SeekError::Failed(error)) => Err(error),
            Err(_) => Ok(false),
        }
    }

    /// Sends the next frame of an Opus track as it is. `Ok(false)` at the
    /// end.
    fn pass_through(&mut self, packet: &mut Vec<u8>) -> Result<bool, InputError> {
        loop {
            if self.next_packet(packet)? {
                return Ok(true);
            }
            if !self.again(false)? {
                return Ok(false);
            }
        }
    }

    fn next_packet(&mut self, packet: &mut Vec<u8>) -> Result<bool, InputError> {
        match &mut self.source {
            Source::Opus {
                source,
                #[cfg(feature = "mixer")]
                decoded,
                ..
            } => {
                // Audio decoded for mixing is dropped: passing through
                // continues with the next frame.
                #[cfg(feature = "mixer")]
                if let Some(decoded) = decoded {
                    decoded.start = decoded.end;
                }
                packet.clear();
                source.next_frame(packet)
            }
            #[cfg(feature = "mixer")]
            Source::Pcm(_) => Ok(false),
        }
    }

    /// Fills `pcm` with the track's next frame of samples and returns how
    /// many it wrote: fewer than a frame at the end.
    #[cfg(feature = "mixer")]
    fn fill(&mut self, pcm: &mut [f32; FRAME_LEN]) -> Result<usize, InputError> {
        let mut filled = 0;
        // Where this playback starts in the frame, if the track repeats.
        let mut from = 0;
        while filled < FRAME_LEN {
            let written = match &mut self.source {
                Source::Pcm(source) => source.read(&mut pcm[filled..])?,
                Source::Opus {
                    source,
                    frame,
                    decoded,
                } => {
                    let Some(decoded) = decoded else {
                        return Err(InputError::new("the track has no Opus decoder"));
                    };
                    if decoded.start == decoded.end {
                        frame.clear();
                        decoded.start = 0;
                        // At the end of the input nothing is written, and the
                        // track may start again below.
                        decoded.end = if !source.next_frame(frame)? {
                            0
                        } else {
                            match decoded.decoder.decode(frame, &mut decoded.pcm) {
                                Ok(samples) => samples,
                                Err(error) => {
                                    // A broken frame is concealed, not fatal.
                                    tracing::debug!(%error, "concealing an undecodable frame");
                                    let mut concealed = [0.0; FRAME_LEN];
                                    let _ = decoded.decoder.conceal(&mut concealed);
                                    decoded.pcm[..FRAME_LEN].copy_from_slice(&concealed);
                                    FRAME_LEN
                                }
                            }
                        };
                    }
                    let count = (decoded.end - decoded.start).min(FRAME_LEN - filled);
                    pcm[filled..filled + count]
                        .copy_from_slice(&decoded.pcm[decoded.start..decoded.start + count]);
                    decoded.start += count;
                    count
                }
            };
            if written == 0 {
                if self.again(filled > from)? {
                    from = filled;
                    continue;
                }
                break;
            }
            filled += written;
        }
        if let Some(filters) = &mut self.filters {
            filters.run(&mut pcm[..filled]);
        }
        Ok(filled)
    }

    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        match &mut self.source {
            Source::Opus {
                source,
                #[cfg(feature = "mixer")]
                decoded,
                ..
            } => {
                source.seek(position)?;
                #[cfg(feature = "mixer")]
                if let Some(decoded) = decoded {
                    decoded.decoder.reset();
                    decoded.start = decoded.end;
                }
            }
            #[cfg(feature = "mixer")]
            Source::Pcm(source) => source.seek(position)?,
        }
        self.shared.set_position(position);
        Ok(())
    }

    /// A handle of this track.
    #[cfg(feature = "test-util")]
    pub(crate) fn handle(
        &self,
        mixer: tokio::sync::mpsc::UnboundedSender<Command>,
    ) -> crate::TrackHandle {
        crate::TrackHandle::new(self.id, Arc::clone(&self.shared), mixer).with_duration(self.length)
    }

    #[cfg(feature = "mixer")]
    fn is_opus(&self) -> bool {
        matches!(self.source, Source::Opus { .. })
    }
}

/// Runs code of a track's source, which may be the application's own: a
/// panic there fails the track instead of ending the call's audio for good.
fn guarded<T>(run: impl FnOnce() -> T) -> Result<T, InputError> {
    // The track is dropped after a panic (or, after one in a seek, asked
    // for its next frame), so no half-changed state is relied on.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
        .map_err(|_| InputError::new("the audio source panicked"))
}

/// Adds `samples` to `mix`, with the volume going from `start` to `end`
/// over a whole frame.
#[cfg(feature = "mixer")]
fn add(mix: &mut [f32; FRAME_LEN], samples: &[f32], start: f32, end: f32) {
    if start == end {
        for (mixed, sample) in mix.iter_mut().zip(samples) {
            *mixed += sample * start;
        }
        return;
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "a frame has far fewer samples than an f32 can count"
    )]
    let step = (end - start) / (FRAME_LEN / 2) as f32;
    let mut volume = start;
    let mix = mix.as_chunks_mut::<2>().0;
    for (mixed, pair) in mix.iter_mut().zip(samples.as_chunks::<2>().0) {
        mixed[0] += pair[0] * volume;
        mixed[1] += pair[1] * volume;
        volume += step;
    }
}

/// The tracks of one call and the buffers to mix them.
pub(crate) struct Mixer {
    tracks: Vec<Track>,
    paused: bool,
    /// The frame to send, after [`frame`](Self::frame) returned `true`.
    pub(crate) packet: Vec<u8>,
    /// Tracks that ended, for the call's events.
    ended: Vec<(TrackId, TrackEnd)>,
    /// Frames in which a track's audio was not ready, since the player
    /// took them last.
    pub(crate) underruns: u64,
    #[cfg(feature = "mixer")]
    mixing: Option<Mixing>,
}

/// What mixing and encoding need.
#[cfg(feature = "mixer")]
struct Mixing {
    encoder: Encoder,
    mix: Box<[f32; FRAME_LEN]>,
    track: Box<[f32; FRAME_LEN]>,
}

impl Mixer {
    pub(crate) fn new() -> Self {
        Self {
            tracks: Vec::with_capacity(TRACK_CAPACITY),
            paused: false,
            packet: Vec::with_capacity(FRAME_CAPACITY.max(Self::max_packet())),
            ended: Vec::with_capacity(TRACK_CAPACITY),
            underruns: 0,
            #[cfg(feature = "mixer")]
            mixing: Encoder::new()
                .inspect_err(|error| tracing::warn!(%error, "no Opus encoder; mixing is off"))
                .ok()
                .map(|encoder| Mixing {
                    encoder,
                    mix: Box::new([0.0; FRAME_LEN]),
                    track: Box::new([0.0; FRAME_LEN]),
                }),
        }
    }

    fn max_packet() -> usize {
        #[cfg(feature = "mixer")]
        return MAX_PACKET_BYTES;
        #[cfg(not(feature = "mixer"))]
        return 0;
    }

    /// Applies a command from the call's handles.
    pub(crate) fn command(&mut self, command: Command) {
        match command {
            Command::Play { mut track, only } => {
                if only {
                    self.end_all(TrackEnd::Replaced);
                }
                let from = track.start_at;
                if !from.is_zero()
                    && let Err(error) = guarded(|| track.seek(from))
                        .unwrap_or_else(|error| Err(SeekError::Failed(error)))
                {
                    tracing::debug!(%error, "a track starts at its beginning");
                }
                self.tracks.push(track);
            }
            Command::StopAll => self.end_all(TrackEnd::Stopped),
            Command::Pause(paused) => self.paused = paused,
            Command::Seek {
                track,
                position,
                reply,
            } => {
                let result = match self.tracks.iter_mut().find(|t| t.id == track) {
                    Some(track) => guarded(|| track.seek(position))
                        .unwrap_or_else(|error| Err(SeekError::Failed(error))),
                    None => Err(SeekError::Ended),
                };
                let _ = reply.send(result);
            }
            Command::Fade {
                track,
                volume,
                over,
                stop,
            } => {
                if let Some(track) = self.tracks.iter_mut().find(|t| t.id == track) {
                    track.fade_to(volume, over, stop);
                }
            }
            #[cfg(feature = "mixer")]
            Command::Bitrate(bits) => {
                if let Some(mixing) = &mut self.mixing
                    && let Err(error) = mixing.encoder.set_bitrate(bits)
                {
                    tracing::warn!(%error, bits, "the bitrate stays as it is");
                }
            }
            #[cfg(feature = "mixer")]
            Command::Equalize { track, mut filters } => {
                if let Some(track) = self.tracks.iter_mut().find(|t| t.id == track) {
                    if let (Some(new), Some(old)) = (&mut filters, &track.filters) {
                        new.continue_from(old);
                    }
                    track.filters = filters;
                }
            }
            // The others concern the mixer thread, which handles them.
            Command::Changed | Command::Connect(_) | Command::Disconnect | Command::Shutdown(_) => {
            }
        }
        // Not left to the next frame: without audio to send there is none.
        self.end_stopped();
    }

    /// Ends the tracks stopped through their handles.
    fn end_stopped(&mut self) {
        let mut index = 0;
        while index < self.tracks.len() {
            if self.tracks[index].shared.stop_requested() {
                self.end(index, TrackEnd::Stopped);
            } else {
                index += 1;
            }
        }
    }

    /// Ends every track that is not paused, as if it had come this far.
    #[cfg(feature = "test-util")]
    pub(crate) fn end_live(&mut self, reason: &TrackEnd) {
        while let Some(index) = self.tracks.iter().position(Track::is_live) {
            let track = &self.tracks[index];
            if *reason == TrackEnd::Finished {
                // All of it was heard.
                let heard = track.length.unwrap_or(FRAME).max(FRAME);
                track.shared.set_position(heard);
            }
            self.end(index, reason.clone());
        }
    }

    /// Whether a frame would carry audio: the call is not paused and a
    /// track plays.
    pub(crate) fn has_audio(&self) -> bool {
        !self.paused
            && self
                .tracks
                .iter()
                .any(|track| track.is_live() && !track.shared.stop_requested())
    }

    /// Takes the tracks that ended since the last call.
    pub(crate) fn drain_ended(&mut self) -> std::vec::Drain<'_, (TrackId, TrackEnd)> {
        self.ended.drain(..)
    }

    /// Ends every track with `reason`.
    pub(crate) fn end_all(&mut self, reason: TrackEnd) {
        for track in self.tracks.drain(..) {
            track.shared.finish(reason.clone());
            self.ended.push((track.id, reason.clone()));
        }
    }

    fn end(&mut self, index: usize, reason: TrackEnd) {
        let track = self.tracks.remove(index);
        track.shared.finish(reason.clone());
        self.ended.push((track.id, reason));
    }

    /// Produces the next frame into `packet`; `false` when
    /// there is no audio this frame (nothing plays, or everything is
    /// paused or just ended).
    pub(crate) fn frame(&mut self) -> bool {
        self.end_stopped();
        if self.paused {
            return false;
        }
        let mut live = self.tracks.iter().enumerate().filter(|(_, t)| t.is_live());
        let Some((first, _)) = live.next() else {
            return false;
        };
        let several = live.next().is_some();
        #[cfg(feature = "mixer")]
        {
            let track = &self.tracks[first];
            let unchanged =
                track.fade.is_none() && track.filters.is_none() && track.shared.volume() == 1.0;
            let pass = !several && track.is_opus() && unchanged;
            if pass || self.mixing.is_none() {
                return self.pass_through(first);
            }
            self.mix()
        }
        #[cfg(not(feature = "mixer"))]
        {
            // Without mixing only one track can be heard: the newest.
            let newest = if several {
                self.tracks
                    .iter()
                    .rposition(Track::is_live)
                    .unwrap_or(first)
            } else {
                first
            };
            self.pass_through(newest)
        }
    }

    fn pass_through(&mut self, index: usize) -> bool {
        let track = &mut self.tracks[index];
        // The volume has no effect here, but a fade still ends its track.
        track.volumes();
        let packet = &mut self.packet;
        match guarded(|| track.pass_through(packet)).and_then(|result| result) {
            Ok(true) => {
                track.shared.played();
                true
            }
            Ok(false) => {
                self.end(index, TrackEnd::Finished);
                false
            }
            Err(error) => {
                self.end(index, TrackEnd::Failed(error));
                false
            }
        }
    }

    /// Mixes every live track into one encoded frame.
    #[cfg(feature = "mixer")]
    fn mix(&mut self) -> bool {
        let Some(mixing) = &mut self.mixing else {
            return false;
        };
        mixing.mix.fill(0.0);
        let mut contributed = false;
        let mut index = 0;
        while index < self.tracks.len() {
            let track = &mut self.tracks[index];
            if !track.is_live() {
                index += 1;
                continue;
            }
            let (start, end) = track.volumes();
            let samples = &mut mixing.track;
            let filled = guarded(|| {
                let filled = track.fill(samples);
                (filled, track.new_underruns())
            });
            let filled = filled.and_then(|(filled, underruns)| {
                self.underruns += underruns;
                filled
            });
            if let Ok(count) = &filled
                && *count > 0
            {
                add(&mut mixing.mix, &mixing.track[..*count], start, end);
                track.shared.played();
                contributed = true;
            }
            match filled {
                Ok(count) if count == FRAME_LEN => index += 1,
                Ok(_) => {
                    let track = self.tracks.remove(index);
                    track.shared.finish(TrackEnd::Finished);
                    self.ended.push((track.id, TrackEnd::Finished));
                }
                Err(error) => {
                    let track = self.tracks.remove(index);
                    track.shared.finish(TrackEnd::Failed(error.clone()));
                    self.ended.push((track.id, TrackEnd::Failed(error)));
                }
            }
        }
        if !contributed {
            // Every live track ended exactly at the end of its audio.
            return false;
        }
        for sample in mixing.mix.iter_mut() {
            *sample = sample.clamp(-1.0, 1.0);
        }
        match mixing.encoder.encode(&mixing.mix, &mut self.packet) {
            Ok(()) => true,
            Err(error) => {
                tracing::debug!(%error, "could not encode a mixed frame");
                false
            }
        }
    }
}

#[cfg(test)]
mod tests;

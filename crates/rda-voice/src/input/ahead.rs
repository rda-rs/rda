//! Audio made on a thread of its own, ahead of what plays.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::time::Duration;

use super::pcm::CHANNELS;
use super::{InputError, SeekError};

/// Samples per block handed to the mixer: 20 ms of stereo.
pub(super) const BLOCK: usize = 1_920;
/// Blocks made ahead: half a second.
const AHEAD: usize = 25;

/// Makes 48 kHz stereo samples; may block.
pub(super) trait Produce: Send + 'static {
    /// Appends the next samples to `output`; `false` at the end.
    fn next(&mut self, output: &mut Vec<f32>) -> Result<bool, InputError>;

    /// Goes on at `position`, also after the end; `false` when that is past
    /// the end.
    fn seek(&mut self, position: Duration) -> Result<bool, InputError>;
}

/// The mixer's side of a [`Produce`] on its thread. Reading never blocks;
/// dropping it ends the thread.
pub(super) struct Ahead {
    messages: Receiver<Message>,
    /// Returns used blocks to the decoder. A message also wakes a decoder
    /// that waits at the end of the file, and dropping it ends the thread.
    used: SyncSender<Vec<f32>>,
    jump: Arc<Jump>,
    /// The number of the last jump; older messages are out of date.
    number: u64,
    block: Vec<f32>,
    /// Samples of `block` already played.
    played: usize,
    ended: bool,
    /// Whether the decoder is expected to need a moment: at the start and
    /// after a jump.
    starting: bool,
    underruns: u64,
    can_seek: bool,
}

/// Where the mixer wants to go on.
#[derive(Default)]
struct Jump {
    /// Counts the jumps; written after `nanoseconds`.
    number: AtomicU64,
    nanoseconds: AtomicU64,
}

struct Message {
    /// The jump this belongs to.
    number: u64,
    content: Content,
}

enum Content {
    Samples(Vec<f32>),
    End(Result<(), InputError>),
}

impl Ahead {
    /// Starts the thread.
    pub(super) fn start(producer: impl Produce, can_seek: bool) -> Result<Self, InputError> {
        let (send, messages) = sync_channel(AHEAD);
        let (used, returned) = sync_channel(AHEAD);
        let jump = Arc::new(Jump::default());
        let jumps = Arc::clone(&jump);
        std::thread::Builder::new()
            .name("rda-voice-decode".to_owned())
            .spawn(move || run(producer, &send, &returned, &jumps))
            .map_err(|error| InputError::new(format!("cannot start the decoder: {error}")))?;
        Ok(Self {
            messages,
            used,
            jump,
            number: 0,
            block: Vec::new(),
            played: 0,
            ended: false,
            starting: true,
            underruns: 0,
            can_seek,
        })
    }

    /// Blocks until the first samples are there.
    ///
    /// # Errors
    ///
    /// The producer's error, or that there is no audio.
    pub(super) fn wait(&mut self) -> Result<(), InputError> {
        match self.messages.recv().map(|message| message.content) {
            Ok(Content::Samples(block)) => {
                self.block = block;
                Ok(())
            }
            Ok(Content::End(Err(error))) => Err(error),
            Ok(Content::End(Ok(()))) => Err(InputError::new("the input has no audio")),
            Err(_) => Err(InputError::new("the decoder failed on this file")),
        }
    }

    fn give_back(&mut self, mut block: Vec<f32>) {
        block.clear();
        // When there is no room, the decoder has enough blocks.
        let _ = self.used.try_send(block);
    }

    /// See [`PcmSource::read`](super::PcmSource::read).
    pub(super) fn read(&mut self, samples: &mut [f32]) -> Result<usize, InputError> {
        let wanted = samples.len() / CHANNELS * CHANNELS;
        while !self.ended && self.played == self.block.len() {
            match self.messages.try_recv() {
                Ok(message) if message.number != self.number => {
                    if let Content::Samples(block) = message.content {
                        self.give_back(block);
                    }
                }
                Ok(message) => match message.content {
                    Content::Samples(block) => {
                        let old = std::mem::replace(&mut self.block, block);
                        self.played = 0;
                        self.give_back(old);
                    }
                    Content::End(result) => {
                        self.ended = true;
                        result?;
                    }
                },
                Err(TryRecvError::Empty) => {
                    // Not decoded yet. 0 would end the track.
                    if !self.starting {
                        self.underruns += 1;
                    }
                    samples[..wanted].fill(0.0);
                    return Ok(wanted);
                }
                Err(TryRecvError::Disconnected) => {
                    self.ended = true;
                    return Err(InputError::new("the decoder failed on this file"));
                }
            }
        }
        let rest = &self.block[self.played..];
        let count = rest.len().min(wanted);
        samples[..count].copy_from_slice(&rest[..count]);
        self.played += count;
        self.starting = false;
        Ok(count)
    }

    /// Continues at `position` as soon as the decoder is there, usually
    /// within one or two frames; until then the track is silent. If the
    /// file turns out to be damaged there, the track ends with that error.
    pub(super) fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        if !self.can_seek {
            return Err(SeekError::Unsupported);
        }
        let nanoseconds = u64::try_from(position.as_nanos()).unwrap_or(u64::MAX);
        self.number += 1;
        self.jump.nanoseconds.store(nanoseconds, Ordering::Release);
        self.jump.number.store(self.number, Ordering::Release);
        self.played = self.block.len();
        self.ended = false;
        self.starting = true;
        // The decoder may be waiting for room or, at the end, for a block.
        while let Ok(message) = self.messages.try_recv() {
            if let Content::Samples(block) = message.content {
                self.give_back(block);
            }
        }
        self.give_back(Vec::new());
        Ok(())
    }

    /// The silent frames since the start, without the moment the decoder
    /// needs at the start and after a jump.
    pub(super) fn underruns(&self) -> u64 {
        self.underruns
    }
}

/// The decoder's thread: decodes ahead until the source is dropped.
fn run(
    mut decoder: impl Produce,
    messages: &SyncSender<Message>,
    returned: &Receiver<Vec<f32>>,
    jump: &Jump,
) {
    let mut number = 0;
    let mut decoded = Vec::new();
    let mut ended = false;
    loop {
        let wanted = jump.number.load(Ordering::Acquire);
        let mut result = Ok(true);
        if wanted != number {
            number = wanted;
            ended = false;
            decoded.clear();
            let nanoseconds = jump.nanoseconds.load(Ordering::Acquire);
            result = decoder.seek(Duration::from_nanos(nanoseconds));
        }
        if ended {
            // Nothing to do until the next jump, which sends a block.
            if returned.recv().is_err() {
                return;
            }
            continue;
        }
        while matches!(result, Ok(true)) && decoded.len() < BLOCK {
            result = decoder.next(&mut decoded);
        }
        ended = !matches!(result, Ok(true));
        let full = decoded.len() / BLOCK * BLOCK;
        let ready = if ended { decoded.len() } else { full };
        for samples in decoded[..ready].chunks(BLOCK) {
            let mut block = returned
                .try_recv()
                .unwrap_or_else(|_| Vec::with_capacity(BLOCK));
            block.extend_from_slice(samples);
            let content = Content::Samples(block);
            if messages.send(Message { number, content }).is_err() {
                return;
            }
        }
        decoded.drain(..ready);
        if ended {
            let content = Content::End(result.map(|_| ()));
            if messages.send(Message { number, content }).is_err() {
                return;
            }
        }
    }
}

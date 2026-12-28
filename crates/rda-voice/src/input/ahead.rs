//! Audio made on a thread of its own, ahead of what plays.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel};
use std::time::Duration;

#[cfg(feature = "mixer")]
use super::pcm::CHANNELS;
use super::{InputError, SeekError};
use crate::rtp::SILENCE_FRAME;

/// Samples per block handed to the mixer: 20 ms of stereo.
pub(super) const BLOCK: usize = 1_920;
/// Blocks made ahead: half a second.
const AHEAD: usize = 25;

/// Makes 48 kHz stereo samples or the bytes of Opus packets; may block.
pub(super) trait Produce: Send + 'static {
    /// `f32` for samples, `u8` for packets.
    type Unit: Copy + Send + 'static;
    /// Whether each [`next`](Self::next) makes one block, a packet, instead
    /// of samples to cut into blocks.
    const WHOLE: bool = false;

    /// Appends the next samples, or the next packet, to `output`; `false` at
    /// the end.
    fn next(&mut self, output: &mut Vec<Self::Unit>) -> Result<bool, InputError>;

    /// Goes on at `position`, also after the end; `false` when that is past
    /// the end.
    fn seek(&mut self, position: Duration) -> Result<bool, InputError>;
}

/// The mixer's side of a [`Produce`] on its thread. Reading never blocks;
/// dropping it ends the thread.
pub(super) struct Ahead<T = f32> {
    messages: Receiver<Message<T>>,
    /// The first message after a jump, if it came during the jump.
    first: Option<Message<T>>,
    /// Returns used blocks to the decoder. A message also wakes a decoder
    /// that waits at the end of the file, and dropping it ends the thread.
    used: SyncSender<Vec<T>>,
    jump: Arc<Jump>,
    /// The number of the last jump; older messages are out of date.
    number: u64,
    block: Vec<T>,
    /// How much of `block` already played.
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

struct Message<T> {
    /// The jump this belongs to.
    number: u64,
    content: Content<T>,
}

enum Content<T> {
    Samples(Vec<T>),
    End(Result<(), InputError>),
}

/// What there is to play next.
enum Next {
    /// The rest of the current block.
    Block,
    /// Nothing yet.
    Late,
    End,
}

impl<T: Copy + Send + 'static> Ahead<T> {
    /// Starts the thread.
    pub(super) fn start(
        producer: impl Produce<Unit = T>,
        can_seek: bool,
    ) -> Result<Self, InputError> {
        let (send, messages) = sync_channel(AHEAD);
        let (used, returned) = sync_channel(AHEAD);
        let jump = Arc::new(Jump::default());
        let jumps = Arc::clone(&jump);
        std::thread::Builder::new()
            .name("rda-voice-decode".to_owned())
            .spawn(move || run(producer, &send, &returned, &jumps))
            .map_err(|error| {
                InputError::with_source(format!("cannot start the decoder: {error}"), error)
            })?;
        Ok(Self {
            messages,
            first: None,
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
    #[cfg(feature = "mixer")]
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

    fn give_back(&mut self, mut block: Vec<T>) {
        block.clear();
        // When there is no room, the decoder has enough blocks.
        let _ = self.used.try_send(block);
    }

    /// Goes to the next block when the current one has played.
    fn advance(&mut self) -> Result<Next, InputError> {
        while self.played == self.block.len() {
            if self.ended {
                self.starting = false;
                return Ok(Next::End);
            }
            let first = self.first.take();
            match first.map_or_else(|| self.messages.try_recv(), Ok) {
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
                    if !self.starting {
                        self.underruns += 1;
                    }
                    return Ok(Next::Late);
                }
                Err(TryRecvError::Disconnected) => {
                    self.ended = true;
                    return Err(InputError::new("the decoder failed on this file"));
                }
            }
        }
        self.starting = false;
        Ok(Next::Block)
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
        self.first = None;
        // The decoder may be waiting for room or, at the end, for a block. It
        // may also have jumped by now, and that message counts.
        while let Ok(message) = self.messages.try_recv() {
            if message.number == self.number {
                self.first = Some(message);
                break;
            }
            if let Content::Samples(block) = message.content {
                self.give_back(block);
            }
        }
        self.give_back(Vec::new());
        Ok(())
    }

    /// The silent frames since the start, without the moment the decoder
    /// needs at the start and after a jump.
    #[cfg_attr(not(feature = "mixer"), expect(dead_code))]
    pub(super) fn underruns(&self) -> u64 {
        self.underruns
    }
}

#[cfg(feature = "mixer")]
impl Ahead<f32> {
    /// See [`PcmSource::read`](super::PcmSource::read).
    pub(super) fn read(&mut self, samples: &mut [f32]) -> Result<usize, InputError> {
        let wanted = samples.len() / CHANNELS * CHANNELS;
        match self.advance()? {
            Next::Block => {
                let rest = &self.block[self.played..];
                let count = rest.len().min(wanted);
                samples[..count].copy_from_slice(&rest[..count]);
                self.played += count;
                Ok(count)
            }
            // 0 would end the track.
            Next::Late => {
                samples[..wanted].fill(0.0);
                Ok(wanted)
            }
            Next::End => Ok(0),
        }
    }
}

impl Ahead<u8> {
    /// See [`OpusSource::next_frame`](super::OpusSource::next_frame).
    pub(super) fn packet(&mut self, packet: &mut Vec<u8>) -> Result<bool, InputError> {
        match self.advance()? {
            Next::Block => {
                packet.extend_from_slice(&self.block);
                self.played = self.block.len();
            }
            Next::Late => packet.extend_from_slice(&SILENCE_FRAME),
            Next::End => return Ok(false),
        }
        Ok(true)
    }
}

/// The decoder's thread: decodes ahead until the source is dropped.
fn run<P: Produce>(
    mut decoder: P,
    messages: &SyncSender<Message<P::Unit>>,
    returned: &Receiver<Vec<P::Unit>>,
    jump: &Jump,
) {
    let mut number = 0;
    let mut decoded = Vec::new();
    let mut ended = false;
    let least = if P::WHOLE { 1 } else { BLOCK };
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
        while matches!(result, Ok(true)) && decoded.len() < least {
            result = decoder.next(&mut decoded);
        }
        ended = !matches!(result, Ok(true));
        let size = if P::WHOLE {
            decoded.len().max(1)
        } else {
            BLOCK
        };
        let full = decoded.len() / size * size;
        let ready = if ended { decoded.len() } else { full };
        for samples in decoded[..ready].chunks(size) {
            let mut block = returned
                .try_recv()
                .unwrap_or_else(|_| Vec::with_capacity(size));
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Packets with their number, one per millisecond, of which there are
    /// [`LENGTH`].
    struct Numbers(u64);

    const LENGTH: u64 = 1_000_000;

    impl Produce for Numbers {
        type Unit = u8;
        const WHOLE: bool = true;

        fn next(&mut self, output: &mut Vec<u8>) -> Result<bool, InputError> {
            if self.0 >= LENGTH {
                return Ok(false);
            }
            output.extend_from_slice(&self.0.to_le_bytes());
            self.0 += 1;
            Ok(true)
        }

        fn seek(&mut self, position: Duration) -> Result<bool, InputError> {
            self.0 = u64::try_from(position.as_millis()).unwrap();
            Ok(self.0 < LENGTH)
        }
    }

    /// The next packet that is no silence; `None` at the end.
    fn next(ahead: &mut Ahead<u8>) -> Option<u64> {
        loop {
            let mut packet = Vec::new();
            if !ahead.packet(&mut packet).unwrap() {
                return None;
            }
            if packet != SILENCE_FRAME {
                return Some(u64::from_le_bytes(packet.try_into().unwrap()));
            }
            std::thread::yield_now();
        }
    }

    /// The thread may be at the new place while the jump still throws the old
    /// packets away.
    #[test]
    fn nothing_after_a_jump_is_lost() {
        let mut ahead = Ahead::start(Numbers(0), true).unwrap();
        for jump in 1..5_000 {
            let place = jump * 100;
            ahead.seek(Duration::from_millis(place)).unwrap();
            assert_eq!(next(&mut ahead), Some(place));
            assert_eq!(next(&mut ahead), Some(place + 1));
        }
        for _ in 0..500 {
            ahead.seek(Duration::from_millis(5)).unwrap();
            ahead.seek(Duration::from_millis(LENGTH)).unwrap();
            assert_eq!(next(&mut ahead), None);
        }
    }
}

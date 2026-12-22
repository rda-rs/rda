//! One source heard in many calls.
//!
//! The listeners pull: whichever call needs a frame first reads it from
//! the source, and the others find it in a ring of the last second. So the
//! source needs no task or clock of its own, runs at the pace of the
//! calls, and rests while nobody plays it.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Mutex};

#[cfg(feature = "mixer")]
use super::PcmSource;
use super::{Input, InputError, InputKind, OpusSource};
#[cfg(feature = "mixer")]
use crate::codec::{Encoder, FRAME_LEN};

/// How many frames are kept for listeners that are behind: one second.
const KEPT: usize = 50;

/// One [`Input`] that plays in any number of calls at once, all of them at
/// the same place: a radio station, an announcement or a live event.
///
/// The source is read once and, if it is not Opus already, encoded once,
/// however many calls play it. Each call gets its own track from
/// [`input`](Self::input), with its own volume, filters and end.
///
/// - A call that joins later hears what plays now, not the beginning.
/// - A paused track goes on where the others are: what it missed is
///   skipped.
/// - The source moves on while at least one call plays it, and rests
///   otherwise.
/// - Seeking is refused, since it would move the audio of every call. A
///   track that repeats fails for the same reason.
///
/// Cloning gives another handle to the same source.
///
/// # Examples
///
/// ```no_run
/// # fn example(calls: Vec<rda_voice::Call>) -> Result<(), Box<dyn std::error::Error>> {
/// use rda_voice::input::{Input, Shared};
///
/// let song = Shared::new(Input::bytes(std::fs::read("anthem.opus")?)?);
/// for call in &calls {
///     call.play(song.input());
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Shared {
    state: Arc<Mutex<State>>,
}

struct State {
    source: Source,
    /// The last frames, oldest first.
    ring: VecDeque<Vec<u8>>,
    /// The number of the frame the source gives next.
    next: u64,
    /// How the source ended, once it did.
    end: Option<Result<(), InputError>>,
}

/// Where the frames come from.
enum Source {
    Opus(Box<dyn OpusSource>),
    #[cfg(feature = "mixer")]
    Pcm {
        source: Box<dyn PcmSource>,
        /// Made for the first frame.
        encoder: Option<Encoder>,
        samples: Box<[f32; FRAME_LEN]>,
    },
}

impl fmt::Debug for Shared {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Shared").finish_non_exhaustive()
    }
}

impl Shared {
    /// Makes `input` playable in many calls.
    pub fn new(input: Input) -> Self {
        let source = match input.kind {
            InputKind::Opus(source) => Source::Opus(source),
            #[cfg(feature = "mixer")]
            InputKind::Pcm(source) => Source::Pcm {
                source,
                encoder: None,
                samples: Box::new([0.0; FRAME_LEN]),
            },
        };
        Self {
            state: Arc::new(Mutex::new(State {
                source,
                ring: VecDeque::with_capacity(KEPT),
                next: 0,
                end: None,
            })),
        }
    }

    /// An input for one call, which plays from where the source is when
    /// its track starts.
    pub fn input(&self) -> Input {
        Input::opus(Listener {
            state: Arc::clone(&self.state),
            next: None,
        })
    }

    /// Whether the source has ended or failed. Tracks still play the last
    /// frames they have not reached; new ones end at once.
    pub fn is_ended(&self) -> bool {
        self.state.lock().map_or(true, |state| state.end.is_some())
    }
}

/// One call's place in a [`Shared`] source.
struct Listener {
    state: Arc<Mutex<State>>,
    /// The number of the frame to play next; `None` before the first.
    next: Option<u64>,
}

impl OpusSource for Listener {
    fn next_frame(&mut self, frame: &mut Vec<u8>) -> Result<bool, InputError> {
        // A source that panicked did so with the lock held; the panic ended
        // the track that read it, and this ends the others.
        let mut state = self
            .state
            .lock()
            .map_err(|_| InputError::new("the shared source panicked"))?;
        // Who is more than the ring behind (after a pause) joins the others.
        let oldest = state.next - state.ring.len() as u64;
        let mut at = self.next.unwrap_or(state.next);
        if at < oldest {
            at = state.next;
        }
        if at == state.next && !state.pull()? {
            return Ok(false);
        }
        let back = usize::try_from(state.next - at).unwrap_or(usize::MAX);
        let kept = state.ring.len().checked_sub(back);
        if let Some(kept) = kept.and_then(|index| state.ring.get(index)) {
            frame.extend_from_slice(kept);
        }
        self.next = Some(at + 1);
        Ok(true)
    }
}

impl State {
    /// Reads the source's next frame into the ring; `false` at its end.
    fn pull(&mut self) -> Result<bool, InputError> {
        if let Some(end) = &self.end {
            return end.clone().map(|()| false);
        }
        let mut frame = if self.ring.len() == KEPT {
            self.ring.pop_front().unwrap_or_default()
        } else {
            Vec::new()
        };
        frame.clear();
        match self.source.next_frame(&mut frame) {
            Ok(true) => {
                self.ring.push_back(frame);
                self.next += 1;
                Ok(true)
            }
            Ok(false) => {
                self.end = Some(Ok(()));
                Ok(false)
            }
            Err(error) => {
                self.end = Some(Err(error.clone()));
                Err(error)
            }
        }
    }
}

impl Source {
    fn next_frame(&mut self, frame: &mut Vec<u8>) -> Result<bool, InputError> {
        match self {
            Self::Opus(source) => source.next_frame(frame),
            #[cfg(feature = "mixer")]
            Self::Pcm {
                source,
                encoder,
                samples,
            } => {
                let mut filled = 0;
                while filled < FRAME_LEN {
                    let read = source.read(&mut samples[filled..])?;
                    if read == 0 {
                        break;
                    }
                    filled += read.min(FRAME_LEN - filled);
                }
                if filled == 0 {
                    return Ok(false);
                }
                // The end of the audio rarely fills its last frame.
                samples[filled..].fill(0.0);
                let failed = |error: crate::codec::CodecError| InputError::new(error.to_string());
                let encoder = match encoder {
                    Some(encoder) => encoder,
                    None => encoder.insert(Encoder::new().map_err(failed)?),
                };
                encoder.encode(samples, frame).map_err(failed)?;
                Ok(true)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::frames;
    use super::*;

    /// A source of `count` frames that hold their number.
    fn numbered(count: u8) -> Shared {
        let source: Vec<[u8; 1]> = (0..count).map(|number| [number]).collect();
        Shared::new(frames(source).into())
    }

    fn listener(shared: &Shared) -> Box<dyn OpusSource> {
        match shared.input().kind {
            InputKind::Opus(source) => source,
            #[cfg(feature = "mixer")]
            InputKind::Pcm(_) => panic!("a shared input is Opus"),
        }
    }

    /// The number of the next frame; `None` at the end.
    fn next(listener: &mut Box<dyn OpusSource>) -> Option<u8> {
        let mut frame = Vec::new();
        listener.next_frame(&mut frame).unwrap().then(|| frame[0])
    }

    #[test]
    fn every_listener_hears_every_frame_once() {
        let shared = numbered(4);
        let (mut one, mut two) = (listener(&shared), listener(&shared));
        assert_eq!((next(&mut one), next(&mut two)), (Some(0), Some(1)));
        // Whoever asks first pulls; the other finds the frame in the ring.
        assert_eq!((next(&mut one), next(&mut one)), (Some(1), Some(2)));
        assert_eq!((next(&mut two), next(&mut two)), (Some(2), Some(3)));
        assert!(!shared.is_ended());
        assert_eq!(next(&mut two), None);
        assert!(shared.is_ended());
        assert_eq!((next(&mut one), next(&mut one)), (Some(3), None));
        assert_eq!(next(&mut listener(&shared)), None, "too late");
    }

    #[test]
    fn a_listener_far_behind_joins_the_others() {
        let shared = numbered(200);
        let (mut one, mut paused) = (listener(&shared), listener(&shared));
        assert_eq!(next(&mut paused), Some(0));
        for number in 1..=50 {
            assert_eq!(next(&mut one), Some(number));
        }
        assert_eq!(next(&mut paused), Some(1), "one second is kept");
        for number in 51..=60 {
            assert_eq!(next(&mut one), Some(number));
        }
        assert_eq!(next(&mut paused), Some(61));
        assert_eq!(next(&mut one), Some(61));
    }

    #[test]
    fn a_failing_or_panicking_source_ends_every_track() {
        struct Broken(bool);
        impl OpusSource for Broken {
            fn next_frame(&mut self, _: &mut Vec<u8>) -> Result<bool, InputError> {
                assert!(!self.0, "broken");
                Err(InputError::new("broken"))
            }
        }
        for panics in [false, true] {
            let shared = Shared::new(Input::opus(Broken(panics)));
            let mut one = listener(&shared);
            let first = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                one.next_frame(&mut Vec::new())
            }));
            assert_eq!(first.is_err(), panics);
            assert!(shared.is_ended());
            assert!(listener(&shared).next_frame(&mut Vec::new()).is_err());
        }
    }

    #[cfg(feature = "mixer")]
    #[test]
    fn samples_are_encoded_once_for_everyone() {
        // One and a half frames: the rest of the second is silence.
        let pcm = super::super::Pcm::new(vec![0.25; FRAME_LEN + FRAME_LEN / 2]);
        let shared = Shared::new(Input::pcm(pcm));
        let mut one = listener(&shared);
        let mut frame = Vec::new();
        for _ in 0..2 {
            frame.clear();
            assert!(one.next_frame(&mut frame).unwrap());
            let mut samples = vec![0.0; crate::codec::MAX_PACKET_LEN];
            let mut decoder = crate::codec::Decoder::new().unwrap();
            assert_eq!(decoder.decode(&frame, &mut samples).unwrap(), FRAME_LEN);
        }
        assert!(!one.next_frame(&mut Vec::new()).unwrap());
    }
}

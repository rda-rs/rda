use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use super::*;
use crate::input::{self, Input, InputError, OpusSource};
use crate::track::{Shared, TrackEnd, TrackHandle, TrackId};

/// A mixer and the channel its track handles send to.
struct Setup {
    mixer: Mixer,
    commands: mpsc::UnboundedSender<Command>,
    received: mpsc::UnboundedReceiver<Command>,
    next: u64,
}

impl Setup {
    fn new() -> Self {
        let (commands, received) = mpsc::unbounded_channel();
        Self {
            mixer: Mixer::new(),
            commands,
            received,
            next: 1,
        }
    }

    fn play(&mut self, input: impl Into<Input>, only: bool) -> TrackHandle {
        let id = TrackId(self.next);
        self.next += 1;
        let shared = Arc::new(Shared::new());
        let track = Track::new(id, Arc::clone(&shared), input.into());
        self.mixer.command(Command::Play { track, only });
        TrackHandle::new(id, shared, self.commands.clone())
    }

    /// Hands the mixer what the track handles sent.
    fn run_commands(&mut self) {
        while let Ok(command) = self.received.try_recv() {
            self.mixer.command(command);
        }
    }

    fn ended(&mut self) -> Vec<(TrackId, TrackEnd)> {
        self.mixer.drain_ended().collect()
    }
}

/// A source that fails after `ok` frames.
struct Failing {
    ok: u32,
}

impl OpusSource for Failing {
    fn next_frame(&mut self, frame: &mut Vec<u8>) -> Result<bool, InputError> {
        if self.ok == 0 {
            return Err(InputError::new("broken"));
        }
        self.ok -= 1;
        frame.push(1);
        Ok(true)
    }
}

#[test]
fn passes_a_single_opus_track_through() {
    let mut setup = Setup::new();
    assert!(!setup.mixer.frame(), "nothing plays");
    let track = setup.play(input::frames(vec![vec![1, 2], vec![3]]), false);
    assert!(setup.mixer.has_audio());
    assert!(setup.mixer.frame());
    assert_eq!(setup.mixer.packet, [1, 2]);
    assert!(setup.mixer.frame());
    assert_eq!(setup.mixer.packet, [3]);
    assert_eq!(track.position(), Duration::from_millis(40));
    assert!(!setup.mixer.frame());
    assert_eq!(setup.ended(), [(track.id(), TrackEnd::Finished)]);
    assert_eq!(track.end(), Some(TrackEnd::Finished));
    assert!(!setup.mixer.has_audio());
}

#[test]
fn reports_failed_tracks_and_replaced_ones() {
    let mut setup = Setup::new();
    let failing = setup.play(input::Input::opus(Failing { ok: 1 }), false);
    assert!(setup.mixer.frame());
    assert!(!setup.mixer.frame());
    let error = TrackEnd::Failed(InputError::new("broken"));
    assert_eq!(setup.ended(), [(failing.id(), error)]);

    let first = setup.play(input::frames(vec![vec![1]; 10]), false);
    let second = setup.play(input::frames(vec![vec![2]; 10]), true);
    assert_eq!(setup.ended(), [(first.id(), TrackEnd::Replaced)]);
    assert!(setup.mixer.frame());
    assert_eq!(setup.mixer.packet, [2]);
    setup.mixer.command(Command::StopAll);
    assert_eq!(setup.ended(), [(second.id(), TrackEnd::Stopped)]);
}

#[test]
fn a_source_that_panics_only_fails_its_track() {
    struct Panics;
    impl crate::input::OpusSource for Panics {
        fn next_frame(&mut self, _: &mut Vec<u8>) -> Result<bool, InputError> {
            panic!("a bug in the source")
        }
    }

    let mut setup = Setup::new();
    let broken = setup.play(Input::opus(Panics), false);
    assert!(!setup.mixer.frame());
    let ended = setup.ended();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].0, broken.id());
    assert!(matches!(ended[0].1, TrackEnd::Failed(_)));

    setup.play(input::frames([vec![1]]), false);
    assert!(setup.mixer.frame());
}

#[test]
fn pauses_stops_and_seeks_tracks() {
    let mut setup = Setup::new();
    let frames: Vec<Vec<u8>> = (1..=5).map(|n| vec![n]).collect();
    let mut file = crate::input::tests::ogg(&frames);
    let track = setup.play(
        input::OggOpus::new(std::mem::take(&mut file)).unwrap(),
        false,
    );
    track.pause();
    assert!(!setup.mixer.has_audio());
    assert!(!setup.mixer.frame());
    track.resume();
    setup.mixer.command(Command::Pause(true));
    assert!(!setup.mixer.frame(), "the call is paused");
    setup.mixer.command(Command::Pause(false));
    assert!(setup.mixer.frame());
    assert_eq!(setup.mixer.packet, [1]);

    let (reply, answer) = oneshot::channel();
    setup.mixer.command(Command::Seek {
        track: track.id(),
        position: Duration::from_millis(60),
        reply,
    });
    assert_eq!(answer.blocking_recv().unwrap(), Ok(()));
    assert_eq!(track.position(), Duration::from_millis(60));
    assert!(setup.mixer.frame());
    assert_eq!(setup.mixer.packet, [4]);

    track.stop();
    assert!(!setup.mixer.frame());
    assert_eq!(setup.ended(), [(track.id(), TrackEnd::Stopped)]);
    let (reply, answer) = oneshot::channel();
    setup.mixer.command(Command::Seek {
        track: track.id(),
        position: Duration::ZERO,
        reply,
    });
    assert_eq!(answer.blocking_recv().unwrap(), Err(SeekError::Ended));
}

#[test]
fn a_track_that_fades_out_ends_with_the_fade() {
    let mut setup = Setup::new();
    // Also without the mixer, where the volume has no effect.
    let track = setup.play(input::frames(vec![[0xF8, 0xFF, 0xFE]; 50]), false);
    track.fade_out(Duration::from_millis(40));
    setup.run_commands();
    assert!(setup.mixer.frame());
    assert!(setup.mixer.frame());
    assert!(track.end().is_none());
    assert!(!setup.mixer.frame());
    assert_eq!(track.end(), Some(TrackEnd::Stopped));

    // Nobody hears a paused track fade.
    let paused = setup.play(input::frames(vec![[0xF8, 0xFF, 0xFE]; 50]), false);
    paused.pause();
    paused.fade_out(Duration::from_secs(60));
    setup.run_commands();
    assert_eq!(paused.end(), Some(TrackEnd::Stopped));
}

#[test]
fn dropping_the_mixer_ends_its_tracks() {
    let mut setup = Setup::new();
    let track = setup.play(input::frames(vec![vec![1]]), false);
    drop(setup.mixer);
    assert_eq!(track.end(), Some(TrackEnd::Stopped));
}

#[cfg(feature = "mixer")]
mod mixing {
    use super::*;
    use crate::codec::tests::sine;
    use crate::codec::{Decoder, Encoder, FRAME_LEN, FRAME_SAMPLES, MAX_PACKET_LEN};
    use crate::input::Pcm;

    /// `frames` frames of a sine at `amplitude`.
    fn tone(amplitude: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|n| sine(amplitude, n * FRAME_SAMPLES))
            .collect()
    }

    /// `frames` Opus frames of a sine at `amplitude`.
    fn opus_tone(amplitude: f32, frames: usize) -> Vec<Vec<u8>> {
        let mut encoder = Encoder::new().unwrap();
        (0..frames)
            .map(|n| {
                let mut packet = Vec::new();
                encoder
                    .encode(&sine(amplitude, n * FRAME_SAMPLES), &mut packet)
                    .unwrap();
                packet
            })
            .collect()
    }

    fn mixed(setup: &Setup) -> &[f32; FRAME_LEN] {
        &setup.mixer.mixing.as_ref().unwrap().mix
    }

    #[test]
    fn sums_two_tracks_sample_by_sample() {
        let mut setup = Setup::new();
        let quiet = setup.play(Pcm::new(tone(0.2, 3)), false);
        let loud = setup.play(Pcm::new(tone(0.3, 3)), false);
        assert!(setup.mixer.frame());
        let expected = sine(0.5, 0);
        for (mixed, expected) in mixed(&setup).iter().zip(expected) {
            assert!((mixed - expected).abs() < 1e-6);
        }
        // The encoded frame decodes to the sum.
        let mut decoder = Decoder::new().unwrap();
        let mut pcm = vec![0.0; MAX_PACKET_LEN];
        assert_eq!(
            decoder.decode(&setup.mixer.packet, &mut pcm).unwrap(),
            FRAME_LEN
        );

        // Volume scales a track; the sum is clipped.
        quiet.set_volume(0.0);
        loud.set_volume(10.0);
        assert!(setup.mixer.frame());
        let peak = mixed(&setup)
            .iter()
            .fold(0.0f32, |peak, s| peak.max(s.abs()));
        assert_eq!(peak, 1.0);
        assert!(setup.mixer.frame());
        assert!(!setup.mixer.frame());
        assert_eq!(setup.ended().len(), 2);
    }

    /// The loudest sample of the first and the last 2 ms of the mix.
    fn edges(setup: &Setup) -> (f32, f32) {
        let mix = mixed(setup);
        (mix[0].abs(), mix[FRAME_LEN - 1].abs())
    }

    #[test]
    fn fades_change_the_volume_evenly_and_can_end_the_track() {
        let mut setup = Setup::new();
        let track = setup.play(Pcm::new(vec![0.5; FRAME_LEN * 50]), false);
        assert!(setup.mixer.frame());
        track.fade_to(0.0, Duration::from_millis(80));
        setup.run_commands();
        // From one frame to the next without a jump.
        for (start, end) in [(0.5, 0.375), (0.375, 0.25), (0.25, 0.125), (0.125, 0.0)] {
            assert!(setup.mixer.frame());
            let (first, last) = edges(&setup);
            assert!((first - start).abs() < 1e-3, "{first} is not {start}");
            assert!((last - end).abs() < 1e-3, "{last} is not {end}");
        }
        assert_eq!(track.volume(), 0.0);
        assert!(setup.mixer.frame());
        assert_eq!(edges(&setup), (0.0, 0.0));
        assert!(track.end().is_none());

        // Setting a volume ends a fade; a new one starts from there.
        track.fade_to(1.0, Duration::from_secs(5));
        setup.run_commands();
        assert!(setup.mixer.frame());
        track.set_volume(1.0);
        assert!(setup.mixer.frame());
        assert!(setup.mixer.frame());
        assert_eq!(edges(&setup), (0.5, 0.5));

        track.fade_out(Duration::from_millis(40));
        setup.run_commands();
        assert!(setup.mixer.frame());
        assert!(setup.mixer.frame());
        assert!(track.end().is_none());
        assert!(!setup.mixer.frame());
        assert_eq!(track.end(), Some(TrackEnd::Stopped));
    }

    #[test]
    fn an_opus_track_is_decoded_only_while_it_fades() {
        let mut setup = Setup::new();
        let frames = opus_tone(0.5, 6);
        let track = setup.play(input::frames(frames.clone()), false);
        assert!(setup.mixer.frame());
        assert_eq!(setup.mixer.packet, frames[0]);
        track.set_volume(0.5);
        track.fade_to(1.0, Duration::from_millis(40));
        setup.run_commands();
        for frame in &frames[1..3] {
            assert!(setup.mixer.frame());
            assert_ne!(&setup.mixer.packet, frame);
        }
        assert!(setup.mixer.frame());
        assert_eq!(setup.mixer.packet, frames[3], "passed through again");
    }

    #[test]
    fn an_equalizer_filters_its_track_and_ends_passing_through() {
        let mut setup = Setup::new();
        // A constant level is the lowest bass there is.
        let track = setup.play(Pcm::new(vec![0.1; FRAME_LEN * 400]), false);
        let other = setup.play(input::frames(opus_tone(0.1, 400)), false);
        other.pause();
        setup.mixer.frame();
        assert!((mixed(&setup)[0] - 0.1).abs() < 1e-6);
        track.set_equalizer(&crate::Equalizer::new().bass(6.0));
        setup.run_commands();
        for _ in 0..100 {
            setup.mixer.frame();
        }
        let level = mixed(&setup)[FRAME_LEN - 1];
        assert!((level - 0.1995).abs() < 0.002, "{level}");
        track.set_equalizer(&crate::Equalizer::new());
        setup.run_commands();
        setup.mixer.frame();
        assert!((mixed(&setup)[0] - 0.1).abs() < 1e-6);

        // An Opus track alone has to be decoded for it.
        track.stop();
        other.resume();
        setup.run_commands();
        other.set_equalizer(&crate::Equalizer::new().treble(-3.0));
        setup.run_commands();
        let before = mixed(&setup).to_vec();
        setup.mixer.frame();
        assert_ne!(mixed(&setup).to_vec(), before);
        let filtering = allocation_counter::measure(|| {
            for _ in 0..50 {
                assert!(setup.mixer.frame());
            }
        });
        assert_eq!(filtering.count_total, 0, "filtering allocated");
    }

    #[test]
    fn frames_without_audio_are_counted() {
        /// Has its audio every other time.
        struct Slow(u64);
        impl crate::input::PcmSource for Slow {
            fn read(&mut self, samples: &mut [f32]) -> Result<usize, InputError> {
                samples.fill(0.0);
                self.0 += 1;
                Ok(samples.len())
            }

            fn underruns(&self) -> u64 {
                self.0 / 2
            }
        }
        let mut setup = Setup::new();
        setup.play(Input::pcm(Slow(0)), false);
        for _ in 0..10 {
            assert!(setup.mixer.frame());
        }
        assert_eq!(setup.mixer.underruns, 5);
    }

    #[test]
    fn decodes_opus_tracks_that_cannot_pass_through() {
        let mut setup = Setup::new();
        let frames = opus_tone(0.5, 6);
        let track = setup.play(input::frames(frames.clone()), false);
        assert!(setup.mixer.frame());
        assert_eq!(setup.mixer.packet, frames[0], "passed through");
        track.set_volume(0.5);
        for frame in &frames[1..4] {
            assert!(setup.mixer.frame());
            assert_ne!(&setup.mixer.packet, frame, "re-encoded");
        }
        // Half the amplitude: a quarter of the energy of the 0.5 sine
        // (once the decoder, which started at frame 1, has settled).
        let energy = mixed(&setup).iter().map(|s| s * s).sum::<f32>() / FRAME_LEN as f32;
        assert!((0.02..0.04).contains(&energy), "{energy}");
        // A PCM track joins: both are mixed.
        setup.play(Pcm::new(tone(0.1, 1)), false);
        track.set_volume(1.0);
        assert!(setup.mixer.frame());
        assert_eq!(track.position(), Duration::from_millis(100));
    }

    #[test]
    fn mixing_and_passing_through_do_not_allocate() {
        let mut setup = Setup::new();
        let opus = setup.play(input::frames(opus_tone(0.5, 400)), false);
        let pcm = setup.play(Pcm::new(tone(0.2, 400)), false);
        pcm.pause();
        // Warm up: the first frames may size internal state.
        for _ in 0..5 {
            assert!(setup.mixer.frame());
        }
        let passing = allocation_counter::measure(|| {
            for _ in 0..50 {
                assert!(setup.mixer.frame());
            }
        });
        assert_eq!(passing.count_total, 0, "passing through allocated");
        pcm.resume();
        for _ in 0..5 {
            assert!(setup.mixer.frame());
        }
        let mixing = allocation_counter::measure(|| {
            for _ in 0..50 {
                assert!(setup.mixer.frame());
            }
        });
        assert_eq!(mixing.count_total, 0, "mixing allocated");
        drop(opus);
    }
}

#[test]
fn a_repeated_track_starts_again_as_often_as_asked() {
    let mut setup = Setup::new();
    let file = crate::input::tests::ogg(&[vec![1], vec![2]]);
    let track = setup.play(input::OggOpus::new(file).unwrap(), false);
    track.repeat(2);
    for left in [2, 1, 0] {
        for packet in [1, 2] {
            assert!(setup.mixer.frame());
            assert_eq!(setup.mixer.packet, [packet]);
            assert_eq!(track.repeats_left(), left);
            assert_eq!(track.position(), Duration::from_millis(20) * packet.into());
        }
    }
    assert!(!setup.mixer.frame());
    assert_eq!(setup.ended(), [(track.id(), TrackEnd::Finished)]);
}

#[cfg(feature = "mixer")]
#[test]
fn an_opus_track_that_is_mixed_repeats_too() {
    let mut setup = Setup::new();
    let mut encoder = Encoder::new().unwrap();
    let mut frames = Vec::new();
    for n in 0..2 {
        let mut packet = Vec::new();
        encoder
            .encode(
                &crate::codec::tests::sine(0.3, n * crate::codec::FRAME_SAMPLES),
                &mut packet,
            )
            .unwrap();
        frames.push(packet);
    }
    let file = crate::input::tests::ogg(&frames);
    let track = setup.play(input::OggOpus::new(file).unwrap(), false);
    track.set_volume(0.5);
    track.repeat(2);
    for left in [2, 1, 0] {
        for frame in 1..=2 {
            assert!(setup.mixer.frame());
            assert_eq!(track.repeats_left(), left);
            assert_eq!(track.position(), Duration::from_millis(20) * frame);
        }
    }
    assert!(!setup.mixer.frame());
    assert_eq!(track.end(), Some(TrackEnd::Finished));
}

#[test]
fn an_endless_repeat_goes_on_until_it_is_taken_back() {
    let mut setup = Setup::new();
    let file = crate::input::tests::ogg(&[vec![1]]);
    let track = setup.play(input::OggOpus::new(file).unwrap(), false);
    track.repeat(TrackHandle::ENDLESS);
    for _ in 0..50 {
        assert!(setup.mixer.frame());
    }
    assert_eq!(track.repeats_left(), TrackHandle::ENDLESS);
    track.repeat(0);
    assert!(!setup.mixer.frame());
    assert_eq!(track.end(), Some(TrackEnd::Finished));
}

#[test]
fn inputs_that_cannot_start_again_end() {
    let mut setup = Setup::new();
    let once = setup.play(input::frames(vec![vec![1]]), false);
    once.repeat(5);
    assert!(setup.mixer.frame());
    assert!(!setup.mixer.frame());
    assert_eq!(once.end(), Some(TrackEnd::Finished));
    // No audio at all: it must not go round for ever.
    let empty = crate::input::tests::ogg(&[]);
    let empty = setup.play(input::OggOpus::new(empty).unwrap(), false);
    empty.repeat(TrackHandle::ENDLESS);
    assert!(!setup.mixer.frame());
    assert_eq!(empty.end(), Some(TrackEnd::Finished));
}

#[cfg(feature = "mixer")]
#[test]
fn repeated_samples_follow_without_a_gap() {
    let mut setup = Setup::new();
    // A third of a frame, so that several playbacks share one.
    let track = setup.play(input::Pcm::new(vec![0.25; FRAME_LEN / 3]), false);
    track.repeat(6);
    setup.mixer.frame();
    let mix = setup.mixer.mixing.as_ref().unwrap();
    assert!(mix.mix.iter().all(|sample| *sample == 0.25));
    assert_eq!(track.repeats_left(), 4);
    let mut frames = 1;
    while setup.mixer.frame() {
        frames += 1;
    }
    assert_eq!(frames, 3);
    let nothing = setup.play(input::Pcm::new(Vec::new()), false);
    nothing.repeat(TrackHandle::ENDLESS);
    assert!(!setup.mixer.frame());
}

#[tokio::test]
async fn several_tasks_wait_for_positions() {
    let mut setup = Setup::new();
    let track = setup.play(input::frames(vec![vec![1]; 5]), false);
    let wait = |milliseconds| {
        let track = track.clone();
        tokio::spawn(async move { track.reached(Duration::from_millis(milliseconds)).await })
    };
    let (late, early, never) = (wait(80), wait(30), wait(500));
    tokio::task::yield_now().await;
    for frame in 1..=4 {
        assert!(setup.mixer.frame());
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(early.is_finished(), frame >= 2, "frame {frame}");
        assert_eq!(late.is_finished(), frame >= 4, "frame {frame}");
    }
    assert!(early.await.unwrap() && late.await.unwrap());
    assert!(track.reached(Duration::from_millis(40)).await, "long ago");
    while setup.mixer.frame() {}
    assert!(!never.await.unwrap(), "it ended before");
}

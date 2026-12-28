use std::sync::atomic::AtomicUsize;

use rda_model::gateway::voice::ShardSessionChange;

use super::*;
use crate::input::{self, Input, OpusSource, SeekError};
use crate::queue::Repeat;
use crate::{CallState, DisconnectReason, VoiceError};

const GUILD: u64 = 7;

fn guild() -> GuildId {
    GuildId::new(GUILD).unwrap()
}

fn channel(id: u64) -> ChannelId {
    ChannelId::new(id).unwrap()
}

/// `frames` frames of silence.
fn silence(frames: usize) -> Input {
    input::frames(vec![[0xF8, 0xFF, 0xFE]; frames]).into()
}

fn song(title: &str) -> Song {
    Song::new(title, || async { Ok(silence(500)) }).with_duration(Duration::from_secs(10))
}

#[tokio::test(start_paused = true)]
async fn songs_play_until_the_test_ends_them() {
    let fake = FakeVoice::new();
    let voice = fake.voice();
    let call = voice.join(guild(), channel(1)).await.unwrap();
    assert_eq!(call.channel_id(), Some(channel(1)));
    let queue = call.queue();
    queue.extend([song("a"), song("b"), song("c"), song("d")]);
    assert_eq!(fake.next_song(GUILD).await.title(), "a");
    let track = fake.next_track(GUILD).await;
    assert_eq!(track.duration(), Some(Duration::from_secs(10)));

    fake.play_for(GUILD, Duration::from_secs(4)).await;
    assert_eq!(track.position(), Duration::from_secs(4));
    fake.finish(GUILD).await;
    assert_eq!(track.end(), Some(TrackEnd::Finished));
    assert_eq!(fake.next_song(GUILD).await.title(), "b");

    let mut events = call.events();
    fake.fail(GUILD, InputError::new("gone")).await;
    assert_eq!(fake.next_song(GUILD).await.title(), "c");
    let failed = async {
        loop {
            if let Some(CallEvent::SongFailed { song, error }) = events.next().await {
                return (song.title().to_owned(), error.to_string());
            }
        }
    };
    assert_eq!(failed.await, ("b".to_owned(), "gone".to_owned()));

    // A paused song does not end.
    queue.pause();
    fake.finish(GUILD).await;
    assert_eq!(queue.current().unwrap().title(), "c");
    queue.resume();
    // The whole song at once: the next one starts.
    fake.play_for(GUILD, Duration::from_secs(60)).await;
    assert_eq!(fake.next_song(GUILD).await.title(), "d");
}

#[tokio::test(start_paused = true)]
async fn joins_moves_and_disconnects_as_discord_does() {
    let fake = FakeVoice::new();
    let voice = fake.voice();
    fake.refuse_joins(true);
    let refused = voice.join(guild(), channel(1)).await;
    assert!(matches!(refused, Err(VoiceError::Timeout { .. })));
    fake.refuse_joins(false);

    let call = voice.join(guild(), channel(1)).await.unwrap();
    voice.join(guild(), channel(2)).await.unwrap();
    assert_eq!(call.channel_id(), Some(channel(2)));
    let track = call.play(silence(50));
    let mut events = call.events();
    fake.move_to(GUILD, 3);
    while events.next().await != Some(CallEvent::Connected) {}
    assert_eq!(call.channel_id(), Some(channel(3)));
    fake.lose_connection(GUILD);
    while events.next().await != Some(CallEvent::Reconnecting) {}
    fake.reconnect(GUILD);
    while events.next().await != Some(CallEvent::Connected) {}
    assert!(track.end().is_none(), "the track goes on");

    fake.kick(GUILD);
    assert_eq!(track.ended().await, TrackEnd::Stopped);
    while events.next().await.is_some() {}
    let kicked = CallState::Disconnected(DisconnectReason::Kicked);
    assert_eq!(call.state(), kicked);
    assert!(voice.call(guild()).is_none());
    // Nothing plays: nothing to do.
    fake.finish(GUILD).await;

    let call = voice.join(guild(), channel(1)).await.unwrap();
    fake.lose_connection(GUILD);
    let mut events = call.events();
    while events.next().await.is_some() {}
    let gone = CallState::Disconnected(DisconnectReason::ServerNotFound);
    assert_eq!(call.state(), gone);
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "no song started")]
async fn waiting_for_a_song_that_never_starts_says_so() {
    FakeVoice::new().next_song(GUILD).await;
}

#[tokio::test(start_paused = true)]
async fn songs_are_inserted_and_moved() {
    let fake = FakeVoice::new();
    let call = fake.voice().join(guild(), channel(1)).await.unwrap();
    let queue = call.queue();
    let titles = || {
        let songs = queue.upcoming();
        songs
            .iter()
            .map(|song| song.title().to_owned())
            .collect::<Vec<_>>()
            .join("")
    };
    queue.extend([song("0"), song("a"), song("b"), song("c")]);
    fake.next_song(GUILD).await;
    queue.insert(1, song("x").with_key("https://example.com/x"));
    queue.insert(99, song("y"));
    assert_eq!(titles(), "axbcy");
    assert_eq!(queue.upcoming()[1].key(), Some("https://example.com/x"));
    assert_eq!(queue.move_to(0, 2).unwrap().title(), "a");
    assert_eq!(titles(), "xbacy");
    assert_eq!(queue.move_to(4, 0).unwrap().title(), "y");
    assert_eq!(queue.move_to(0, 99).unwrap().title(), "y");
    assert_eq!(titles(), "xbacy");
    assert!(queue.move_to(5, 0).is_none());
    // The next song is the one that was moved there, though another was
    // loaded already.
    queue.move_to(2, 0);
    fake.finish(GUILD).await;
    assert_eq!(fake.next_song(GUILD).await.title(), "a");
}

/// Ten seconds of silence that can be sought; the frames left.
struct Seekable(u64);

impl OpusSource for Seekable {
    fn next_frame(&mut self, packet: &mut Vec<u8>) -> Result<bool, InputError> {
        let more = self.0 > 0;
        if more {
            self.0 -= 1;
            packet.extend_from_slice(&[0xF8, 0xFF, 0xFE]);
        }
        Ok(more)
    }

    fn seek(&mut self, position: Duration) -> Result<(), SeekError> {
        self.0 = 500 - position.as_secs() * 50;
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn a_song_starts_in_its_middle_only_once() {
    let loads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&loads);
    let song = Song::new("a", move || {
        counted.fetch_add(1, Ordering::SeqCst);
        async { Ok(Input::opus(Seekable(500))) }
    });
    let fake = FakeVoice::new();
    let call = fake.voice().join(guild(), channel(1)).await.unwrap();
    let queue = call.queue();
    queue.set_repeat(Repeat::Song);
    queue.push(song.start_at(Duration::from_secs(8)));
    let track = fake.next_track(GUILD).await;
    fake.play_for(GUILD, Duration::from_secs(1)).await;
    assert_eq!(track.position(), Duration::from_secs(9));
    // It ends after ten seconds, not after eighteen.
    fake.play_for(GUILD, Duration::from_secs(5)).await;
    assert_eq!(track.end(), Some(TrackEnd::Finished));
    let again = fake.next_track(GUILD).await;
    fake.play_for(GUILD, Duration::from_secs(1)).await;
    assert_eq!(again.position(), Duration::from_secs(1));
    // What was loaded ahead for the repeat was used: once for each of the two
    // and once for the one after them.
    tokio::task::yield_now().await;
    assert_eq!(loads.load(Ordering::SeqCst), 3);

    // Audio that cannot be sought starts at its beginning.
    queue.set_repeat(Repeat::Off);
    let radio = Song::new("radio", || async { Ok(silence(100)) });
    queue.push(radio.start_at(Duration::from_secs(1)));
    fake.finish(GUILD).await;
    let radio = fake.next_track(GUILD).await;
    assert_eq!(radio.position(), Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn a_move_without_an_answer_leaves_the_music_alone() {
    let fake = FakeVoice::new();
    let voice = fake.voice();
    let call = voice.join(guild(), channel(1)).await.unwrap();
    call.queue().extend([song("a"), song("b")]);
    let track = fake.next_track(GUILD).await;
    let mut events = call.events();

    fake.refuse_joins(true);
    let refused = voice.join(guild(), channel(2)).await;
    assert!(matches!(refused, Err(VoiceError::Timeout { .. })));
    assert_eq!(call.state(), CallState::Connected);
    assert_eq!(call.channel_id(), Some(channel(1)));
    assert_eq!(track.end(), None);
    assert_eq!(call.queue().len(), 1);
    assert_eq!(events.next().await, Some(CallEvent::Reconnecting));
    assert_eq!(events.next().await, Some(CallEvent::Connected));

    // Nobody waits any more: the same.
    let clock = RealClock::new();
    tokio::select! {
        _ = voice.join(guild(), channel(2)) => panic!("it is refused"),
        () = clock.sleep(Duration::from_secs(1)) => {}
    }
    while events.next().await != Some(CallEvent::Connected) {}
    assert_eq!(call.channel_id(), Some(channel(1)));

    // Back to the channel it never left.
    let (away, back) = tokio::join!(
        voice.join(guild(), channel(2)),
        voice.join(guild(), channel(1))
    );
    assert!(away.is_err());
    assert_eq!(back.unwrap().channel_id(), Some(channel(1)));

    fake.refuse_joins(false);
    voice.join(guild(), channel(2)).await.unwrap();
    assert_eq!(call.channel_id(), Some(channel(2)));
    assert_eq!(voice.calls().len(), 1);
    fake.kick(GUILD);
    while events.next().await.is_some() {}
    assert!(voice.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_timeout_of_an_old_join_does_not_end_a_newer_one() {
    let fake = FakeVoice::new();
    let voice = fake.voice();
    fake.refuse_joins(true);
    let first = tokio::spawn({
        let voice = voice.clone();
        async move { voice.join(guild(), channel(1)).await }
    });
    let clock = RealClock::new();
    clock.sleep(Duration::from_secs(9)).await;
    let second = tokio::spawn({
        let voice = voice.clone();
        async move { voice.join(guild(), channel(2)).await }
    });
    // Nor does it when both want the same channel.
    let third = tokio::spawn({
        let voice = voice.clone();
        async move { voice.join(guild(), channel(2)).await }
    });
    assert!(first.await.unwrap().is_err());
    clock.sleep(Duration::from_secs(5)).await;
    fake.move_to(GUILD, 2);
    let call = second.await.unwrap().unwrap();
    third.await.unwrap().unwrap();
    assert_eq!(call.state(), CallState::Connected);
}

#[tokio::test(start_paused = true)]
async fn nothing_hangs_or_is_lost_around_a_call() {
    let fake = FakeVoice::new();
    let voice = fake.voice();
    // Without a call there is nothing to end.
    tokio::select! {
        () = async {
            fake.finish(GUILD).await;
            fake.play_for(GUILD, Duration::from_secs(1)).await;
        } => {}
        () = RealClock::new().sleep(Duration::from_secs(60)) => panic!("it hangs"),
    }

    // The client the voice is given to has another bot.
    let user_id = UserId::new(42).unwrap();
    voice.on_shard_session(0, ShardSessionChange::reidentified(user_id));
    let call = voice.join(guild(), channel(1)).await.unwrap();
    let track = call.play(silence(50));
    let mut events = call.events();
    call.leave().await;
    let reason = TrackEnd::Stopped;
    let stopped = CallEvent::TrackEnd {
        track: track.id(),
        reason,
    };
    assert_eq!(events.next().await, Some(stopped));
    let left = CallEvent::Disconnected(DisconnectReason::Left);
    assert_eq!(events.next().await, Some(left));
    assert_eq!(events.next().await, None);
}

#[tokio::test(start_paused = true)]
async fn songs_wait_for_a_track_that_takes_over() {
    let fake = FakeVoice::new();
    let call = fake.voice().join(guild(), channel(1)).await.unwrap();
    let queue = call.queue();
    // Before the queue has looked at its song, and while it loads.
    for wait in [false, true] {
        queue.push(Song::new("a", || async {
            RealClock::new().sleep(Duration::from_secs(1)).await;
            Ok(silence(50))
        }));
        if wait {
            tokio::task::yield_now().await;
            assert!(queue.current().is_some());
        }
        call.play_only(silence(50));
        RealClock::new().sleep(Duration::from_secs(3)).await;
        assert_eq!(queue.track().map(|track| track.id()), None);
        assert_eq!(queue.len(), 1);
        fake.finish(GUILD).await;
        queue.resume();
        assert_eq!(fake.next_song(GUILD).await.title(), "a");
        fake.finish(GUILD).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_queue_without_waiting_songs_goes_on_after_a_take_over() {
    let fake = FakeVoice::new();
    let call = fake.voice().join(guild(), channel(1)).await.unwrap();
    let queue = call.queue();
    // The next song comes before and after the queue noticed the end.
    for wait in [false, true] {
        queue.push(song("a"));
        assert_eq!(fake.next_song(GUILD).await.title(), "a");
        let track = queue.track().unwrap();
        call.play_only(silence(50));
        if wait {
            RealClock::new().sleep(Duration::from_secs(1)).await;
            assert!(queue.current().is_none());
        }
        assert!(!queue.is_paused());
        assert_eq!(queue.push(song("b")), usize::from(!wait));
        assert_eq!(fake.next_song(GUILD).await.title(), "b");
        assert_eq!(track.end(), Some(TrackEnd::Replaced));
        queue.stop();
        while queue.current().is_some() {
            RealClock::new().sleep(Duration::from_secs(1)).await;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_repeating_queue_keeps_the_song_that_was_taken_over() {
    let fake = FakeVoice::new();
    let call = fake.voice().join(guild(), channel(1)).await.unwrap();
    let queue = call.queue();
    queue.set_repeat(crate::queue::Repeat::Queue);
    queue.extend([song("a"), song("b")]);
    assert_eq!(fake.next_song(GUILD).await.title(), "a");
    call.play_only(silence(50));
    fake.finish(GUILD).await;
    let waiting: Vec<_> = (queue.upcoming().iter())
        .map(|song| song.title().to_owned())
        .collect();
    assert_eq!(waiting, ["b", "a"]);
    queue.resume();
    assert_eq!(fake.next_song(GUILD).await.title(), "b");
}

#[cfg(feature = "mixer")]
#[tokio::test(start_paused = true)]
async fn a_song_that_starts_near_its_end_blends_in_shortly() {
    let fake = FakeVoice::new();
    let call = fake.voice().join(guild(), channel(1)).await.unwrap();
    let queue = call.queue();
    queue.set_crossfade(Duration::from_secs(4));
    let late = Song::new("b", || async { Ok(Input::opus(Seekable(500))) })
        .with_duration(Duration::from_secs(10))
        .start_at(Duration::from_secs(8));
    queue.extend([song("a"), late]);
    let first = fake.next_track(GUILD).await;
    // Two seconds are left of the second song: they blend over one.
    fake.play_for(GUILD, Duration::from_millis(8_900)).await;
    assert_eq!(queue.current().unwrap().title(), "a");
    fake.play_for(GUILD, Duration::from_millis(200)).await;
    assert_eq!(queue.current().unwrap().title(), "b");
    assert!(first.end().is_none());
}

#[tokio::test(start_paused = true)]
async fn a_paused_call_is_silent_until_it_goes_on_or_stops() {
    let fake = FakeVoice::new();
    let voice = fake.voice();
    let call = voice.join(guild(), channel(1)).await.unwrap();
    let step = Duration::from_millis(200);
    assert!(!call.is_paused());
    call.pause();
    // Every handle of the call knows it.
    assert!(voice.call(guild()).unwrap().is_paused());
    let track = call.play(silence(50));
    fake.play_for(GUILD, step).await;
    assert_eq!(track.position(), Duration::ZERO);
    assert!(!track.is_paused(), "only the call is");
    call.resume();
    assert!(!call.is_paused());
    fake.play_for(GUILD, step).await;
    assert_eq!(track.position(), step);

    // What starts after a stop, or in place of the others, is heard.
    call.pause();
    call.stop();
    assert!(!call.is_paused());
    let track = call.play(silence(50));
    fake.play_for(GUILD, step).await;
    assert_eq!(track.position(), step);
    call.pause();
    let track = call.play_only(silence(50));
    assert!(!call.is_paused());
    fake.play_for(GUILD, step).await;
    assert_eq!(track.position(), step);
}

#[tokio::test(start_paused = true)]
async fn a_track_fades_in_from_silence() {
    let fake = FakeVoice::new();
    let call = fake.voice().join(guild(), channel(1)).await.unwrap();
    let track = call.fade_in(silence(200), Duration::from_secs(2));
    assert_eq!(track.volume(), 0.0);
    fake.play_for(GUILD, Duration::from_secs(1)).await;
    let half = track.volume();
    assert!((half - 0.5).abs() < 0.01, "{half}");
    fake.play_for(GUILD, Duration::from_secs(1)).await;
    assert_eq!(track.volume(), 1.0);
    fake.play_for(GUILD, Duration::from_secs(1)).await;
    assert_eq!((track.volume(), track.end()), (1.0, None));
    // No time at all is a plain start.
    let track = call.fade_in(silence(1), Duration::ZERO);
    assert_eq!(track.volume(), 1.0);
}

#[tokio::test(start_paused = true)]
async fn one_join_is_told_that_the_call_is_new() {
    let fake = FakeVoice::new();
    let voice = fake.voice();
    // Two members at the same moment.
    let (first, second) = tokio::join!(
        voice.join_or_start(guild(), channel(1)),
        voice.join_or_start(guild(), channel(1)),
    );
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_ne!(first.is_new, second.is_new);
    // A move keeps the call.
    let moved = voice.join_or_start(guild(), channel(2)).await.unwrap();
    assert!(!moved.is_new);
    assert_eq!(moved.call.channel_id(), Some(channel(2)));

    // The next call is another one. `join` counts as well.
    moved.call.leave().await;
    let next = voice.join_or_start(guild(), channel(1)).await.unwrap();
    assert!(next.is_new);
    next.call.leave().await;
    voice.join(guild(), channel(1)).await.unwrap();
    let after = voice.join_or_start(guild(), channel(1)).await.unwrap();
    assert!(!after.is_new);
}

#[tokio::test(start_paused = true)]
async fn a_failed_join_does_not_use_up_that_a_call_is_new() {
    let fake = FakeVoice::new();
    let voice = fake.voice();
    fake.refuse_joins(true);
    let refused = voice.join_or_start(guild(), channel(1)).await;
    assert!(matches!(refused, Err(VoiceError::Timeout { .. })));
    fake.refuse_joins(false);
    let joined = voice.join_or_start(guild(), channel(1)).await.unwrap();
    assert!(joined.is_new);
}

#[tokio::test(start_paused = true)]
async fn a_prepared_track_starts_as_it_was_prepared() {
    let fake = FakeVoice::new();
    let call = fake.voice().join(guild(), channel(1)).await.unwrap();
    let step = Duration::from_millis(200);
    let seekable = || Input::opus(Seekable(500));
    let plain = call.prepare(silence(100)).play();
    let from = Duration::from_secs(8);
    let track = call.prepare(seekable()).volume(0.25).start_at(from).play();
    assert_eq!(track.volume(), 0.25);
    fake.play_for(GUILD, step).await;
    assert_eq!((plain.position(), plain.volume()), (step, 1.0));
    // Nothing of its beginning was played.
    assert_eq!(track.position(), from + step);

    call.pause();
    let paused = call.prepare(seekable()).start_at(from).paused().play_only();
    assert!(!call.is_paused() && paused.is_paused());
    fake.play_for(GUILD, step).await;
    assert_eq!(paused.position(), from);
    assert_eq!(track.end(), Some(TrackEnd::Replaced));
    paused.resume();
    fake.play_for(GUILD, step).await;
    assert_eq!(paused.position(), from + step);

    // What cannot be sought starts at its beginning.
    let radio = call.prepare(silence(100)).start_at(from).play_only();
    fake.play_for(GUILD, step).await;
    assert_eq!(radio.position(), step);
}

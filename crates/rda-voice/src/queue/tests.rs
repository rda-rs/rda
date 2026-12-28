use std::sync::atomic::{AtomicU32, Ordering};

use super::*;
use crate::tests::{CHANNEL, Setup, channel, guild, next, setup};
use crate::{Call, CallEvents, DisconnectReason, input};

/// A song of `frames` frames.
fn song(title: &str, frames: usize) -> Song {
    Song::new(title, move || async move {
        Ok(input::frames(vec![[0xF8, 0xFF, 0xFE]; frames]).into())
    })
}

/// The next thing the queue reports, leaving the tracks' own events out.
async fn report(events: &mut CallEvents) -> String {
    loop {
        match next(events).await {
            CallEvent::SongStart { song } => return song.title().to_owned(),
            CallEvent::SongFailed { song, error } => return format!("{}: {error}", song.title()),
            CallEvent::QueueEnd => return "end".to_owned(),
            _ => {}
        }
    }
}

async fn joined() -> (Setup, Call, CallEvents) {
    let setup = setup(Duration::from_secs(5)).await;
    let call = setup.voice.join(guild(), channel(CHANNEL)).await.unwrap();
    let events = call.events();
    (setup, call, events)
}

fn titles(queue: &Queue) -> Vec<String> {
    let songs = queue.upcoming();
    songs.iter().map(|song| song.title().to_owned()).collect()
}

const LONG: usize = 100_000;

#[tokio::test]
async fn songs_play_in_order_and_broken_ones_are_passed_over() {
    let (_setup, call, mut events) = joined().await;
    let queue = call.queue();
    assert_eq!(queue.push(song("a", 2)), 0);
    queue.extend([
        Song::new("broken", || async { Err(InputError::new("no audio")) }),
        Song::new("panics", || async { panic!("on purpose") }),
        song("silent", 0),
        song("b", 2),
    ]);
    assert_eq!(report(&mut events).await, "a");
    assert_eq!(report(&mut events).await, "broken: no audio");
    assert_eq!(report(&mut events).await, "panics: loading the song failed");
    assert_eq!(report(&mut events).await, "silent");
    assert_eq!(report(&mut events).await, "silent: the song has no audio");
    assert_eq!(report(&mut events).await, "b");
    assert_eq!(report(&mut events).await, "end");
    assert!(queue.current().is_none() && queue.is_empty());

    // It goes on with whatever comes later, from every handle.
    call.queue().push(song("c", 1));
    assert_eq!(report(&mut events).await, "c");
}

#[tokio::test]
async fn songs_are_skipped_reordered_and_removed() {
    let (_setup, call, mut events) = joined().await;
    let queue = call.queue();
    let user = UserId::new(5).unwrap();
    queue.push(song("a", LONG).requested_by(user));
    assert_eq!(report(&mut events).await, "a");
    assert_eq!(queue.current().unwrap().requester(), Some(user));
    assert_eq!(queue.push(song("b", LONG)), 1);
    assert_eq!(queue.push(song("c", LONG)), 2);
    queue.push_next(song("first", LONG));
    assert_eq!(titles(&queue), ["first", "b", "c"]);
    assert_eq!(queue.remove(1).unwrap().title(), "b");
    assert!(queue.remove(7).is_none());

    // Also while it repeats the song or is paused.
    queue.set_repeat(Repeat::Song);
    queue.pause();
    assert_eq!(queue.skip().unwrap().title(), "a");
    assert_eq!(report(&mut events).await, "first");
    assert!(!queue.is_paused());

    queue.extend((0..50).map(|n| song(&n.to_string(), 1)));
    let before = titles(&queue);
    queue.shuffle();
    let mut after = titles(&queue);
    assert_ne!(after, before);
    after.sort();
    let mut sorted = before;
    sorted.sort();
    assert_eq!(after, sorted);
    queue.clear();
    assert!(queue.is_empty());
    assert_eq!(queue.current().unwrap().title(), "first");
}

#[tokio::test]
async fn the_song_or_the_queue_repeats() {
    let (_setup, call, mut events) = joined().await;
    let queue = call.queue();
    queue.set_repeat(Repeat::Song);
    queue.push(song("a", 2));
    queue.push(song("b", LONG));
    for _ in 0..3 {
        assert_eq!(report(&mut events).await, "a");
    }
    queue.set_repeat(Repeat::Queue);
    assert_eq!(report(&mut events).await, "b");
    // A skipped song stays in the queue, a stopped queue is empty.
    queue.skip();
    assert_eq!(report(&mut events).await, "a");
    assert_eq!(report(&mut events).await, "b");
    queue.stop();
    assert_eq!(report(&mut events).await, "end");
    assert!(queue.is_empty() && queue.current().is_none());
}

#[tokio::test]
async fn a_paused_queue_waits_and_its_volume_holds_for_every_song() {
    let (_setup, call, mut events) = joined().await;
    let queue = call.queue();
    queue.set_volume(0.5);
    queue.pause();
    queue.push(song("a", 3));
    queue.push(song("b", LONG));
    tokio::task::yield_now().await;
    assert!(queue.current().is_none());
    queue.resume();
    assert_eq!(report(&mut events).await, "a");
    assert_eq!(report(&mut events).await, "b");
    let track = queue.track().unwrap();
    assert_eq!(track.volume(), 0.5);
    queue.set_volume(0.25);
    assert_eq!(track.volume(), 0.25);
    queue.pause();
    assert!(track.is_paused());

    // Another track takes over; the queue waits until it is resumed.
    queue.push(song("c", LONG));
    call.play_only(input::frames(vec![[0xF8, 0xFF, 0xFE]; 2]))
        .ended()
        .await;
    assert_eq!(track.end(), Some(TrackEnd::Replaced));
    assert!(queue.is_paused());
    assert_eq!(titles(&queue), ["c"]);
    queue.resume();
    assert_eq!(report(&mut events).await, "c");
}

#[tokio::test]
async fn a_song_is_skipped_while_it_loads() {
    let (_setup, call, mut events) = joined().await;
    let queue = call.queue();
    let loads = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&loads);
    queue.push(Song::new("slow", move || {
        counted.fetch_add(1, Ordering::SeqCst);
        std::future::pending()
    }));
    queue.push(song("b", LONG));
    crate::fake::until("loading", || loads.load(Ordering::SeqCst) == 1).await;
    assert_eq!(queue.current().unwrap().title(), "slow");
    assert!(queue.track().is_none());
    // A change that does not concern the song leaves it loading.
    queue.push(song("c", LONG));
    assert_eq!(queue.skip().unwrap().title(), "slow");
    assert_eq!(report(&mut events).await, "b");
    assert_eq!(loads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_queue_ends_with_the_call() {
    let (_setup, call, mut events) = joined().await;
    let queue = call.queue();
    queue.push(song("a", LONG));
    queue.push(song("b", LONG));
    assert_eq!(report(&mut events).await, "a");
    call.leave().await;
    crate::fake::until("the queue to end", || queue.is_empty()).await;
    assert!(queue.current().is_none());
    assert_eq!(queue.push(song("c", 1)), 0);
    assert!(queue.is_empty());
    loop {
        match events.next().await {
            Some(CallEvent::Disconnected(reason)) => {
                assert_eq!(reason, DisconnectReason::Left);
            }
            Some(CallEvent::SongStart { song }) => panic!("{song:?} started"),
            Some(_) => {}
            None => break,
        }
        if call.state() == CallState::Disconnected(DisconnectReason::Left) {
            break;
        }
    }
}

#[tokio::test]
async fn songs_come_from_files_and_bytes() {
    let missing = Song::file("missing", "no/such/file.opus");
    let error = (missing.0.load)().await.unwrap_err();
    assert!(
        error.to_string().contains("no/such/file.opus") || error.to_string().contains("file.opus")
    );
    let garbage = Song::bytes("garbage", vec![1, 2, 3]);
    assert!((garbage.0.load)().await.is_err());
    let song = Song::bytes("a", vec![]).with_duration(Duration::from_secs(3));
    assert_eq!(song.duration(), Some(Duration::from_secs(3)));
    assert_eq!(song, song.clone());
    assert_ne!(song, garbage);
}

/// The types these are part of had these traits before the queue.
#[test]
fn calls_and_events_stay_unwind_safe() {
    fn check<T: Send + Sync + Unpin + std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}
    check::<CallEvent>();
    check::<Call>();
    check::<Song>();
    check::<Queue>();
}

#[tokio::test]
async fn the_next_song_is_loaded_while_the_current_one_plays() {
    let (_setup, call, mut events) = joined().await;
    let queue = call.queue();
    let loads = Arc::new(Mutex::new(Vec::new()));
    let counted = |title: &'static str| {
        let loads = Arc::clone(&loads);
        Song::new(title, move || {
            loads.lock().unwrap().push(title);
            async { Ok(input::frames(vec![[0xF8, 0xFF, 0xFE]; LONG]).into()) }
        })
    };
    let loaded = |titles: &[&str]| *loads.lock().unwrap() == titles;

    queue.extend([counted("a"), counted("b"), counted("c")]);
    assert_eq!(report(&mut events).await, "a");
    crate::fake::until("b to load", || loaded(&["a", "b"])).await;
    // Another song comes first: that one is loaded, and `b` again later.
    queue.push_next(counted("d"));
    crate::fake::until("d to load", || loaded(&["a", "b", "d"])).await;
    queue.skip();
    assert_eq!(report(&mut events).await, "d");
    crate::fake::until("b to load", || loaded(&["a", "b", "d", "b"])).await;
    queue.skip();
    assert_eq!(report(&mut events).await, "b");
    crate::fake::until("c to load", || loaded(&["a", "b", "d", "b", "c"])).await;
}

/// `song` with the length its frames have.
#[cfg(feature = "mixer")]
fn timed(title: &str, frames: u32) -> Song {
    song(title, frames as usize).with_duration(FRAME * frames)
}

#[cfg(feature = "mixer")]
#[tokio::test]
async fn songs_blend_into_each_other() {
    let (_setup, call, mut events) = joined().await;
    let queue = call.queue();
    // Slow enough that a busy machine still sees the songs overlap, and the
    // second song keeps its whole volume for two seconds in between.
    queue.set_crossfade(Duration::from_secs(1));
    assert_eq!(queue.crossfade(), Duration::from_secs(1));
    queue.set_volume(0.5);
    queue.extend([timed("a", 100), timed("b", 200), song("c", LONG)]);

    assert_eq!(report(&mut events).await, "a");
    let first = queue.track().unwrap();
    assert_eq!(report(&mut events).await, "b");
    // The second song started before the end of the first, from silence.
    assert_eq!(first.end(), None);
    assert!(first.position() >= Duration::from_millis(980));
    let second = queue.track().unwrap();
    assert_ne!(first.id(), second.id());
    assert!(second.volume() < 0.4, "{}", second.volume());
    assert_eq!(queue.current().unwrap().title(), "b");
    assert_eq!(titles(&queue), ["c"]);
    first.ended().await;
    crate::fake::until("the second song to come in", || second.volume() == 0.5).await;
    assert_eq!(report(&mut events).await, "c");
    assert_eq!(second.end(), None);
    // Both stop, not only the current one.
    queue.stop();
    assert_eq!(second.ended().await, TrackEnd::Stopped);
    assert_eq!(report(&mut events).await, "end");
}

#[cfg(feature = "mixer")]
#[tokio::test]
async fn a_blend_follows_jumps_pauses_and_repeats() {
    let (_setup, call, mut events) = joined().await;
    let queue = call.queue();
    queue.set_crossfade(Duration::from_millis(300));
    queue.set_repeat(Repeat::Song);
    // Long enough that only the jump gets to its end.
    let source = || input::Pcm::new(vec![0.1; 1_920 * 3_000]);
    queue.push(Song::new("a", move || async move { Ok(source().into()) }));
    assert_eq!(report(&mut events).await, "a");
    let first = queue.track().unwrap();
    first.seek(Duration::from_millis(59_600)).await.unwrap();
    assert_eq!(report(&mut events).await, "a");
    let second = queue.track().unwrap();
    assert_ne!(first.id(), second.id());
    queue.pause();
    assert!(first.is_paused() || first.end().is_some());
    queue.resume();
    queue.skip();
    second.ended().await;
    first.ended().await;
    assert_eq!(report(&mut events).await, "end");
}

#[cfg(feature = "mixer")]
#[tokio::test]
async fn a_repeated_track_blends_only_at_its_last_end() {
    let (_setup, call, mut events) = joined().await;
    let queue = call.queue();
    // Long, so that a slow machine still looks while the song goes out.
    queue.set_crossfade(Duration::from_secs(2));
    queue.push(Song::new("a", || async {
        Ok(input::Pcm::new(vec![0.1; 1_920 * 200]).into())
    }));
    queue.push(song("b", LONG));
    assert_eq!(report(&mut events).await, "a");
    let first = queue.track().unwrap();
    assert_eq!(first.duration(), Some(Duration::from_secs(4)));
    first.repeat(1);
    first.seek(Duration::from_millis(3_900)).await.unwrap();
    assert_eq!(report(&mut events).await, "b");
    assert_eq!(first.repeats_left(), 0);
    assert!(first.position() >= Duration::from_millis(1_980));
    assert_eq!(first.end(), None, "the last playback blends");
}

#[cfg(feature = "decode")]
#[tokio::test]
async fn songs_know_what_their_files_say() {
    let file: &[u8] = include_bytes!("../input/testdata/tagged.mp3");
    let song = Song::open_bytes("upload", file).await.unwrap();
    assert_eq!(song.title(), "Über den Wolken");
    assert_eq!(song.artist(), Some("Test Tone"));
    assert!(song.duration().unwrap() > Duration::from_millis(990));

    let file: &[u8] = include_bytes!("../input/testdata/tone.flac");
    let song = Song::open_bytes("upload", file).await.unwrap();
    assert_eq!((song.title(), song.artist()), ("upload", None));

    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/src/input/testdata");
    let song = Song::open_file(format!("{folder}/tone.flac"))
        .await
        .unwrap();
    assert_eq!(song.title(), "tone");
    assert!(Song::open_file(format!("{folder}/none")).await.is_err());
    assert!(Song::open_bytes("x", vec![1, 2, 3]).await.is_err());
}

#[cfg(all(feature = "decode", feature = "url"))]
#[test]
fn songs_from_links_are_named_after_the_file() {
    for (url, name) in [
        ("https://example.com/a/song.mp3?ex=1/2.3", "song"),
        ("https://example.com/live", "live"),
        ("https://example.com/", "Unknown title"),
        ("https://example.com", "Unknown title"),
        ("nothing", "Unknown title"),
    ] {
        assert_eq!(name_in(url), name, "{url}");
    }
}

#[cfg(all(feature = "decode", feature = "url"))]
#[tokio::test]
async fn songs_from_links_know_what_their_files_say() {
    use rda_http::fetch::{FetchPolicy, Fetcher, WebRequest, WebResponse};

    let tagged: &'static [u8] = include_bytes!("../input/testdata/tagged.mp3");
    let plain: &'static [u8] = include_bytes!("../input/testdata/tone.flac");
    let downloads = Arc::new(AtomicU32::new(0));
    let counted = Arc::clone(&downloads);
    let policy = FetchPolicy::hosts(["example.com"]);
    let fetcher = Fetcher::answered_by(policy, move |request: &WebRequest| {
        counted.fetch_add(1, Ordering::SeqCst);
        if request.is_for("https://example.com/tagged.mp3") {
            WebResponse::new(200, tagged)
        } else if request.is_for("https://example.com/music/tone.flac?ex=1") {
            WebResponse::new(200, plain)
        } else if request.is_for("https://example.com/page") {
            WebResponse::new(200, "<html>")
        } else {
            WebResponse::new(404, "")
        }
    });

    let song = Song::open_url(&fetcher, "https://example.com/tagged.mp3").await;
    let song = song.unwrap();
    assert_eq!(song.title(), "Über den Wolken");
    assert_eq!(song.artist(), Some("Test Tone"));
    assert!(song.duration().unwrap() > Duration::from_millis(990));
    // The file is not kept, but downloaded again to play it.
    assert_eq!(downloads.load(Ordering::SeqCst), 1);
    assert!((song.0.load)().await.is_ok());
    assert_eq!(downloads.load(Ordering::SeqCst), 2);

    let song = Song::open_url(&fetcher, "https://example.com/music/tone.flac?ex=1").await;
    let song = song.unwrap();
    assert_eq!((song.title(), song.artist()), ("tone", None));

    for (link, part) in [
        ("https://example.com/none.mp3", "404"),
        ("https://other.test/a.mp3", "other.test"),
    ] {
        let error = Song::open_url(&fetcher, link).await.unwrap_err();
        assert!(error.to_string().contains(part), "{error}");
    }
    let page = Song::open_url(&fetcher, "https://example.com/page").await;
    assert!(page.is_err(), "no audio file");
}

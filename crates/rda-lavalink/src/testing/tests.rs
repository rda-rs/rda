//! What a bot sees of the fake server.

use std::time::Duration;

use rda_model::id::{ChannelId, GuildId};

use super::*;
use crate::model::{Event, LoadResult, TrackEndReason};
use crate::queue::Repeat;
use crate::{Error, Events, LavalinkEvent, Player};

fn guild() -> GuildId {
    GuildId::new(1).unwrap()
}

fn channel(id: u64) -> ChannelId {
    ChannelId::new(id).unwrap()
}

fn track(title: &str) -> Track {
    FakeLavalink::track(title, Duration::from_secs(60))
}

async fn joined() -> (FakeLavalink, Player) {
    let fake = FakeLavalink::new();
    let player = fake.lavalink().join(guild(), channel(2)).await.unwrap();
    (fake, player)
}

/// The title of the track that starts next.
async fn next(fake: &FakeLavalink) -> String {
    fake.next_track(1).await.info.title
}

async fn next_end(events: &mut Events) -> TrackEndReason {
    loop {
        if let Some(LavalinkEvent::Player(Event::TrackEnd { reason, .. })) = events.next().await {
            return reason;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_queue_plays_to_its_end() {
    let (fake, player) = joined().await;
    let mut events = fake.lavalink().events();
    player.enqueue(track("a")).await.unwrap();
    player.enqueue(track("b")).await.unwrap();
    assert_eq!(next(&fake).await, "a");
    assert_eq!(player.queue().len(), 1);

    fake.finish(1).await;
    assert_eq!(next_end(&mut events).await, TrackEndReason::Finished);
    assert_eq!(next(&fake).await, "b");

    fake.fail(1, "gone").await;
    assert_eq!(next_end(&mut events).await, TrackEndReason::LoadFailed);
    assert!(player.now_playing().is_none());
    assert!(fake.player(1).unwrap().track.is_none());
    // Nothing plays: nothing ends.
    fake.finish(1).await;
}

#[tokio::test(start_paused = true)]
async fn skip_stop_and_repeat_work() {
    let (fake, player) = joined().await;
    let mut events = fake.lavalink().events();
    player.enqueue(track("a")).await.unwrap();
    player.enqueue(track("b")).await.unwrap();
    player.skip().await.unwrap();
    assert_eq!(next_end(&mut events).await, TrackEndReason::Replaced);
    assert_eq!(
        (next(&fake).await, next(&fake).await),
        ("a".into(), "b".into())
    );

    player.set_repeat(Repeat::Track);
    fake.finish(1).await;
    assert_eq!(next(&fake).await, "b");

    player.stop().await.unwrap();
    assert_eq!(next_end(&mut events).await, TrackEndReason::Finished);
    assert_eq!(next_end(&mut events).await, TrackEndReason::Stopped);
    assert!(player.now_playing().is_none());
}

#[tokio::test(start_paused = true)]
async fn the_server_has_what_the_bot_set() {
    let (fake, player) = joined().await;
    player.play(&track("a")).await.unwrap();
    player.set_volume(40).await.unwrap();
    fake.play_for(1, Duration::from_secs(20)).await;
    let there = fake.player(1).unwrap();
    assert_eq!((there.volume, there.paused), (40, false));
    assert_eq!(there.state.position, Duration::from_secs(20));
    assert_eq!(player.snapshot().unwrap().position, Duration::from_secs(20));

    player.pause().await.unwrap();
    fake.play_for(1, Duration::from_secs(60)).await;
    fake.finish(1).await;
    assert!(fake.player(1).unwrap().track.is_some(), "it is paused");

    player.resume().await.unwrap();
    fake.play_for(1, Duration::from_secs(60)).await;
    assert!(player.now_playing().is_none(), "it came to its end");
}

#[tokio::test(start_paused = true)]
async fn a_track_with_an_end_stops_there() {
    let (fake, player) = joined().await;
    let track = track("a");
    let end = Duration::from_secs(10);
    player.play(&track).end_at(end).await.unwrap();
    fake.play_for(1, end).await;
    assert!(player.now_playing().is_none());
}

#[tokio::test(start_paused = true)]
async fn loads_what_the_test_serves() {
    let fake = FakeLavalink::new();
    let lavalink = fake.lavalink();
    let titles = |found: &LoadResult| -> Vec<String> {
        let tracks = found.tracks().iter();
        tracks.map(|track| track.info.title.clone()).collect()
    };
    let found = lavalink.load("https://example.com/Über.mp3").await.unwrap();
    assert!(matches!(found, LoadResult::Track(_)));
    assert_eq!(titles(&found), ["https://example.com/Über.mp3"]);
    let found = lavalink.load("ytsearch:a song").await.unwrap();
    assert!(matches!(found, LoadResult::Search(_)));
    assert_eq!(titles(&found), ["a song"]);

    fake.serve("ytsearch:a song", [track("one"), track("two")]);
    let found = lavalink.load("ytsearch:a song").await.unwrap();
    assert_eq!(titles(&found), ["one", "two"]);
    fake.serve("nothing", []);
    assert_eq!(lavalink.load("nothing").await.unwrap(), LoadResult::Empty);
    fake.serve_playlist("list", "Mix", [track("one")]);
    let LoadResult::Playlist(list) = lavalink.load("list").await.unwrap() else {
        panic!("not a playlist");
    };
    assert_eq!((list.info.name.as_str(), list.tracks.len()), ("Mix", 1));
    fake.fail_load("broken", "not available");
    let LoadResult::Error(error) = lavalink.load("broken").await.unwrap() else {
        panic!("not an error");
    };
    assert_eq!(error.message.as_deref(), Some("not available"));

    let saved = [track("one").encoded, track("two").encoded];
    let read = lavalink.decode_tracks(&saved).await.unwrap();
    assert_eq!(read, [track("one"), track("two")]);
    assert!(lavalink.decode_track("no track").await.is_err());
}

#[tokio::test(start_paused = true)]
async fn moderators_move_and_kick_the_bot() {
    let (fake, player) = joined().await;
    let mut events = fake.lavalink().events();
    fake.move_to(1, 3);
    assert_eq!(player.snapshot().unwrap().channel_id, Some(channel(3)));
    fake.kick(1);
    assert!(fake.lavalink().player(guild()).is_none());
    assert!(matches!(
        events.next().await,
        Some(LavalinkEvent::PlayerDisconnected { .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn a_refused_join_times_out() {
    let fake = FakeLavalink::new();
    fake.refuse_joins(true);
    let error = fake.lavalink().join(guild(), channel(2)).await.unwrap_err();
    assert!(matches!(error, Error::VoiceTimeout { .. }));
    fake.refuse_joins(false);
    fake.lavalink().join(guild(), channel(2)).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn music_goes_on_after_a_restart_of_the_server() {
    let (fake, player) = joined().await;
    player.enqueue(track("a")).await.unwrap();
    assert_eq!(next(&fake).await, "a");
    fake.go_down().await;
    assert!(matches!(
        fake.lavalink().load("b").await,
        Err(Error::NoNodes)
    ));
    assert!(player.pause().await.is_err());
    fake.come_back().await;
    assert_eq!(next(&fake).await, "a");
    fake.finish(1).await;
    assert!(player.now_playing().is_none());
}

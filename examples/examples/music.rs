//! A music bot that plays through a Lavalink server: `/play`, `/skip`,
//! `/pause`, `/resume`, `/volume` and `/leave`, with a queue per server.
//!
//! It needs a running Lavalink v4 server (see the music chapter of the
//! guide); this example expects one on `localhost:2333` with the password
//! from `LAVALINK_PASSWORD` (Lavalink's sample default is
//! `youshallnotpass`). Run it with a bot token in `RDA_TOKEN`:
//!
//! ```text
//! LAVALINK_PASSWORD=youshallnotpass RDA_TOKEN=... cargo run -p rda-examples --example music
//! ```
//!
//! Then join a voice channel and type `/play query:<a URL or search>`.
//! Searches like `ytsearch:...` work only with a source plugin on the
//! server; a plain HTTP URL to an audio file always works.

// An example prints to the terminal; the library itself never does.
#![allow(clippy::print_stdout)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rda::cache::{Cache, CachePolicy};
use rda::lavalink::model::{Event, LoadResult};
use rda::lavalink::node::NodeConfig;
use rda::lavalink::queue::Queue;
use rda::lavalink::{Lavalink, LavalinkEvent};
use rda::model::id::GuildId;
use rda::prelude::*;

/// The queues of every server; clones share them.
#[derive(Clone, Default)]
struct Queues(Arc<Mutex<HashMap<GuildId, Queue>>>);

/// Plays a song, or queues it when one is playing
#[command(guild_only)]
async fn play(
    ctx: Ctx,
    cache: Arc<Cache>,
    State(lavalink): State<Lavalink>,
    State(queues): State<Queues>,
    #[option(desc = "A URL, or a search such as ytsearch:...")] query: String,
) -> Result {
    let guild = ctx.guild_id()?;
    // Loading and joining take a moment: answer within Discord's 3 s.
    ctx.defer().await?;
    let channel = cache
        .guild(guild)
        .and_then(|guild| guild.voice_state(ctx.user_id()))
        .and_then(|state| state.channel_id)
        .or_user("Join a voice channel first.")?;
    let loaded = lavalink.load(&query).await?;
    let track = match &loaded {
        LoadResult::Error(error) => bail!("That could not be loaded: {}", error),
        other => other.first().cloned().or_user("Nothing was found.")?,
    };
    let player = match lavalink.player(guild) {
        Some(player) => player,
        None => lavalink.join(guild, channel).await?,
    };
    let playing = player.snapshot().is_some_and(|now| now.track.is_some());
    if playing {
        queues
            .0
            .lock()
            .unwrap()
            .entry(guild)
            .or_default()
            .push(track.clone());
        ctx.reply(format!("Queued **{}**", track.info.title))
            .await?;
    } else {
        player.play(&track).await?;
        ctx.reply(format!("Playing **{}**", track.info.title))
            .await?;
    }
    Ok(())
}

/// Skips to the next song
#[command(guild_only)]
async fn skip(ctx: Ctx, State(lavalink): State<Lavalink>, State(queues): State<Queues>) -> Result {
    let guild = ctx.guild_id()?;
    let player = lavalink.player(guild).or_user("Nothing is playing.")?;
    let next = queues.0.lock().unwrap().entry(guild).or_default().pop();
    match next {
        Some(track) => {
            player.play(&track).await?;
            ctx.reply(format!("Playing **{}**", track.info.title))
                .await?;
        }
        None => {
            player.stop().await?;
            ctx.reply("The queue is empty.").await?;
        }
    }
    Ok(())
}

/// Pauses the music
#[command(guild_only)]
async fn pause(ctx: Ctx, State(lavalink): State<Lavalink>) -> Result {
    let player = lavalink
        .player(ctx.guild_id()?)
        .or_user("Nothing is playing.")?;
    player.pause(true).await?;
    ctx.reply("Paused.").await?;
    Ok(())
}

/// Resumes the music
#[command(guild_only)]
async fn resume(ctx: Ctx, State(lavalink): State<Lavalink>) -> Result {
    let player = lavalink
        .player(ctx.guild_id()?)
        .or_user("Nothing is playing.")?;
    player.pause(false).await?;
    ctx.reply("Resumed.").await?;
    Ok(())
}

/// Sets the volume
#[command(guild_only)]
async fn volume(
    ctx: Ctx,
    State(lavalink): State<Lavalink>,
    #[option(desc = "Percent", min = 0, max = 200)] percent: i64,
) -> Result {
    let player = lavalink
        .player(ctx.guild_id()?)
        .or_user("Nothing is playing.")?;
    player
        .set_volume(u16::try_from(percent).unwrap_or(100))
        .await?;
    ctx.reply(format!("Volume set to {percent}%.")).await?;
    Ok(())
}

/// Stops the music and leaves the voice channel
#[command(guild_only)]
async fn leave(ctx: Ctx, State(lavalink): State<Lavalink>, State(queues): State<Queues>) -> Result {
    let guild = ctx.guild_id()?;
    queues.0.lock().unwrap().remove(&guild);
    lavalink.leave(guild).await?;
    ctx.reply("Bye!").await?;
    Ok(())
}

/// Plays the next queued song whenever one finishes.
async fn play_queued(lavalink: Lavalink, queues: Queues) {
    let mut events = lavalink.events();
    while let Some(event) = events.recv().await {
        let LavalinkEvent::Player(Event::TrackEnd {
            guild_id,
            track,
            reason,
            ..
        }) = event
        else {
            continue;
        };
        let next = queues
            .0
            .lock()
            .unwrap()
            .entry(guild_id)
            .or_default()
            .advance(Some(&track), &reason);
        if let (Some(next), Some(player)) = (next, lavalink.player(guild_id))
            && let Err(error) = player.play(&next).await
        {
            println!("Could not play the next song: {error}");
        }
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let password = std::env::var("LAVALINK_PASSWORD").unwrap_or_else(|_| "youshallnotpass".into());
    let lavalink = Lavalink::builder()
        .node(NodeConfig::new("local", "localhost:2333", password))
        .build()?;
    let queues = Queues::default();
    tokio::spawn(play_queued(lavalink.clone(), queues.clone()));

    Client::builder(Token::from_env()?)
        // Connects Lavalink to the bot's voice events and provides it to
        // commands as `State<Lavalink>`.
        .lavalink(lavalink)
        .state(queues)
        // The cache must keep members' voice states to find the user's
        // channel.
        .cache(CachePolicy::default().voice_states(true))
        .commands((play, skip, pause, resume, volume, leave))
        .run()
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}

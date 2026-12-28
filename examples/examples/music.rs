//! A music bot that plays through a Lavalink server: `/play`, `/skip`,
//! `/queue`, `/pause`, `/resume`, `/volume`, `/stop` and `/leave`, with a
//! queue per server.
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
//! Then join a voice channel and type `/play query:<a link or search>`.
//! Searches like `ytsearch:...` work only with a source plugin on the
//! server. A plain URL to an audio file needs Lavalink's `http` source.
//! Turn that source off (`LAVALINK_SERVER_SOURCES_HTTP=false`) before
//! members you do not know use the bot: it opens every address the server
//! can reach, also those inside your network.

use rda::cache::CachePolicy;
use rda::lavalink::model::{LoadResult, Track};
use rda::lavalink::node::NodeConfig;
use rda::lavalink::{Enqueued, Lavalink, Player};
use rda::model::format::safe;
use rda::prelude::*;

/// The server's player, or a message for the user when the bot is not in
/// voice there.
fn player(ctx: &Ctx, lavalink: &Lavalink) -> Result<Player> {
    lavalink
        .player(ctx.guild_id()?)
        .or_user("Nothing is playing.")
}

/// A track's title for a message. Whoever uploaded the track chose it: it may
/// be long, and `*` or `_` in it must not change how the message looks.
fn title(track: &Track) -> String {
    let title: String = track.info.title.chars().take(80).collect();
    format!("**{}**", safe(&title))
}

/// Plays a song, or queues it when one is playing
#[command(guild_only)]
async fn play(
    ctx: Ctx,
    State(lavalink): State<Lavalink>,
    #[option(desc = "A link, or a search such as ytsearch:...")] query: String,
) -> Result {
    // Answers "You are not in a voice channel." for users who are not.
    let channel = ctx.voice_channel().await?;
    // Loading and joining take a moment: answer within Discord's 3 s.
    ctx.defer().await?;
    let track = match lavalink.load(&query).await? {
        LoadResult::Error(error) => bail!("That could not be loaded: {}", error),
        loaded => loaded.first().cloned().or_user("Nothing was found.")?,
    };
    // Joins the channel, or moves there when the bot is elsewhere.
    let player = lavalink.join(ctx.guild_id()?, channel).await?;
    let title = title(&track);
    let answer = match player.enqueue(track).await? {
        Enqueued::Playing => format!("Playing {title}"),
        Enqueued::Queued { position, .. } => format!("Queued {title} at #{position}"),
        _ => format!("Added {title}"),
    };
    ctx.reply(answer).await?;
    Ok(())
}

/// Skips to the next song
#[command(guild_only)]
async fn skip(ctx: Ctx, State(lavalink): State<Lavalink>) -> Result {
    match player(&ctx, &lavalink)?.skip().await? {
        Some(track) => ctx.reply(format!("Playing {}", title(&track))),
        None => ctx.reply("The queue is empty."),
    }
    .await?;
    Ok(())
}

/// Shows what is playing and what comes next
#[command(guild_only)]
async fn queue(ctx: Ctx, State(lavalink): State<Lavalink>) -> Result {
    let player = player(&ctx, &lavalink)?;
    let now = player
        .now_playing()
        .map_or_else(|| "nothing".to_owned(), |track| title(&track));
    let mut text = format!("Now: {now}");
    for (index, track) in player.queue().iter().take(10).enumerate() {
        text.push_str(&format!("\n{}. {}", index + 1, title(track)));
    }
    ctx.reply(text).await?;
    Ok(())
}

/// Pauses the music
#[command(guild_only)]
async fn pause(ctx: Ctx, State(lavalink): State<Lavalink>) -> Result {
    player(&ctx, &lavalink)?.pause().await?;
    ctx.reply("Paused.").await?;
    Ok(())
}

/// Resumes the music
#[command(guild_only)]
async fn resume(ctx: Ctx, State(lavalink): State<Lavalink>) -> Result {
    player(&ctx, &lavalink)?.resume().await?;
    ctx.reply("Resumed.").await?;
    Ok(())
}

/// Sets the volume
#[command(guild_only)]
async fn volume(
    ctx: Ctx,
    State(lavalink): State<Lavalink>,
    #[option(desc = "Percent", min = 0, max = 200)] percent: u16,
) -> Result {
    player(&ctx, &lavalink)?.set_volume(percent).await?;
    ctx.reply(format!("Volume set to {percent}%.")).await?;
    Ok(())
}

/// Stops the music and empties the queue
#[command(guild_only)]
async fn stop(ctx: Ctx, State(lavalink): State<Lavalink>) -> Result {
    player(&ctx, &lavalink)?.stop().await?;
    ctx.reply("Stopped.").await?;
    Ok(())
}

/// Leaves the voice channel
#[command(guild_only)]
async fn leave(ctx: Ctx, State(lavalink): State<Lavalink>) -> Result {
    lavalink.leave(ctx.guild_id()?).await?;
    ctx.reply("Bye!").await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    let password = std::env::var("LAVALINK_PASSWORD").unwrap_or_else(|_| "youshallnotpass".into());
    let lavalink = Lavalink::builder()
        .node(NodeConfig::new("local", "localhost:2333", password))
        .build()?;

    Client::from_env()?
        // Connects Lavalink to the bot's voice events and provides it to
        // commands as `State<Lavalink>`.
        .lavalink(lavalink)
        // Keeps members' voice states, so `ctx.voice_channel()` finds the
        // user's channel without asking Discord.
        .cache(CachePolicy::default().voice_states(true))
        .commands((play, skip, queue, pause, resume, volume, stop, leave))
        .run()
        .await
}

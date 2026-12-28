//! Testing toolkit for RDA bots: `TestBot`, a mock Discord REST server, a fake gateway and a test clock. Use it as a dev-dependency from integration tests.
//!
//! - [`mock::MockDiscord`]: a fake Discord REST API for testing code that
//!   uses `rda_http::client::Http`.
//! - `bot::TestBot` (`gateway` feature): runs a router against the mock
//!   and uses commands and components as a user would.
//! - `client::TestClient` (`gateway` feature): runs a whole bot, with its
//!   events, plugins, cache and tasks, against the mock.
//! - `flow::FlowHarness` (`flows` feature): drives a flow end to end,
//!   across its prompts, its deadlines and restarts of the bot.
//! - [`sent::SentMessage`]: what a bot sent, read into typed fields
//!   (text, embeds, buttons) for assertions.
//! - [`commands`]: a test that keeps the command lock file current.
//! - `gateway::FakeGateway` (`gateway` feature): a local fake of the
//!   Discord gateway.
//! - `voice::FakeVoice` (`voice` feature): voice channels without a voice
//!   server.
//! - `lavalink::FakeLavalink` (`lavalink` feature): a Lavalink server that
//!   plays nothing and needs no time.
//! - [`web::MockWeb`]: answers a `Fetcher` in place of the internet.
//! - [`sim::Sim`]: a deterministic simulation harness that injects seeded
//!   faults and records a replayable trace.
//! - `replay::Replay` (`replay` feature): replays a recording of a
//!   production bot against a bot under test.
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

// The `cache` feature only forwards to rda-cache's features; no code
// names the crate.
#[cfg(feature = "cache")]
use rda_cache as _;

#[cfg(feature = "gateway")]
mod answers;
#[cfg(feature = "gateway")]
pub mod bot;
#[cfg(feature = "gateway")]
pub mod client;
pub mod commands;
#[cfg(feature = "flows")]
pub mod flow;
#[cfg(feature = "gateway")]
mod form;
#[cfg(feature = "gateway")]
pub mod gateway;
#[cfg(feature = "lavalink")]
pub mod lavalink {
    //! A Lavalink server for a bot under test, without a server and without
    //! Discord.
    //!
    //! Give [`FakeLavalink::lavalink`] to the bot where it expects its
    //! `State<Lavalink>`. Tracks play until the test says that they have
    //! ended.
    //!
    //! ```
    //! use rda::lavalink::Lavalink;
    //! use rda::prelude::*;
    //! use rda_test::bot::TestBot;
    //! use rda_test::lavalink::FakeLavalink;
    //!
    //! /// Plays a song
    //! #[command]
    //! async fn play(ctx: Ctx, song: String, State(lavalink): State<Lavalink>) -> Result {
    //!     let (guild, channel) = (GuildId::new(1).unwrap(), ChannelId::new(2).unwrap());
    //!     let player = lavalink.join(guild, channel).await?;
    //!     let found = lavalink.load(&format!("ytsearch:{song}")).await?;
    //!     let Some(track) = found.first() else {
    //!         ctx.reply("Nothing found.").await?;
    //!         return Ok(());
    //!     };
    //!     player.enqueue(track.clone()).await?;
    //!     ctx.reply(format!("Added {}.", track.info.title)).await?;
    //!     Ok(())
    //! }
    //!
    //! # #[tokio::main(flavor = "current_thread")]
    //! # async fn main() {
    //! let fake = FakeLavalink::new();
    //! let bot = TestBot::new(|router| router.register(play).state(fake.lavalink()));
    //! let answer = bot.slash("play").option("song", "Ode to Joy").send().await;
    //! answer.assert_replied_with("Added Ode to Joy.");
    //!
    //! assert_eq!(fake.next_track(1).await.info.title, "Ode to Joy");
    //! fake.finish(1).await;
    //! assert!(fake.player(1).unwrap().track.is_none());
    //!
    //! fake.serve("ytsearch:noise", []);
    //! let answer = bot.slash("play").option("song", "noise").send().await;
    //! answer.assert_replied_with("Nothing found.");
    //! # }
    //! ```

    pub use rda::lavalink::testing::FakeLavalink;
}
pub mod mock;
#[cfg(feature = "replay")]
pub mod replay;
pub mod sent;
#[cfg(feature = "gateway")]
mod servers;
pub mod sim;
#[cfg(feature = "voice")]
pub mod voice {
    //! Voice channels for a bot under test, without Discord and without a
    //! voice server.
    //!
    //! Give [`FakeVoice::voice`] to the bot where it expects its
    //! `State<Voice>`. Songs play until the test says that they have ended.
    //!
    //! ```
    //! use rda::prelude::*;
    //! use rda::voice::Voice;
    //! use rda::voice::input::{self, Input};
    //! use rda::voice::queue::Song;
    //! use rda_test::bot::TestBot;
    //! use rda_test::voice::FakeVoice;
    //!
    //! /// Plays a song
    //! #[command]
    //! async fn play(ctx: Ctx, State(voice): State<Voice>) -> Result {
    //!     let (guild, channel) = (GuildId::new(1).unwrap(), ChannelId::new(2).unwrap());
    //!     let call = voice.join(guild, channel).await?;
    //!     call.queue().push(Song::new("Ode to Joy", || async {
    //!         Ok(Input::from(input::frames([[0xF8, 0xFF, 0xFE]])))
    //!     }));
    //!     ctx.reply("Playing.").await?;
    //!     Ok(())
    //! }
    //!
    //! # #[tokio::main(flavor = "current_thread")]
    //! # async fn main() {
    //! let fake = FakeVoice::new();
    //! let bot = TestBot::new(|router| router.register(play).state(fake.voice()));
    //! bot.slash("play").send().await.assert_replied_with("Playing.");
    //!
    //! assert_eq!(fake.next_song(1).await.title(), "Ode to Joy");
    //! fake.finish(1).await;
    //! let guild = GuildId::new(1).unwrap();
    //! assert!(fake.voice().call(guild).unwrap().queue().is_empty());
    //! # }
    //! ```

    pub use rda::voice::testing::FakeVoice;
}
pub mod web;

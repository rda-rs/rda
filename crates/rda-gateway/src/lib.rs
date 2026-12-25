//! The Discord gateway client: shard connections and sessions, identify pacing, compression, the event processing pipeline and the internal waiter registry.
//!
//! Most bots use it through the `rda` crate's client. It has the IO-free
//! building blocks of a shard in [`shard`]: the envelope scanner,
//! transport decompression, heartbeat, the session state machine, the
//! reconnect governor and the outgoing command limit; the shard IO task
//! ([`shard::task`]); the processing task ([`pipeline::process`]) with the
//! byte budget, the watermark and the parse pool for large payloads
//! ([`pipeline::parse_pool`]); and the boundary traits [`dispatch`] and
//! [`rest`]; [`persist`], which carries a session across a process
//! restart; and, with the feature `unstable-event-source`, `source`: events
//! from a broker instead of the process's own shards.
//!
//! # Running a shard on its own
//!
//! [`shard::task::run`] is one shard: it connects, identifies, keeps the
//! session alive and reconnects, and hands out the dispatch frames. This is
//! enough for a program that needs the events and nothing else, such as
//! one that forwards them somewhere.
//!
//! ```no_run
//! use std::sync::Arc;
//!
//! use rda_base::time::Clock;
//! use rda_gateway::dispatch::Payload;
//! use rda_gateway::pipeline::process::parse;
//! use rda_gateway::shard::session::{SessionConfig, ShardId};
//! use rda_gateway::shard::task::{ShardEvent, ShardOptions, run};
//! use rda_model::gateway::Intents;
//! use rda_model::secret::Token;
//! use rda_rt::tokio::{Cancellation, RealClock};
//! use rda_store::identify::MemoryIdentifyQueue;
//! use tokio::sync::mpsc;
//!
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
//! // One queue for all shards of the bot, with `max_concurrency` from
//! // `GET /gateway/bot`: Discord limits how fast sessions start.
//! let identify = Arc::new(MemoryIdentifyQueue::new(Arc::clone(&clock), 1));
//! let session = SessionConfig::new(Token::from_env()?, ShardId::SINGLE, Intents::GUILDS);
//! let options = ShardOptions::new(session, "wss://gateway.discord.gg");
//!
//! let cancel = Cancellation::new();
//! let (sender, mut events) = mpsc::channel(256);
//! let shard = tokio::spawn(run(options, clock, identify, sender, cancel.clone()));
//!
//! while let Some(event) = events.recv().await {
//!     match event {
//!         // `seq` marks the event as handled when it is dropped, and a
//!         // stored session resumes after the last handled one: keep it
//!         // until the work is done. `charge` gives the frame's bytes back
//!         // to the shard's budget; keep it as long as the frame.
//!         ShardEvent::Dispatch { frame, charge, seq, .. } => {
//!             if let Payload::Event(event) = parse(frame) {
//!                 println!("{event:?}");
//!             }
//!             drop((charge, seq));
//!         }
//!         ShardEvent::Disconnected { code, will_reconnect } => {
//!             eprintln!("disconnected ({code:?}), reconnecting: {will_reconnect}");
//!         }
//!         _ => {}
//!     }
//! }
//! // The channel closes when the shard ends: after `cancel.cancel()`, or
//! // for a reason only the bot's owner can fix.
//! println!("the shard ended: {:?}", shard.await?);
//! # Ok(()) }
//! ```
#![doc(
    html_logo_url = "https://rda.rs/brand/mark.svg",
    html_favicon_url = "https://rda.rs/brand/favicon.svg"
)]
#![cfg_attr(docsrs, feature(doc_cfg))]

pub mod dispatch;
pub mod persist;
pub mod pipeline;
pub mod rest;
pub mod shard;
#[cfg(feature = "unstable-event-source")]
pub mod source;
#[cfg(test)]
mod test_logs;
pub mod waiter;

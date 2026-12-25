//! The event of the bot being added to a server.

use std::ops::Deref;
use std::sync::Arc;

use rda_gateway::dispatch::{Envelope, Payload};
use rda_model::gateway::{AvailableGuild, DispatchEvent, EventKind, GuildCreate};

use super::{Event, EventImpl};

/// The bot was added to a server: somebody invited it just now. The place
/// for a "thanks for adding me" message, default settings or a line in the
/// owner's log.
///
/// [`GuildCreate`](super::GuildCreate) comes for this too, but also for
/// **every** server at **every** start, and for each server that is back
/// after an outage. This event comes only for a new one. It holds the whole
/// server and derefs to it (`joined.name`, `joined.system_channel_id`).
/// When the bot is removed again, [`GuildDelete`](super::GuildDelete)
/// arrives with [`is_removed`](super::GuildDelete::is_removed) `true`.
///
/// It is sent only when RDA is sure, so it can be missed but is never sent
/// for a server that was only loaded. You do **not** get it for
///
/// - a server that added the bot while it was offline or while its session
///   was lost: at the next start Discord lists it like every other. To
///   catch these, compare the servers of
///   [`AllShardsReady`](super::AllShardsReady) with the ones you stored;
/// - an event that a restart repeats (see
///   [`EventCtx::is_replay`](super::EventCtx::is_replay)), even if its
///   handler did not finish before;
/// - with sessions saved over a restart (see `rda::persist`) and the cache
///   turned off, any server until Discord starts a new session: the
///   servers the bot is in are then not known;
/// - a worker behind the gateway proxy, which is not told which servers
///   were there before.
///
/// A server that adds the bot during an outage is reported once it is
/// available. Its handlers run before those of
/// [`GuildCreate`](super::GuildCreate) for the same server. Needs the
/// `GUILDS` intent, which a handler adds by itself.
///
/// # Examples
///
/// ```
/// use rda::prelude::*;
///
/// # fn build(builder: ClientBuilder) -> ClientBuilder {
/// builder.on(async |joined: GuildJoined, ctx: EventCtx| {
///     if let Some(channel) = joined.system_channel_id {
///         channel.send(&ctx, "Thanks for adding me! Try `/help`.").await?;
///     }
///     Ok(())
/// })
/// # }
/// ```
// discord: developers/events/gateway-events.mdx, "Guild Create" (scenario
// 3: the current user joins a new guild).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct GuildJoined {
    /// The server, with its channels, roles and the members Discord sent.
    pub guild: Arc<AvailableGuild>,
}

impl Deref for GuildJoined {
    type Target = AvailableGuild;

    fn deref(&self) -> &AvailableGuild {
        &self.guild
    }
}

impl Event for GuildJoined {
    const KINDS: &'static [EventKind] = &[EventKind::GuildCreate];

    fn from_dispatch(_: &DispatchEvent) -> Option<Self> {
        None
    }
}

impl EventImpl for GuildJoined {
    const DISPATCH: bool = false;

    fn from_envelope(envelope: &Envelope) -> Option<Self> {
        match &envelope.payload {
            Payload::Event(DispatchEvent::GuildCreate(guild)) if envelope.joined => {
                match &**guild {
                    GuildCreate::Available(guild) => Some(Self {
                        guild: Arc::new(AvailableGuild::clone(guild)),
                    }),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

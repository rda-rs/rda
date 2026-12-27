//! The event of the bot leaving a server.

use rda_gateway::dispatch::{Envelope, Lifecycle, Payload};
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::id::GuildId;

use super::{Event, EventImpl};

/// The bot is not in a server any more: it left, was removed, or the server
/// was deleted. The place to delete what is stored about the server.
///
/// [`GuildDelete`](super::GuildDelete) tells this too, but also comes when
/// Discord has an outage, and it is missed when the bot is removed while it
/// is offline. This event comes only for a server that is really left, and
/// for the ones left meanwhile it comes at the next start.
///
/// # Servers left while the bot was offline
///
/// To find them, the client keeps the IDs of its servers in its
/// [store](crate::store::Store) as long as a handler takes this event. So it
/// needs a store that outlives the process, not one in memory; without it
/// only the servers left while the bot runs are reported. The first run with
/// the handler only remembers the servers; those left before are not found.
///
/// Before it reports a server as left meanwhile, the client asks Discord
/// whether the bot is still in it. When that fails, it asks again at the
/// next start.
///
/// # Until every handler succeeded
///
/// With such a store, a server is forgotten only when every handler of this
/// event returned `Ok`. When one fails, panics or takes too long, or the
/// process ends before, all of them get the event again at the next start.
/// So a server can be reported more than once: deleting data twice does no
/// harm; keep other work as harmless.
///
/// A worker behind the gateway proxy gets it only for servers left while
/// the proxy runs. Needs the `GUILDS` intent, which a handler adds by
/// itself. The name and the other data of a server left while the bot runs
/// are in the `old` field of [`GuildDelete`](super::GuildDelete).
///
/// # Examples
///
/// ```
/// use rda::config::GuildConfigs;
/// use rda::prelude::*;
/// use rda::store::Store;
///
/// async fn clean_up(
///     left: GuildLeft,
///     configs: State<GuildConfigs>,
///     store: State<Store>,
/// ) -> Result {
///     configs.delete(&store, left.guild_id).await?;
///     Ok(())
/// }
///
/// # fn build(client: ClientBuilder) -> ClientBuilder {
/// client.on(clean_up)
/// # }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct GuildLeft {
    /// The server's ID.
    pub guild_id: GuildId,
}

impl Event for GuildLeft {
    const KINDS: &'static [EventKind] = &[EventKind::GuildDelete];

    fn from_dispatch(_: &DispatchEvent) -> Option<Self> {
        None
    }
}

impl EventImpl for GuildLeft {
    const DISPATCH: bool = false;
    const STORES_GUILDS: bool = true;

    fn from_envelope(envelope: &Envelope) -> Option<Self> {
        match &envelope.payload {
            // discord: developers/events/gateway-events.mdx, "Guild Delete":
            // `unavailable` is set for an outage and missing otherwise.
            Payload::Event(DispatchEvent::GuildDelete(guild))
                if guild.unavailable != Some(true) =>
            {
                Some(Self { guild_id: guild.id })
            }
            Payload::Lifecycle(Lifecycle::GuildLeft { guild_id, .. }) => Some(Self {
                guild_id: *guild_id,
            }),
            _ => None,
        }
    }
}

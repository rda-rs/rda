//! The settings a client takes from its builder as they are.

use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use rda_gateway::shard::command::BotPresence;
use rda_http::proxy::RestProxy;
use rda_http::transport::NetworkProxy;
use rda_store::identify::IdentifyQueue;

use super::leader::CommandSyncPolicy;
use super::rest_settings::RestSettings;
use super::{DevMode, SourceFactory, start_up};

/// What [`ClientBuilder`](super::ClientBuilder) has a method for and `build`
/// only passes on. A setting `build` works something out from, or that more
/// than one place can give, is a field of the builder instead.
pub(super) struct Settings {
    pub(super) event_handler_timeout: Duration,
    pub(super) interaction_timeout: Duration,
    pub(super) max_concurrent_handlers: NonZeroUsize,
    pub(super) max_concurrent_interactions: NonZeroUsize,
    pub(super) allow_mass_delete: bool,
    pub(super) clear_commands_if_none: bool,
    /// Which process syncs the commands.
    pub(super) command_sync: CommandSyncPolicy,
    /// What a dev guild sync does with the global commands.
    pub(super) dev_mode: DevMode,
    pub(super) strict_accessibility: bool,
    pub(super) message_nonces: bool,
    pub(super) health_address: Option<SocketAddr>,
    /// The presence every shard identifies with.
    pub(super) presence: Option<BotPresence>,
    /// Whether guilds with missing members are requested automatically.
    pub(super) chunk_guilds: bool,
    /// How long shutdown waits for running handlers, when it was set.
    pub(super) shutdown_grace: Option<Duration>,
    /// Whether and how sessions are saved for the next process.
    #[cfg(feature = "persist")]
    pub(super) persistence: Option<crate::persist::Persistence>,
    /// The voice backend the bot's voice events go to.
    pub(super) voice: Option<Arc<dyn crate::voice::VoiceConnector>>,
    /// The shard number of large bot sharding the total must be a
    /// multiple of.
    pub(super) shard_multiple: Option<u32>,
    /// Whether close code 4011 starts a new generation of shards.
    pub(super) auto_reshard: bool,
    /// Whether a mass identify may use the session start reserve.
    pub(super) allow_mass_identify: bool,
    /// The session start reserve, when set instead of the default.
    pub(super) session_start_reserve: Option<u32>,
    /// How long a start repeats requests Discord does not answer.
    pub(super) start_retry_limit: Duration,
    /// Makes the identify queue, set in code (wins over the store's).
    pub(super) identify_queue: Option<Arc<dyn IdentifyQueue>>,
    /// Where a worker takes its events from, instead of shards.
    pub(super) source: Option<SourceFactory>,
    /// The interaction claims of a worker on the Redis broker.
    #[cfg(feature = "redis-broker")]
    pub(super) claim_link: Option<crate::broker::ClaimLink>,
    /// Records the gateway dispatches and REST exchanges.
    #[cfg(feature = "record")]
    pub(super) recorder: Option<crate::record::Recorder>,
    /// The REST proxy the client's own REST client sends through.
    pub(super) rest_proxy: Option<RestProxy>,
    pub(super) rest: RestSettings,
    /// The machine's way to the internet, when set in code.
    pub(super) network_proxy: Option<NetworkProxy>,
    /// Whether suspect guilds are fetched again over REST.
    #[cfg(feature = "cache")]
    pub(super) cache_refresh: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            event_handler_timeout: crate::executor::DEFAULT_HANDLER_TIMEOUT,
            interaction_timeout: crate::interaction::worker::DEFAULT_INTERACTION_TIMEOUT,
            max_concurrent_handlers: crate::executor::DEFAULT_MAX_CONCURRENT_HANDLERS,
            max_concurrent_interactions:
                crate::interaction::worker::DEFAULT_MAX_CONCURRENT_INTERACTIONS,
            allow_mass_delete: false,
            clear_commands_if_none: false,
            command_sync: CommandSyncPolicy::every_start(),
            dev_mode: DevMode::GuildOnly,
            strict_accessibility: false,
            message_nonces: true,
            health_address: None,
            presence: None,
            chunk_guilds: false,
            shutdown_grace: None,
            #[cfg(feature = "persist")]
            persistence: None,
            voice: None,
            shard_multiple: None,
            auto_reshard: true,
            allow_mass_identify: false,
            session_start_reserve: None,
            start_retry_limit: start_up::DEFAULT_START_RETRY_LIMIT,
            identify_queue: None,
            source: None,
            #[cfg(feature = "redis-broker")]
            claim_link: None,
            #[cfg(feature = "record")]
            recorder: None,
            rest_proxy: None,
            rest: RestSettings::default(),
            network_proxy: None,
            #[cfg(feature = "cache")]
            cache_refresh: true,
        }
    }
}

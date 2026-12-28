//! From the builder to the bot, with the checks before the start.

use std::future::Future;
use std::sync::Arc;

use rda_http::dry_run::DryRun;
use rda_model::gateway::Intents;
use rda_model::id::GuildId;
use rda_rt::tokio::{Cancellation, TaskTracker};
use tokio::sync::mpsc;

use super::{
    Client, ClientBuilder, Inner, intent_sources, metrics, mode_from_env, presence,
    shard_multiple_problem,
};
use crate::error::Result;
use crate::event::{Dispatcher, Handlers};
use crate::health::HealthMonitor;
use crate::interaction::mention::CommandIds;
use crate::interaction::router::Router;
use crate::setup::{
    BuildError, check_commands, check_guild_commands, check_prefixes, check_view_prefixes,
};
use crate::skew::ClockSkewTracker;

impl ClientBuilder {
    /// Checks the whole setup and builds the client.
    ///
    /// # Errors
    ///
    /// A [`BuildError`] listing every problem found:
    ///
    /// - Commands: a definition Discord would reject, two of the same kind
    ///   with the same name, or more than Discord allows. For the prefix
    ///   form also a name or alias used twice, or one with a space in it.
    ///   A missing Message Content intent is only a warning in the log,
    ///   because direct messages and mentions work without it.
    /// - Components and modals: two templates where one prefix starts the
    ///   other, so one would take the other's clicks, or a prefix starting
    ///   with `v:`, which the in-memory [Views](crate::interaction::view)
    ///   keep for themselves. Persistent Views and flows need what their
    ///   docs name, such as a store and a signing secret.
    /// - [Plugins](Self::plugin): one whose setup failed, one added twice,
    ///   or a missing dependency.
    /// - [Job functions](Self::jobs) or saved sessions without a store.
    /// - Sharding: a [`shard_multiple`](Self::shard_multiple) of 0 or one
    ///   that does not divide the shard count, or a shard range together
    ///   with an event source.
    /// - Mode: a `RDA_MODE` that is no mode, or `live` together with
    ///   [`dry_run`](Self::dry_run).
    /// - [`chunk_guilds`](Self::chunk_guilds) without the `GUILD_MEMBERS`
    ///   intent.
    #[cfg_attr(not(feature = "i18n"), allow(unused_mut))]
    pub fn build(mut self) -> Result<Client, BuildError> {
        let mut problems = Vec::new();
        // Without a declared type a handler gets an empty one, not an error.
        if !self
            .setup
            .router
            .states()
            .contains(std::any::TypeId::of::<crate::config::GuildConfigs>())
        {
            self.setup.add_state(crate::config::GuildConfigs::new());
        }
        self.setup.router.apply_extensions(&mut problems);
        #[cfg(feature = "i18n")]
        {
            // The bot's own texts win over those of its plugins.
            let mut sets = std::mem::take(&mut self.setup.registered.locales);
            if let Some(own) = self.locales.take() {
                sets.insert(0, Arc::new(own));
            }
            if let Some(locales) = crate::i18n::Locales::joined(sets) {
                self.setup.router.map_specs(|spec| locales.localize(spec));
                self.setup.router = self.setup.router.state(locales);
            }
        }
        problems.append(&mut self.setup.registered.problems);
        self.setup.bind_jobs(&mut problems);
        check_commands(&self.setup.router, &mut problems);
        check_guild_commands(&self.setup.router, &mut problems);
        self.setup.bind_tasks();
        self.setup.bind_expiry();
        check_prefixes("component", &self.setup.components, &mut problems);
        check_prefixes("modal", &self.setup.modals, &mut problems);
        check_view_prefixes(&self.setup.router, &mut problems);
        #[cfg(any(feature = "gateway", feature = "flows"))]
        self.add_views_signer(&mut problems);
        #[cfg(feature = "gateway")]
        crate::interaction::persistent::check(
            &self.setup.router,
            &self.setup.components,
            &mut problems,
        );
        #[cfg(feature = "flows")]
        crate::flow::check(
            &self.setup.router.states(),
            &self.setup.components,
            &mut problems,
        );
        crate::plugin::check(
            &self.setup.plugins,
            &crate::plugin::Given {
                states: self.setup.router.states(),
                #[cfg(feature = "cache")]
                cache: self.cache.clone(),
            },
            &mut problems,
        );
        self.setup.registered.log_notes();
        let shards = self
            .shards
            .or_else(|| self.config.as_ref().and_then(crate::config::Config::shards));
        match (self.shard_multiple, shards) {
            (Some(0), _) => problems.push(
                "`shard_multiple` is 0; set the shard number Discord assigned the bot for large \
                 bot sharding, or leave it out"
                    .to_owned(),
            ),
            (Some(multiple), Some(range)) if range.total() % multiple != 0 => {
                problems.push(shard_multiple_problem(range.total(), multiple));
            }
            _ => {}
        }
        if self.source.is_some() && shards.is_some() {
            problems.push(
                "a client with an event `source` runs no shards; remove the shard range (from \
                 `shards(..)` or the configuration)"
                    .to_owned(),
            );
        }
        let configured_mode = match &self.config {
            Some(config) => Ok(config.mode()),
            None => mode_from_env(),
        };
        let dry_run = match (self.dry_run, configured_mode) {
            (_, Err(problem)) => {
                problems.push(problem);
                None
            }
            (Some(_), Ok(Some(crate::config::Mode::Live))) => {
                problems.push(
                    "the code asks for a dry run (`dry_run(..)`) but the configuration sets \
                     `mode` (or `RDA_MODE`) to `live`; remove one of them so the mode is \
                     unambiguous"
                        .to_owned(),
                );
                None
            }
            (Some(dry_run), _) => Some(dry_run),
            (None, Ok(Some(crate::config::Mode::DryRun))) => Some(DryRun::new()),
            (None, Ok(_)) => None,
        };
        #[cfg(feature = "persist")]
        if self.persistence.is_some()
            && self
                .setup
                .router
                .states()
                .get::<crate::store::Store>()
                .is_err()
        {
            problems.push(
                "`persist_sessions` needs a store to save the sessions in; add one with \
                 `store(..)`, for example on a `LocalStore` file"
                    .to_owned(),
            );
        }
        #[cfg(feature = "gateway")]
        if let Ok(store) = self.setup.router.states().get::<crate::store::Store>() {
            store.note_toggleable(self.setup.router.toggleable_plugins());
            #[cfg(not(target_arch = "wasm32"))]
            if self.real_clock.is_none() {
                store.follow(&self.setup.clock);
            }
        }
        self.setup.router = crate::plugin::provide_toggles(self.setup.router);
        self.setup.events.settle(&self.setup.router);
        let command_ids = CommandIds::default();
        let shard_handles = Arc::new(std::sync::Mutex::new(Vec::new()));
        let presences = presence::Presences::new(Arc::clone(&shard_handles));
        let router = self
            .setup
            .router
            .state(crate::event::EventWaiters::new(Arc::clone(
                &self.setup.clock,
            )))
            .state(command_ids.clone())
            .state(crate::shards::Shards::new(Arc::clone(&shard_handles)))
            .state(presences.clone())
            .state(crate::interaction::persistent::OwnApplication::default())
            .state(self.owners.clone());
        let clock = router.clock();
        let router = match router.states().get::<crate::event::EventWaiters>() {
            Ok(waiters) => router.state(crate::members::MemberSource {
                requests: crate::members::MemberRequests::default(),
                waiters: waiters.0,
                shards: Arc::clone(&shard_handles),
                intents: std::sync::OnceLock::new(),
                clock,
            }),
            Err(_) => router,
        };
        // Task and job contexts get only the shared values; this lets
        // them run the outgoing middleware like the handler contexts.
        let outgoing = router.middleware_chain::<crate::middleware::point::Outgoing>();
        let router = router.state(crate::middleware::OutgoingMiddleware(outgoing));
        let config = self.config.take().map(crate::config::LiveConfig::new);
        let router = match &config {
            Some(config) => router.state(config.watch()),
            None => router,
        };
        // The builder never reads the environment for the dev guild:
        // `Client::from_env` and the configuration have already done so.
        let dev_guild = self.dev_guild.or_else(|| {
            config
                .as_ref()
                .and_then(|config| config.current().dev_guild())
        });
        for method in &self.replaced {
            tracing::warn!(
                "`{method}` was set more than once; the client has one such handler, and only the \
                 last one runs"
            );
        }
        if let Some(guild) = dev_guild.filter(|_| cfg!(debug_assertions)) {
            router.add_dev_guild(guild);
        }
        let wants_messages = self
            .setup
            .events
            .handles(rda_model::gateway::EventKind::MessageCreate);
        #[cfg(feature = "cache")]
        let cache_intents = cache_intents(
            self.cache.as_ref(),
            self.intents | self.setup.listened | self.setup.events.intents(),
        );
        #[cfg(not(feature = "cache"))]
        let cache_intents = Intents::empty();
        #[cfg(feature = "cache")]
        for note in old_value_notes(&self.setup.events, self.cache.as_ref()) {
            tracing::info!("{note}");
        }
        #[cfg(feature = "cache")]
        if let Some(warning) = own_member_warning(self.cache.as_ref()) {
            tracing::warn!("{warning}");
        }
        #[cfg(feature = "cache")]
        let cache = self
            .cache
            .map(|policy| Arc::new(rda_cache::Cache::with_policy(policy)));
        #[cfg(feature = "cache")]
        let router = match &cache {
            Some(cache) => router.state(Arc::clone(cache)),
            None => router,
        };
        #[cfg(feature = "cache")]
        let router = match &cache {
            Some(cache) if self.preflight => {
                router.state(crate::helpers::preflight::Preflighter::new(
                    Arc::clone(cache),
                    Arc::clone(&self.setup.clock),
                ))
            }
            _ => router,
        };
        add_prefix_dispatch(
            &mut self.setup.events,
            self.prefix.take(),
            self.intents | self.setup.listened,
            &router,
            &mut problems,
        );
        // Every plugin has added its values by now, and the client its own.
        for warning in router
            .missing_states()
            .into_iter()
            .chain(self.setup.events.missing_states(&router.states()))
        {
            tracing::warn!("{warning}");
        }
        let wanted =
            self.intents | self.setup.listened | self.setup.events.intents() | cache_intents;
        let intents = wanted - self.left_out;
        if let Some(warning) = hidden_text_warning(wants_messages, intents) {
            tracing::warn!("{warning}");
        }
        let mut intent_sources = intent_sources::IntentSources::default();
        intent_sources.add(self.intents, "`intents(..)`");
        intent_sources.extend(&self.setup.listened_by);
        intent_sources.extend(self.setup.events.intent_sources());
        if self.chunk_guilds && !intents.contains(Intents::GUILD_MEMBERS) {
            problems.push(
                "`chunk_guilds` requests every guild's full member list, which needs the \
                 privileged GUILD_MEMBERS intent; add it with `intents(..)` (and enable it in \
                 the Developer Portal) or turn `chunk_guilds` off"
                    .to_owned(),
            );
        }
        if !problems.is_empty() {
            return Err(BuildError::new(problems));
        }
        if let Ok(waiters) = router.states().get::<crate::event::EventWaiters>() {
            waiters.set_intents(intents);
        }
        #[cfg(feature = "cache")]
        if let Ok(preflighter) = router
            .states()
            .get::<crate::helpers::preflight::Preflighter>()
        {
            preflighter.set_member_updates(intents.contains(Intents::GUILD_MEMBERS));
        }
        if let Ok(members) = router.states().get::<crate::members::MemberSource>() {
            let _ = members.intents.set(intents);
        }
        let health = Arc::new(HealthMonitor::new(Arc::clone(&self.setup.clock)));
        if let Ok(shards) = router.states().get::<crate::shards::Shards>() {
            shards.watch(&health);
        }
        let clock_skew = ClockSkewTracker::new(Arc::clone(&self.setup.clock));
        Ok(Client {
            inner: Arc::new(Inner {
                token: self.token,
                clock: self.setup.clock,
                real_clock: self.real_clock,
                watching: std::sync::atomic::AtomicBool::new(false),
                commands: router.specs().to_vec(),
                events: Arc::new(Dispatcher::new(
                    self.setup.events.clone(),
                    router.states(),
                    self.include_own_messages,
                    router.middleware_chain(),
                    router.middleware_chain(),
                )),
                router: Arc::new(router),
                event_handler_timeout: self.event_handler_timeout,
                interaction_timeout: self.interaction_timeout,
                max_concurrent_handlers: self.max_concurrent_handlers,
                max_concurrent_interactions: self.max_concurrent_interactions,
                on_stopped: self.setup.on_stopped,
                intents,
                intent_sources,
                dev_guild,
                shard_range: shards,
                shard_multiple: self.shard_multiple,
                auto_reshard: self.auto_reshard,
                allow_mass_identify: self.allow_mass_identify,
                session_start_reserve: self.session_start_reserve,
                start_retry_limit: self.start_retry_limit,
                identify_queue: self.identify_queue,
                source: self.source,
                #[cfg(feature = "redis-broker")]
                claim_link: self.claim_link,
                #[cfg(feature = "record")]
                recorder: self.recorder,
                dry_run,
                rest_proxy: self.rest_proxy,
                rest: self.rest,
                network_proxy: self.network_proxy,
                config,
                allow_mass_delete: self.allow_mass_delete,
                clear_commands_if_none: self.clear_commands_if_none,
                command_sync: self.command_sync,
                dev_mode: self.dev_mode,
                strict_accessibility: self.strict_accessibility,
                message_nonces: self.message_nonces,
                health,
                health_address: self.health_address,
                metrics: metrics::ClientMetrics::new(
                    self.metrics_public,
                    self.metrics_sink.or_else(crate::observe::telemetry_sink),
                ),
                owners: self.owners,
                capabilities: std::sync::Mutex::new(None),
                clock_skew,
                parse_pool: std::sync::Mutex::new(None),
                lost_guild_creates: Arc::default(),
                command_ids,
                shards: shard_handles,
                watch: std::sync::OnceLock::new(),
                presence: self.presence,
                presences,
                chunk_guilds: self.chunk_guilds,
                shutdown_grace: self.shutdown_grace,
                shutdown: Cancellation::new(),
                reloads: tokio::sync::watch::Sender::new(0),
                #[cfg(feature = "persist")]
                persistence: self.persistence,
                voice: self.voice,
                #[cfg(feature = "cache")]
                cache,
                #[cfg(feature = "cache")]
                cache_refresh: self.cache_refresh,
            }),
        })
    }

    /// Makes the signer of [`views_secret_from_env`](Self::views_secret_from_env)
    /// with the final clock, or records why it cannot.
    #[cfg(any(feature = "gateway", feature = "flows"))]
    pub(super) fn add_views_signer(&mut self, problems: &mut Vec<String>) {
        let secret = self.views_secret.take();
        match super::views_signer(secret, &self.setup.router, &self.setup.clock) {
            Ok(None) => {}
            Ok(Some(signer)) => self.setup.add_state(signer),
            Err(problem) => problems.push(problem),
        }
    }
}

/// Starts the automatic member requests of
/// [`ClientBuilder::chunk_guilds`]: returns `inner_dispatch` behind the
/// observer that feeds them, and the sender for what the observer does not
/// see.
pub(super) fn start_chunking(
    inner: &Arc<Inner>,
    inner_dispatch: Arc<dyn rda_gateway::dispatch::Dispatch>,
    tracker: &TaskTracker,
    cancel: &Cancellation,
) -> (
    Arc<dyn rda_gateway::dispatch::Dispatch>,
    mpsc::UnboundedSender<(u32, crate::members::auto::Notice)>,
) {
    use crate::members::auto;

    let (notices, received) = mpsc::unbounded_channel();
    let client = Arc::downgrade(inner);
    let fetch: auto::Fetch = Arc::new(move |guild| {
        let client = client.clone();
        Box::pin(async move {
            let Some(inner) = client.upgrade() else {
                return auto::Attempt::Skip;
            };
            let presences = inner.intents.contains(Intents::GUILD_PRESENCES);
            let request = crate::members::MemberRequest::all(guild).presences_if(presences);
            auto::Attempt::of(Client { inner }.request_members(request).await)
        })
    });
    let client = Arc::downgrade(inner);
    let restored: auto::Restored = Arc::new(move |shard| {
        client
            .upgrade()
            .map(|inner| lacking_members(&inner, shard))
            .unwrap_or_default()
    });
    let spawner = tracker.clone();
    let stop = cancel.clone();
    let clock = Arc::clone(&inner.clock);
    let _ = tracker.spawn(async move {
        let workers = spawner.clone();
        let spawn = move |worker: std::pin::Pin<Box<dyn Future<Output = ()> + Send>>| {
            let _ = workers.spawn(worker);
        };
        auto::coordinate(received, fetch, restored, clock, spawn, stop.cancelled()).await;
    });
    let observed = Arc::new(auto::Observed {
        notices: notices.clone(),
        inner: inner_dispatch,
    });
    (observed, notices)
}

/// Whether the cache holds fewer members of `guild` than the guild has;
/// `None` when it cannot tell, because there is no cache or its policy
/// leaves members out.
#[cfg(not(feature = "cache"))]
pub(super) fn lacks_members(_: &Inner, _: GuildId) -> Option<bool> {
    None
}

/// Whether the cache holds fewer members of `guild` than the guild has;
/// `None` when it cannot tell, because there is no cache or its policy
/// leaves members out.
#[cfg(feature = "cache")]
pub(super) fn lacks_members(inner: &Inner, guild: GuildId) -> Option<bool> {
    let cache = inner
        .cache
        .as_ref()
        .filter(|cache| cache.policy().members.keeps_everyone())?;
    let guild = cache.guild(guild)?;
    let cached = u64::try_from(guild.members().len()).unwrap_or(u64::MAX);
    guild.member_count().map(|count| cached < count)
}

/// The guilds of `shard` whose cached members are fewer than the guild has.
/// Without a cache nothing is known to be missing.
#[cfg(not(feature = "cache"))]
fn lacking_members(_: &Inner, _: u32) -> Vec<GuildId> {
    Vec::new()
}

/// The guilds of `shard` whose cached members are fewer than the guild has,
/// if the cache keeps every member.
#[cfg(feature = "cache")]
fn lacking_members(inner: &Inner, shard: u32) -> Vec<GuildId> {
    use rda_cache::GuildCacheState;

    // Fewer members say nothing when the policy leaves some out.
    let Some(cache) = inner
        .cache
        .as_ref()
        .filter(|cache| cache.policy().members.keeps_everyone())
    else {
        return Vec::new();
    };
    let shards = inner.shards.lock().map_or_else(
        |poisoned| poisoned.into_inner().len(),
        |shards| shards.len(),
    );
    let Some(total) = u32::try_from(shards)
        .ok()
        .and_then(std::num::NonZeroU32::new)
    else {
        return Vec::new();
    };
    let mut guilds = cache.guilds_in_state(GuildCacheState::Ready);
    guilds.extend(cache.guilds_in_state(GuildCacheState::Partial));
    guilds.retain(|id| id.shard_id(total) == shard && lacks_members(inner, *id) == Some(true));
    guilds
}

/// The intents the cache `policy` needs that the client adds: all but the
/// privileged ones, which must be asked for explicitly. Warns about each
/// privileged one the policy needs that `requested` lacks.
#[cfg(feature = "cache")]
fn cache_intents(policy: Option<&rda_cache::CachePolicy>, requested: Intents) -> Intents {
    let Some(policy) = policy else {
        return Intents::empty();
    };
    let required = policy.required_intents();
    let missing = required & Intents::PRIVILEGED & !requested;
    for (name, intent) in missing.iter_names() {
        if let Some(gap) = privileged_cache_gap(intent) {
            tracing::warn!(
                intent = name,
                "the cache policy keeps data that needs the privileged intent {name}, which \
                 the client does not ask for, so that data is incomplete: {gap}; add it with \
                 `intents(..)` (and enable it in the Developer Portal) or turn the resources off \
                 in the cache policy"
            );
        }
    }
    required - Intents::PRIVILEGED
}

/// A note for each kind of event that has a handler but whose `old` value
/// the cache `policy` never keeps, so it is always `None`: a handler that
/// compares old and new would silently see no change. Logged at INFO, since
/// most such handlers never read `old`. With the cache turned off there is
/// no note: that choice was explicit.
#[cfg(feature = "cache")]
pub(super) fn old_value_notes(
    events: &Handlers,
    policy: Option<&rda_cache::CachePolicy>,
) -> Vec<String> {
    use rda_model::gateway::EventKind;

    let Some(policy) = policy else {
        return Vec::new();
    };
    // Per cache resource: the events whose old value it holds, whether
    // the policy leaves it out, and how to turn it on.
    type Gap<'a> = (&'a [(&'a str, EventKind)], bool, &'a str);
    let gaps: [Gap<'_>; 3] = [
        (
            &[
                ("MessageUpdate", EventKind::MessageUpdate),
                ("MessageDelete", EventKind::MessageDelete),
                ("MessageDeleteBulk", EventKind::MessageDeleteBulk),
                ("ReactionRemove", EventKind::MessageReactionRemove),
                ("ReactionRemoveAll", EventKind::MessageReactionRemoveAll),
                ("ReactionRemoveEmoji", EventKind::MessageReactionRemoveEmoji),
            ],
            policy.messages.is_none(),
            "the message cache is off; turn it on with `CachePolicy::messages(..)`, for example \
             `CachePolicy::default().messages(Lru(1000))`",
        ),
        (
            &[
                ("GuildMemberUpdate", EventKind::GuildMemberUpdate),
                ("GuildMemberRemove", EventKind::GuildMemberRemove),
                ("GuildBanAdd", EventKind::GuildBanAdd),
            ],
            !policy.members.keeps_other_members(),
            "the member policy keeps only the bot's own membership; keep more members with \
             `CachePolicy::members(..)`, for example `MemberPolicy::all()`",
        ),
        (
            &[("VoiceStateUpdate", EventKind::VoiceStateUpdate)],
            !policy.voice_states,
            "voice states are not cached (only the bot's own); turn them on with \
             `CachePolicy::voice_states(true)`",
        ),
    ];
    let mut notes = Vec::new();
    for (kinds, missing, fix) in gaps {
        let handled = kinds.iter().filter(|(_, kind)| events.handles(*kind));
        let handled: Vec<_> = handled.map(|(name, _)| format!("`{name}`")).collect();
        if missing && !handled.is_empty() {
            notes.push(format!(
                "`old` is always None in the handlers of {}: {fix}",
                handled.join(", ")
            ));
        }
    }
    notes
}

/// A warning for a cache `policy` that keeps some members but not the
/// bot's own, on which every permission check of the cache rests: an easy
/// mistake, as `CachePolicy::members` replaces the default policy. A policy
/// that keeps no members at all was chosen on purpose.
#[cfg(feature = "cache")]
pub(super) fn own_member_warning(policy: Option<&rda_cache::CachePolicy>) -> Option<&'static str> {
    let members = &policy?.members;
    (members.keeps_other_members() && !members.keeps_own_member()).then_some(
        "the member policy of the cache does not keep the bot's own membership, so permission \
         checks (`bannable`, preflight checks, `current_permissions_in`) cannot answer; add it \
         with `MemberPolicy::own().or(..)`",
    )
}

/// What the cache misses without the privileged `intent`: which of its
/// data still arrives and which does not.
// discord: developers/events/gateway.mdx ("List of Intents", "Caveats") and
// developers/events/gateway-events.mdx (Guild Create, Thread Members Update):
// without GUILD_MEMBERS only the bot's own thread membership changes are
// sent; without GUILD_PRESENCES, GUILD_CREATE carries only the bot and
// members in voice channels.
#[cfg(feature = "cache")]
pub(super) fn privileged_cache_gap(intent: Intents) -> Option<&'static str> {
    if intent == Intents::GUILD_MEMBERS {
        Some(
            "no member add, update or remove events arrive, so the cached members are only the \
             bot and those other events carry (such as members in voice channels), and thread \
             member lists only track the bot's own membership",
        )
    } else if intent == Intents::GUILD_PRESENCES {
        Some(
            "no presence updates arrive, and a guild becoming available carries the presences \
             of the bot and of members in voice channels only, so the cached presences cover \
             those few and go stale",
        )
    } else {
        None
    }
}

/// A warning for a bot with a `MessageCreate` handler that gets the
/// messages of servers without their text: a common reason why "nothing
/// happens". A bot that reads only direct messages, for which Discord always
/// sends the text, gets none.
// discord: developers/events/gateway.mdx, "Message Content Intent".
pub(super) fn hidden_text_warning(wants_messages: bool, intents: Intents) -> Option<&'static str> {
    (wants_messages
        && intents.contains(Intents::GUILD_MESSAGES)
        && !intents.contains(Intents::MESSAGE_CONTENT))
    .then_some(
        "a `MessageCreate` handler is registered, but the MESSAGE_CONTENT intent is off: \
         `content`, embeds, attachments and components are empty for messages in servers that \
         do not mention the bot; if you read them, add \
         `.intents(Intents::MESSAGE_CONTENT)` and turn the intent on in the Developer Portal",
    )
}

/// Routes messages to the prefix commands of `router`, if it has any: a
/// `MESSAGE_CREATE` handler, a `READY` handler for the bot's and the
/// application's IDs (for mentions, to skip its own messages and to read
/// command permission overwrites), and an
/// `APPLICATION_COMMAND_PERMISSIONS_UPDATE` handler that drops stale
/// overwrites. What is wrong with the setup is added to `problems`.
fn add_prefix_dispatch(
    events: &mut Handlers,
    config: Option<crate::interaction::prefix::PrefixConfig>,
    intents: Intents,
    router: &Router,
    problems: &mut Vec<String>,
) {
    if router.prefix_routes().is_empty() {
        return;
    }
    let config = config.unwrap_or_default();
    let known = problems.len();
    let dispatch = crate::interaction::prefix::PrefixDispatch::new(config, router, problems);
    if problems.len() > known {
        return;
    }
    if dispatch.uses_prefixes() && !intents.contains(Intents::MESSAGE_CONTENT) {
        // discord: developers/events/gateway.mdx, "Message Content
        // Intent": without it, message text is empty except in DMs,
        // in messages that mention the app and in its own messages.
        tracing::warn!(
            "prefix commands have prefixes, but the MESSAGE_CONTENT intent is off: Discord \
                 hides the text of most messages, so only DMs and mentions of the bot will \
                 invoke them; add `Intents::MESSAGE_CONTENT` (privileged) or use slash commands"
        );
    }
    let dispatch = Arc::new(dispatch);
    let on_ready = Arc::clone(&dispatch);
    events.add(move |ready: crate::event::Ready| {
        on_ready.ready(&ready);
        async { Ok(()) }
    });
    let on_change = Arc::clone(&dispatch);
    events.add(
        move |change: crate::event::ApplicationCommandPermissionsUpdate| {
            on_change.overwrites_changed(change.guild_id);
            async { Ok(()) }
        },
    );
    if dispatch.tracks_edits() {
        let on_edit = Arc::clone(&dispatch);
        events.add(
            move |update: crate::event::MessageUpdate, ctx: crate::event::EventCtx| {
                on_edit.edited(update, &ctx)
            },
        );
        let on_delete = Arc::clone(&dispatch);
        events.add(
            move |delete: crate::event::MessageDelete, ctx: crate::event::EventCtx| {
                on_delete.deleted(&[delete.id], &ctx)
            },
        );
        let on_bulk_delete = Arc::clone(&dispatch);
        events.add(
            move |delete: crate::event::MessageDeleteBulk, ctx: crate::event::EventCtx| {
                on_bulk_delete.deleted(&delete.ids, &ctx)
            },
        );
    }
    events.add(
        move |message: crate::event::MessageCreate, ctx: crate::event::EventCtx| {
            dispatch.handle(message, &ctx)
        },
    );
}

/// The warning about tasks that need a store in a bot without one: they
/// would never run.
pub(crate) fn task_store_warning(tasks: &crate::tasks::Tasks, has_store: bool) -> Option<String> {
    let names = tasks.needing_a_store();
    if has_store || names.is_empty() {
        return None;
    }
    Some(format!(
        "the tasks `{}` run once for all processes of the bot, which needs a store to agree on; \
         the bot has none, so they never run. Add one with `store(..)`, for example \
         `Store::redis(..)`",
        names.join("`, `")
    ))
}

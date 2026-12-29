//! One run of a client: what it reads and starts before its shards, the
//! wait while they run, and the shutdown.

#[cfg(not(feature = "persist"))]
#[path = "serve/no_sessions.rs"]
mod sessions;
#[cfg(feature = "persist")]
mod sessions;
mod shards;

use std::future::Future;
use std::ops::ControlFlow;
use std::sync::Arc;

use rda_base::metrics::MetricsSink as _;
use rda_gateway::dispatch::{Envelope, Lifecycle, Payload};
use rda_gateway::persist::coordination::Coordinator;
use rda_gateway::shard::close::FatalReason;
use rda_gateway::shard::identify::SessionStartGate;
use rda_gateway::shard::interaction;
use rda_http::client::Http;
use rda_model::gateway::Intents;
use rda_rt::tokio::TaskTracker;
use rda_store::identify::MemoryIdentifyQueue;
use tokio::sync::mpsc;

use self::sessions::Sessions;
use self::shards::{Ending, Shards};
use super::reshard::{Exit, Launcher};
#[cfg(rda_worker)]
use super::worker;
use super::{
    Client, INTERACTION_SLOTS, MissingIntents, ShardStopped, gateway_rest, guild_sync,
    intent_sources, job_workers, leader, metrics, run_stopped, shard_multiple_problem,
    shutdown_allowance, start_chunking, start_up, sync_guild,
};
use crate::error::{Error, Result};
use crate::event::ClientSignal;
use crate::executor::{Executor, ExecutorConfig};
use crate::interaction::worker::{InteractionWorker, WorkerConfig};

impl Client {
    /// The body of [`serve`](Self::serve): startup, the shards, shutdown.
    pub(super) async fn serve_shards(
        &self,
        http: Http,
        tracker: TaskTracker,
        signal: impl Future<Output = ()>,
    ) -> Result {
        let inner = &self.inner;
        let mut signal = std::pin::pin!(signal);
        let start = start_up::StartUp::new(&*inner.clock, inner.settings.start_retry_limit);
        // Every request of the start can wait long (for a rate limit, for
        // Discord to come back), so a stop ends it. Nothing runs yet.
        // The parts of the start are boxed, so that they do not count in the
        // future of the whole run.
        let read = Box::pin(start.repeat(
            "reading the application",
            rda_http::error::HttpError::retry_class,
            || crate::capabilities::capabilities(&http),
        ));
        let Some(capabilities) = self.unless_stopped(signal.as_mut(), read).await else {
            return Ok(());
        };
        let capabilities =
            capabilities.map_err(|error| Error::from(error).context("reading the application"))?;
        *inner
            .capabilities
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(capabilities.clone());
        inner.owners.fill(capabilities.owners.clone());
        if let Ok(own) = inner
            .router
            .states()
            .get::<crate::interaction::persistent::OwnApplication>()
        {
            own.fill(capabilities.application_id);
        }
        let missing = capabilities.missing_intents(inner.intents);
        if !missing.is_empty() {
            // The gateway would close with 4014; stop before identifying.
            return Err(Error::from(MissingIntents(
                inner.intent_sources.describe(missing),
            )));
        }
        tracing::info!(
            "{}",
            intent_sources::start_up_line(inner.intents, &inner.intent_sources)
        );
        for warning in capabilities.warnings(inner.intents) {
            tracing::warn!("{warning}");
        }
        // A dry run registers nothing, so it must not look like the leader
        // of its version to the other processes.
        let leadership = leader::Leadership::new(
            &inner.settings.command_sync,
            capabilities.application_id,
            sync_guild(inner),
            &self.synced_commands(),
        )
        .filter(|_| inner.dry_run.is_none());
        let sync = Box::pin(self.sync_commands(
            &start,
            &http,
            capabilities.application_id,
            leadership.as_ref(),
        ));
        match self.unless_stopped(signal.as_mut(), sync).await {
            Some(synced) => synced?,
            None => {
                if let Some(leadership) = &leadership {
                    leadership.give_up().await;
                }
                return Ok(());
            }
        }
        let application = capabilities.application_id;
        let of_guilds = Box::pin(guild_sync::run(self, signal.as_mut(), &http, application));
        if of_guilds.await.is_none() {
            return Ok(());
        }
        let cancel = inner.shutdown.child();
        // A worker runs no shards: the range is unused.
        let source = inner.settings.source.as_ref();
        let (range, max_concurrency, gateway_url, starts) = match &source {
            Some(_) => (
                crate::config::ShardRange::full(1).expect("one shard"),
                1,
                String::new(),
                None,
            ),
            None => {
                let plan = start.repeat("planning the shards", Error::retry_class, || {
                    self.shard_plan(&http)
                });
                let plan = Box::pin(plan);
                let Some(plan) = self.unless_stopped(signal.as_mut(), plan).await else {
                    return Ok(());
                };
                let (range, total, max_concurrency, gateway_url, limit) = plan?;
                let mut starts = SessionStartGate::new(&limit, Arc::clone(&inner.clock), total)
                    .rest(Arc::new(gateway_rest::ClientRest(http.clone())))
                    .metrics(inner.metrics.registry.clone());
                if inner.settings.sharding.allow_mass_identify {
                    starts = starts.allow_mass_identify();
                }
                if let Some(reserve) = inner.settings.sharding.session_start_reserve {
                    starts = starts.fixed_reserve(reserve);
                }
                // A store the bot's processes share (Redis, Postgres) holds
                // one session start count for all of them.
                if let Some(store) = inner
                    .router
                    .states()
                    .get::<crate::store::Store>()
                    .ok()
                    .filter(|store| store.is_shared())
                {
                    starts = starts.ledger(rda_store::identify::SessionStartLedger::new(
                        Arc::clone(store.kv()),
                    ));
                    // Discord's answer just read counts every process's
                    // starts so far.
                    starts.publish(&limit).await;
                }
                (range, max_concurrency, gateway_url, Some(Arc::new(starts)))
            }
        };
        // Shards split across processes that share a store reshard
        // together: the generation the processes run now decides this
        // process's shards.
        let mut coordinator = self.coordinator(range, source.is_none());
        let (range, first_generation) = match &mut coordinator {
            Some(coordinator) => {
                let start = coordinator.start();
                let Some(record) = self.unless_stopped(signal.as_mut(), start).await else {
                    return Ok(());
                };
                let record = record.map_err(|error| {
                    Error::internal(format!(
                        "cannot read the shard generation the bot's processes run: {error}"
                    ))
                })?;
                let part = coordinator.state().slice_of(record.total);
                let range = part.and_then(shards::range).ok_or_else(|| {
                    Error::internal(format!(
                        "the shard range {range} runs no shard of the current generation of {} \
                         shards",
                        record.total
                    ))
                })?;
                if let Some(starts) = &starts {
                    starts.set_shard_total(record.total);
                }
                (range, record.generation)
            }
            None => (range, 0),
        };
        #[cfg(feature = "persist")]
        let mut sessions = match self.persister().filter(|_| source.is_none()) {
            Some(persister) => {
                let starting =
                    Sessions::start(persister, range, first_generation, signal.as_mut(), &cancel);
                match starting.await {
                    Some(sessions) => Some(sessions),
                    // Stopped while waiting for a shard's lease: nothing
                    // has started yet.
                    None => return Ok(()),
                }
            }
            None => None,
        };
        #[cfg(not(feature = "persist"))]
        let mut sessions: Option<Sessions> = None;
        // Without a coordinator the client numbers its generations itself,
        // above the ones of the sessions it resumes.
        let first_generation = match (&coordinator, &sessions) {
            (None, Some(sessions)) => sessions.continue_generation(),
            _ => first_generation,
        };
        if let Ok(events) = inner
            .router
            .states()
            .get::<crate::monetization::EntitlementEvents>()
        {
            events.attach(http.clone());
            #[cfg(feature = "cache")]
            if let Some(cache) = &inner.cache {
                events.attach_cache(Arc::clone(cache));
            }
            if let Some(interval) = events.reconcile_interval() {
                let (events, stop) = (events.clone(), cancel.clone());
                let application = capabilities.application_id;
                let _ = tracker.spawn(async move {
                    events
                        .run_reconciliation(application, interval, stop.cancelled())
                        .await;
                });
            }
        }
        let job_workers = inner
            .router
            .states()
            .get::<crate::jobs::Jobs>()
            .ok()
            .map(|jobs| {
                jobs.attach_metrics(inner.metrics.registry.clone());
                job_workers::JobWorkers::start(
                    crate::jobs::Jobs::clone(&jobs),
                    http.clone(),
                    inner.router.states(),
                    tracker.clone(),
                    cancel.clone(),
                    range,
                )
            });
        // Started once the shards are installed, further down.
        let task_runner = inner
            .router
            .states()
            .get::<crate::tasks::Tasks>()
            .ok()
            .map(|tasks| {
                let mut runner = tasks
                    .runner(Arc::clone(&inner.clock), http.clone())
                    .states(inner.router.states());
                if let Ok(store) = inner.router.states().get::<crate::store::Store>() {
                    runner = runner.store(crate::store::Store::clone(&store));
                }
                if let Ok(jobs) = inner.router.states().get::<crate::jobs::Jobs>() {
                    runner = runner.jobs(crate::jobs::Jobs::clone(&jobs));
                }
                runner
            });
        // Runs the handlers of the client's own signals, answering with
        // this run's REST client.
        let signals = inner.events.with_http(http.clone());
        let (sender, frames) = interaction::channel(INTERACTION_SLOTS);
        let limits = crate::event::Limits {
            clock: Arc::clone(&inner.clock),
            tracker: tracker.clone(),
            limit: inner.settings.event_handler_timeout,
        };
        // What `departures` hears of the bot's guilds, when a handler wants
        // to know of the ones it left. A worker is not told which servers
        // there are.
        let store = inner.router.states().get::<crate::store::Store>().ok();
        let guild_notes = store
            .filter(|_| source.is_none() && inner.events.stores_guilds())
            .map(|store| (store, mpsc::unbounded_channel()));
        let mut dispatcher = inner.events.with_http(http.clone()).with_limits(limits);
        if let Some((_, (notes, _))) = &guild_notes {
            dispatcher = dispatcher.with_guild_notes(notes.clone());
        }
        let events = Executor::new(
            dispatcher,
            Arc::clone(&inner.clock),
            tracker.clone(),
            ExecutorConfig {
                max_concurrent_handlers: inner.settings.max_concurrent_handlers,
                // Each handler has its own limit; this one catches a
                // middleware that never ends.
                handler_timeout: inner
                    .events
                    .longest_event(inner.settings.event_handler_timeout),
                metrics: Some(inner.metrics.registry.clone() as _),
                ..ExecutorConfig::default()
            },
        );
        inner.metrics.set_executor(Some(events.clone()));
        // Collectors and awaited modals need the registry. Prefix commands
        // reach it and the View store through the router, to wait for
        // clicks on the messages they send.
        let components = crate::interaction::background::Components {
            waiters: rda_gateway::waiter::Registry::new(Arc::clone(&inner.clock)),
            views: crate::interaction::view::Views::new(
                Arc::clone(&inner.clock),
                tracker.clone(),
                crate::interaction::view::DEFAULT_VIEW_TIMEOUT,
            ),
        };
        let executor: Option<Arc<dyn rda_gateway::dispatch::Dispatch>> =
            Some(Arc::new(crate::event::WaitingDispatch {
                waiters: inner.router.states().get()?,
                own: inner.events.own_messages().clone(),
                components: components.waiters.clone(),
                http: http.clone(),
                outgoing: inner.router.middleware_chain(),
                executor: Arc::new(events),
            }));
        // The skew tracker sees live MESSAGE_CREATEs and where replays
        // begin and end.
        let executor: Option<Arc<dyn rda_gateway::dispatch::Dispatch>> = executor.map(
            |inner_dispatch| -> Arc<dyn rda_gateway::dispatch::Dispatch> {
                Arc::new(crate::skew::SkewObserved {
                    tracker: inner.clock_skew.clone(),
                    inner: inner_dispatch,
                })
            },
        );
        // A guild the bot left loses its `GuildState` values.
        let executor: Option<Arc<dyn rda_gateway::dispatch::Dispatch>> = executor.map(
            |inner_dispatch| -> Arc<dyn rda_gateway::dispatch::Dispatch> {
                match inner
                    .router
                    .states()
                    .get::<crate::interaction::guild_state::GuildValues>()
                {
                    Ok(values) => Arc::new(crate::interaction::guild_state::GuildStateEviction {
                        values,
                        inner: inner_dispatch,
                    }),
                    Err(_) => inner_dispatch,
                }
            },
        );
        // Guilds that arrive without all their members are requested, one
        // at a time per shard.
        let (executor, members) = match executor {
            Some(inner_dispatch) if inner.settings.chunk_guilds && source.is_none() => {
                let (observed, notices) = start_chunking(inner, inner_dispatch, &tracker, &cancel);
                (Some(observed), Some(notices))
            }
            other => (other, None),
        };
        // Guilds, channels and threads the resolver fetched over REST are
        // forgotten when an event changes them.
        #[cfg(feature = "cache")]
        let executor: Option<Arc<dyn rda_gateway::dispatch::Dispatch>> = executor.map(
            |inner_dispatch| -> Arc<dyn rda_gateway::dispatch::Dispatch> {
                match inner.router.states().get::<crate::resolve::RestMemo>() {
                    Ok(memo) => Arc::new(crate::resolve::MemoInvalidation {
                        memo: memo.0,
                        inner: inner_dispatch,
                    }),
                    Err(_) => inner_dispatch,
                }
            },
        );
        // The voice backend gets the bot's voice events before the lanes,
        // so a join does not wait behind a busy guild's queue.
        let voice = inner.settings.voice.as_ref().map(|connector| {
            let shards = Arc::downgrade(inner);
            connector.attach(Arc::new(crate::voice::ShardVoiceSender {
                shards: Arc::new(move || {
                    shards.upgrade().map_or_else(Vec::new, |inner| {
                        inner
                            .shards
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone()
                    })
                }),
            }));
            Arc::new(crate::voice::Backend::new(Arc::clone(connector)))
        });
        // The health monitor sees each event too: READY, guilds and
        // disconnects move the shards through their readiness. Each
        // generation of shards wraps the executor in both itself (see
        // `reshard`); what follows is for the events of an external source.
        let unobserved = executor.clone();
        let executor: Option<Arc<dyn rda_gateway::dispatch::Dispatch>> = executor.map(
            |inner_dispatch| -> Arc<dyn rda_gateway::dispatch::Dispatch> {
                let observed = Arc::new(crate::health::Observed {
                    monitor: Arc::clone(&inner.health),
                    inner: inner_dispatch,
                    generation: None,
                });
                match &voice {
                    Some(voice) => Arc::new(crate::voice::Observed::new(
                        Arc::clone(voice),
                        observed,
                        None,
                    )),
                    None => observed,
                }
            },
        );
        // Asked again for the shard count when Discord requires more shards.
        let reshard_http = http.clone();
        if let Ok(background) = inner
            .router
            .states()
            .get::<crate::interaction::background::Background>()
        {
            background.attach_components(components.clone());
        }
        let worker = InteractionWorker::new(
            http,
            Arc::clone(&inner.router),
            Arc::clone(&inner.clock),
            tracker.clone(),
            WorkerConfig {
                waiters: Some(components.waiters),
                views: Some(components.views),
                clock_skew: Some(inner.clock_skew.clone()),
                watch: inner.watch.get().cloned(),
                max_concurrent: inner.settings.max_concurrent_interactions,
                timeout: inner.settings.interaction_timeout,
                ..WorkerConfig::default()
            },
        );
        #[cfg(feature = "redis-broker")]
        if let Some(link) = &inner.settings.claim_link {
            worker.link_claims(link);
        }
        self.interactor().attach(
            &worker,
            capabilities.application_id,
            Arc::clone(&inner.clock),
        );
        let worker_cancel = cancel.clone();
        // Tracked: shutdown waits for it.
        let _ = tracker.spawn(async move { worker.run(frames, worker_cancel).await });

        match &source {
            Some(_) => inner.health.worker(),
            None => inner
                .health
                .set_shards(range.shards(), inner.intents.contains(Intents::GUILDS)),
        }
        // A queue set in the builder, else the one a store shared between
        // processes (Redis) brings, paces IDENTIFY for every process;
        // otherwise this process paces its own shards.
        let queue = inner
            .settings
            .sharding
            .identify_queue
            .clone()
            .or_else(|| {
                let store = inner.router.states().get::<crate::store::Store>().ok()?;
                store.identify_queue().cloned()
            })
            .unwrap_or_else(|| Arc::new(MemoryIdentifyQueue::new(Arc::clone(&inner.clock))));
        let (exits, exited) = mpsc::unbounded_channel::<Exit>();
        let overlap = rda_gateway::shard::overlap::Overlap::new(
            Arc::clone(&inner.clock),
            rda_gateway::shard::overlap::DEFAULT_OVERLAP_WINDOW,
        );
        // Tells the handlers once that every shard is ready. A worker runs
        // no shards.
        if source.is_none()
            && let Some(dispatch) = unobserved.clone()
        {
            let (health, clock) = (Arc::clone(&inner.health), Arc::clone(&inner.clock));
            let (first, stop) = (range.start(), cancel.clone());
            // Tracked, and it ends with the cancellation: it holds the
            // executor, and so the REST client shutdown waits for.
            let _ = tracker.spawn(async move {
                let shards = tokio::select! {
                    shards = health.all_ready() => shards,
                    () = stop.cancelled() => return,
                };
                tracing::info!(shards, "every shard is ready");
                let notice = Payload::Lifecycle(Lifecycle::all_shards_ready(shards));
                let _ = dispatch.try_dispatch(Envelope::new(first, clock.mono(), notice));
            });
        }
        // Servers left while the bot was offline are found by comparing with
        // the stored ones.
        let guilds = Arc::new(match (guild_notes, &unobserved) {
            (Some((store, (notes, heard))), Some(dispatch)) => {
                let departures = crate::departures::Departures {
                    store: (*store).clone(),
                    http: reshard_http.clone(),
                    clock: Arc::clone(&inner.clock),
                    dispatch: Arc::clone(dispatch),
                    application: capabilities.application_id,
                    max_concurrency,
                };
                let stop = cancel.clone();
                // Tracked: shutdown waits for it.
                let _ = tracker.spawn(async move { departures.run(heard, stop.cancelled()).await });
                crate::joins::KnownGuilds::stored(notes)
            }
            _ => crate::joins::KnownGuilds::default(),
        });
        let launcher = Arc::new(Launcher {
            guilds: Arc::clone(&guilds),
            inner: Arc::clone(inner),
            executor: unobserved,
            voice: voice.clone(),
            queue,
            gateway_url,
            interactions: sender.clone(),
            tracker: tracker.clone(),
            stop: cancel.clone(),
            overlap: overlap.clone(),
            starts: starts.clone(),
            current: Arc::new(std::sync::atomic::AtomicU64::new(first_generation)),
            exits: exits.clone(),
            job_workers,
            members,
        });
        // Shards with a stored session resume and take no session start.
        let resuming = sessions.as_ref().map_or(0, Sessions::resuming);
        let identifying = (range.end() - range.start())
            .saturating_sub(u32::try_from(resuming).unwrap_or(u32::MAX));
        // Refused before any shard starts, so none of the reserve is used.
        let refused = starts
            .as_ref()
            .and_then(|starts| starts.check_mass(identifying).err());
        if let Some(starts) = starts.clone().filter(|_| refused.is_none()) {
            let stop = cancel.clone();
            // Tracked: shutdown waits for it.
            let _ = tracker.spawn(async move { starts.run_refresh(stop.cancelled()).await });
        }
        // A worker runs no shards of its own.
        let mut active = (source.is_none() && refused.is_none()).then(|| {
            launcher.launch(
                first_generation,
                range,
                Arc::new(overlap.generation()),
                &mut |number, options| {
                    let Some(sessions) = &mut sessions else {
                        return;
                    };
                    sessions.configure(number, options);
                    // Discord does not list the guilds of a resumed
                    // session; the restored cache knows them.
                    #[cfg(all(feature = "persist", feature = "cache"))]
                    if options.resume.is_some()
                        && let Some(cache) = &inner.cache
                    {
                        guilds.restore(first_generation, number, cache.guild_ids());
                    }
                },
            )
        });
        let handles = active
            .as_mut()
            .map(|generation| std::mem::take(&mut generation.handles))
            .unwrap_or_default();
        // The processing tasks hold the executor now. Keeping it here would
        // keep its REST client, and so the client's own task, alive through
        // shutdown.
        #[cfg(rda_worker)]
        let mut source_stopped = source.map(|make| {
            let stages = Arc::clone(inner);
            let target = Arc::downgrade(inner);
            let install: worker::InstallShards = Box::new(move |handles| {
                if let Some(inner) = target.upgrade() {
                    *inner
                        .shards
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = handles;
                }
            });
            worker::start(
                make,
                #[cfg(feature = "cache")]
                inner.cache.clone(),
                executor.clone(),
                move || stages.stages(),
                sender.clone(),
                install,
                &inner.clock,
                &tracker,
                &cancel,
            )
        });
        #[cfg(not(rda_worker))]
        let mut source_stopped: Option<tokio::sync::oneshot::Receiver<Result>> = None;
        drop((sender, exits, executor));
        // A worker's handles come from its source once the shard count is
        // known; this must not overwrite them.
        if source.is_none() {
            *inner
                .shards
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = handles;
        }
        // After the shards are installed, so a task's first run can
        // already reach them (to set the presence, for example).
        if let Some(runner) = task_runner {
            let stop = cancel.clone();
            // Tracked: shutdown waits for the running tasks.
            let _ = tracker.spawn(async move { runner.run(stop.cancelled()).await });
        }

        // Subscribed now: reloads asked for before this run are not seen.
        let mut requested = inner.reloads.subscribe();
        let reloads = async {
            while requested.changed().await.is_ok() {
                // Before the handlers, so they see the new configuration.
                if let Some(config) = &inner.config {
                    config.reload();
                }
                if let Some(work) = signals.signal(ClientSignal::Reload) {
                    // Tracked: shutdown waits for it.
                    let _ = tracker.spawn(work);
                }
            }
            // The client holds the sender, so this is not reached; never
            // end the run because of it.
            std::future::pending::<()>().await;
        };
        // What of the client itself broke down, as a sentence.
        let mut broken: Option<String> = None;
        let mut reloads = Box::pin(reloads);
        if first_generation > 0 {
            inner.metrics.registry.set(
                rda_base::metrics::GATEWAY_SHARD_GENERATION,
                &[],
                first_generation as f64,
            );
        }
        let mut shards = Shards {
            launcher,
            http: reshard_http,
            // Replaces the whole shard set, so it needs automatic sharding.
            reshards: inner.settings.sharding.reshards && inner.shard_range.is_none(),
            exits: exited,
            active,
            preparing: None,
            coordinator,
            asking: None,
            held: None,
            sessions,
        };
        let fatal = if let Some(reason) = refused {
            tracing::error!("the shards do not start: {reason}");
            Some(reason)
        } else {
            loop {
                shards.advance();
                tokio::select! {
                    () = &mut signal => break None,
                    () = cancel.cancelled() => break None,
                    event = shards.next() => {
                        match shards.handle(event) {
                            ControlFlow::Continue(()) => {}
                            ControlFlow::Break(None) => break None,
                            ControlFlow::Break(Some(Ending::Fatal(reason))) => break Some(reason),
                            ControlFlow::Break(Some(Ending::Broken(what))) => {
                                tracing::error!("the client stops: {what}");
                                broken = Some(what);
                                break None;
                            }
                        }
                    }
                    stopped = async { source_stopped.as_mut().expect("guarded").await },
                        if source_stopped.is_some() =>
                    {
                        broken = match stopped {
                            Ok(Ok(())) => None,
                            Ok(Err(error)) => {
                                Some(format!("the event source stopped for good: {error}"))
                            }
                            Err(_) => Some(
                                "the task of the event source crashed (the log has the panic)"
                                    .to_owned(),
                            ),
                        };
                        break None;
                    }
                    () = &mut reloads => break None,
                }
            }
        };
        let job_grace = shards.launcher.job_workers.as_ref();
        let job_grace = job_grace.map(|workers| workers.grace());
        // The rest holds the REST client, whose task shutdown waits for.
        let (active, sessions) = shards.stop();
        drop((reloads, starts));
        match (&fatal, &broken) {
            (Some(reason), _) => {
                inner.metrics.fatal(metrics::fatal_reason(*reason));
                // Also the shards that waited for a larger generation.
                if let (Some(voice), Some(generation)) = (&voice, &active) {
                    voice.closed(generation.shards.clone());
                }
                inner
                    .health
                    .fatal(format!("a shard stopped for good: {reason}"));
            }
            (None, Some(what)) => inner.health.fatal(what.clone()),
            (None, None) => inner.health.draining(),
        }
        tracing::info!("shutting down: waiting for running handlers");
        // The metrics hold a clone of the event executor for scrapes; its
        // ordering-key tasks end only when every clone is gone, so let go
        // of it before waiting for them.
        inner.metrics.set_executor(None);
        if let Some(work) = signals.signal(ClientSignal::Shutdown) {
            // Tracked: shutdown waits for it.
            let _ = tracker.spawn(work);
        }
        // Like the executor, it holds the REST client, whose task shutdown
        // waits for.
        drop(signals);
        // So does an entitlement stream, which outlives the client in the
        // router's state and in the clones handed out.
        if let Ok(events) = inner
            .router
            .states()
            .get::<crate::monetization::EntitlementEvents>()
        {
            events.detach();
        }
        cancel.cancel();
        inner.presences.clear();
        let tasks = inner.router.states().get::<crate::tasks::Tasks>();
        let allowance = shutdown_allowance(
            inner.settings.shutdown_grace,
            tasks.ok().and_then(|tasks| tasks.grace()),
            job_grace,
        );
        let stopped = tracker.shutdown(&*inner.clock, allowance).await;
        // After the drain: the watermarks now cover every finished handler.
        if let Some(sessions) = sessions {
            sessions.finish(fatal.is_none()).await;
        }

        inner.events.close_streams();
        run_stopped(inner).await;
        if let Some(reason) = fatal {
            return Err(Error::from(ShardStopped {
                reason,
                // The next start asks Discord for the shard count again.
                restart_helps: reason == FatalReason::ShardingRequired
                    && inner.shard_range.is_none(),
            }));
        }
        if let Some(what) = broken {
            return Err(Error::internal(what));
        }
        stopped.map_err(|_| {
            Error::internal(format!(
                "some handlers were still running {allowance:?} after shutdown began"
            ))
        })
    }
}

impl Client {
    /// The shards to run: the range, the total, the bot's
    /// `max_concurrency` and the gateway URL, from `GET /gateway/bot` and
    /// the configured range.
    async fn shard_plan(
        &self,
        http: &Http,
    ) -> Result<(
        crate::config::ShardRange,
        u32,
        u32,
        String,
        rda_model::gateway::GatewayBotSessionStartLimit,
    )> {
        let inner = &self.inner;
        let gateway = http
            .api()
            .get_bot_gateway()
            .await
            .map_err(|error| Error::from(error).context("reading the gateway URL"))?;
        // discord: developers/events/gateway.mdx, "Sharding" and "Session Start
        // Limit": the recommended shard count, and identifies allowed at
        // once per 5 s.
        let range = match inner.shard_range {
            Some(range) => range,
            None => {
                crate::config::ShardRange::full(u32::try_from(gateway.shards.max(1)).unwrap_or(1))
                    .ok_or_else(|| Error::internal("Discord recommended zero shards"))?
            }
        };
        let total = range.total();
        if let Some(multiple) = inner
            .settings
            .sharding
            .multiple
            .filter(|&multiple| multiple != 0 && total % multiple != 0)
        {
            return Err(Error::setup(shard_multiple_problem(total, multiple)));
        }
        let max_concurrency =
            u32::try_from(gateway.session_start_limit.max_concurrency.max(1)).unwrap_or(1);
        if !range.is_aligned(max_concurrency) {
            // discord: developers/events/gateway.mdx, "Max Concurrency": the identify
            // bucket of a shard is `shard_id % max_concurrency`.
            return Err(Error::setup(format!(
                "the shard range {range} does not own whole identify buckets: this bot's \
                     max_concurrency is {max_concurrency}, so a range must start at a multiple of \
                     it and end at one or at the total; for example run {max_concurrency} or a \
                     multiple of it per process"
            )));
        }
        Ok((
            range,
            total,
            max_concurrency,
            gateway.url.to_string(),
            gateway.session_start_limit,
        ))
    }

    /// The coordinator through which this process reshards together with
    /// the bot's other processes: when it runs a shard range (not every
    /// shard), resharding is on, and its store is shared between
    /// processes. Persisted sessions are kept per shard generation.
    /// `runs_shards` is false for a worker.
    fn coordinator(
        &self,
        range: crate::config::ShardRange,
        runs_shards: bool,
    ) -> Option<Coordinator> {
        let inner = &self.inner;
        if !runs_shards || !inner.settings.sharding.reshards || inner.shard_range.is_none() {
            return None;
        }
        let store = inner.router.states().get::<crate::store::Store>().ok()?;
        store.is_shared().then(|| {
            Coordinator::new(
                rda_store::generation::GenerationStore::new(Arc::clone(store.kv())),
                Arc::clone(&inner.clock),
                shards::slice(range),
            )
        })
    }

    /// The session persister of this run, if sessions are persisted.
    #[cfg(feature = "persist")]
    fn persister(&self) -> Option<Arc<crate::persist::Persister>> {
        let inner = &self.inner;
        let persistence = inner.settings.persistence.clone()?;
        let store = inner.router.states().get::<crate::store::Store>().ok()?;
        // Unique per run: the process, the start time and this client.
        let owner = format!(
            "{}-{}-{:p}",
            std::process::id(),
            inner.clock.wall().as_unix_millis(),
            Arc::as_ptr(inner)
        );
        Some(Arc::new(crate::persist::Persister::new(
            &store,
            persistence,
            Arc::clone(&inner.clock),
            owner,
            inner.token.clone(),
            inner.intents,
            #[cfg(feature = "cache")]
            inner.cache.clone(),
        )))
    }
}

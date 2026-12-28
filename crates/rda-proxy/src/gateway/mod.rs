//! `rda-proxy gateway`: runs a range of shards and publishes their
//! dispatches to the broker (Redis Streams; NATS JetStream with
//! `--broker nats://...`; Kafka with `--broker kafka://...`), where worker
//! processes consume them. Redis holds the session store, leases and
//! identify queue either way, and the coordination records of the NATS and
//! Kafka brokers.
//!
//! An event's partition comes from its own payload (guild, then DM
//! channel, then shard). Its shards' watermark is the publish
//! acknowledgement, so on a graceful stop it closes the sessions resumably
//! (code 4000) and saves them, with the watermark, in the Redis session
//! store; the next start resumes them and Discord replays everything after
//! the watermark. A session lease per shard keeps two proxies from running
//! the same shard.
//!
//! The proxy keeps a minimal cache (guild structure and the bot's own
//! member, see [`publish::minimal_policy`]) of the events it published,
//! positioned at their stream entry IDs. It serves partition snapshots of
//! it to workers that take a partition over (`GET /snapshot/{partition}`
//! on the management port, see [`health`]), and saves a snapshot per shard
//! with the session on a graceful stop: a resumed session gets no
//! `GUILD_CREATE` again, so a session is resumed only together with its
//! snapshot.
//!
//! Workers send gateway commands (presence, voice state, member requests)
//! back through the broker's per-shard command streams; the proxy sends
//! them on its shards (see [`commands`]).
//!
//! When Discord closes a shard with 4011 (sharding required), the proxies
//! of the bot reshard together through the shard generation record in
//! Redis instead of stopping (see [`reshard`]).
//!
//! A stop that only the operator can fix (a rejected token, intents Discord
//! refuses) leaves a fatal error marker in Redis, shared with RDA clients
//! of the same token; the next start waits before it contacts Discord, so
//! an orchestrator's restart loop does not use up session starts (see
//! [`fatal`]).

mod bus;
mod commands;
pub(crate) mod config;
mod defer;
pub(crate) mod fatal;
pub(crate) mod health;
mod leases;
mod presence;
mod publish;
pub(crate) mod quarantine;
mod reshard;
#[cfg(test)]
mod reshard_tests;
mod starts;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod workers;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_cache::Cache;
use rda_gateway::persist::coordination::{Action, Coordinator, Refused, retire};
use rda_gateway::persist::generation::{GENERATION_EPOCHS, ReadyWatch, report_ready};
use rda_gateway::persist::lease;
use rda_gateway::persist::{DEFAULT_MAX_SESSION_AGE, SessionPark, StoredSession, resume_from};
use rda_gateway::pipeline::lost_guilds::LostGuildCreates;
use rda_gateway::shard::close::FatalReason;
use rda_gateway::shard::command::BotPresence;
use rda_gateway::shard::control;
use rda_gateway::shard::identify::SessionStartGate;
use rda_gateway::shard::overlap::{DEFAULT_OVERLAP_WINDOW, FrameFilter, Overlap};
use rda_gateway::shard::session::{SessionConfig, ShardId};
use rda_gateway::shard::task::{self, ShardExit, ShardOptions};
use rda_gateway::source::is_passing;
use rda_gateway::source::log::{LogBroker, PartitionLog};
use rda_gateway::source::partition::COUNT_TTL;
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_kafka::{KafkaLog, SaslMechanism};
use rda_model::gateway::GatewayBotSessionStartLimit;
use rda_nats::NatsLog;
use rda_redis::broker::RedisBroker;
use rda_redis::{RedisCacheProjection, RedisIdentifyQueue, RedisStore};
use rda_rt::tokio::{Cancellation, TaskTracker, TokioRuntime};
use rda_store::Lease;
use rda_store::generation::GenerationStore;
use rda_store::identify::SessionStartLedger;
use rda_store::session::{SessionStore, SnapshotStore};
use tokio::sync::{mpsc, oneshot};

use self::bus::Bus;
pub(crate) use self::config::GatewayConfig;
use self::config::{BrokerChoice, KafkaSasl, Shards};
pub(crate) use self::health::{GatewayManagement, GatewayStats};
use self::leases::ShardLeases;
pub(crate) use self::publish::minimal_policy;

/// How long a shard's session lease lasts without renewal; it is renewed
/// every third of it (see [`leases`]).
const SESSION_LEASE: Duration = Duration::from_secs(30);
/// Dispatches waiting for the publisher, per shard.
const EVENT_SLOTS: usize = 1024;

/// Why the gateway proxy stopped.
#[derive(Debug)]
pub(crate) enum Stopped {
    /// A clean shutdown.
    Clean,
    /// A setting is wrong (token, intents, shard range); restarting will
    /// not help. Recorded as the fatal error marker, so a restart with the
    /// same settings waits before it contacts Discord (see [`fatal`]).
    /// A 4011 close is one only when the proxy cannot reshard.
    Config(String),
    /// Something failed that a restart may fix.
    Failed(String),
    /// The daily session start limit does not allow the shards to start
    /// now; starting again after it resets will work.
    RetryLater(String),
}

/// Runs the gateway proxy until `signal` completes or a shard stops for
/// good, keeping `cache` (with [`minimal_policy`]) up to date with the
/// published events.
///
/// Before it contacts Discord it waits as long as the fatal error marker
/// of an earlier run asks (see [`fatal`]), and when it stops because of a
/// setting ([`Stopped::Config`]) it writes the marker.
pub(crate) async fn run(
    config: GatewayConfig,
    cache: Arc<Cache>,
    clock: Arc<dyn Clock>,
    stats: Arc<GatewayStats>,
    signal: impl Future<Output = ()>,
) -> Stopped {
    let store = match connect(&config).await {
        Ok(store) => store,
        Err(error) => return Stopped::Failed(error),
    };
    let markers = fatal::markers(&config, &store);
    let mut signal = std::pin::pin!(signal);
    if !fatal::wait(&markers, &stats, &*clock, signal.as_mut()).await {
        return Stopped::Clean;
    }
    let clearing = fatal::clear_once_ready(&markers, &stats, &*clock);
    let stopped = tokio::select! {
        stopped = serve(config, store, cache, Arc::clone(&clock), Arc::clone(&stats), signal) => stopped,
        () = clearing => unreachable!("never completes"),
    };
    if let Stopped::Config(reason) = &stopped {
        markers.record(reason).await;
    }
    stopped
}

/// [`run`] with the Redis connection made and the fatal error marker
/// checked.
async fn serve(
    config: GatewayConfig,
    store: RedisStore,
    cache: Arc<Cache>,
    clock: Arc<dyn Clock>,
    stats: Arc<GatewayStats>,
    signal: impl Future<Output = ()>,
) -> Stopped {
    let projection = config.projection.map(|settings| {
        tracing::info!(
            members_per_guild = settings.members,
            voice_states = settings.voice_states,
            ttl = ?settings.ttl,
            "projecting guilds, channels and roles into Redis"
        );
        Arc::new(
            RedisCacheProjection::new(store.clone())
                .ttl(settings.ttl)
                .members_per_guild(settings.members)
                .voice_states(settings.voice_states),
        )
    });
    let mut signal = std::pin::pin!(signal);
    // Both can wait long for a server that does not answer or a rate
    // limit; nothing runs yet, so a stop ends them.
    let made = tokio::select! {
        made = broker(&config, &store, &clock) => made,
        () = &mut signal => return Stopped::Clean,
    };
    let broker = match made {
        Ok(broker) => broker,
        Err(stopped) => return stopped,
    };
    if let Err(error) = broker.announce_partitions().await {
        return Stopped::Failed(partitions_failed(&error));
    }
    let found = tokio::select! {
        found = gateway(&config, &clock) => found,
        () = &mut signal => return Stopped::Clean,
    };
    let (url, shards, max_concurrency, limit) = match found {
        Ok(found) => found,
        Err(stopped) => return stopped,
    };
    if !shards.is_aligned(u32::from(max_concurrency)) {
        return Stopped::Config(format!(
            "the shard range {shards} does not own whole identify buckets: this bot's \
             max_concurrency is {max_concurrency}, so a range must start at a multiple of it and \
             end at one or at the total"
        ));
    }
    let config = Arc::new(config);
    // The proxies (and clients running shard ranges) of a bot reshard
    // together through the generation record in Redis. Without GET
    // /gateway/bot (`--gateway-url`) the proxy cannot read a new shard
    // count, so it runs generation 0 and 4011 stays fatal.
    let configured = shards;
    let mut coordinator = limit.as_ref().map(|_| {
        let generations = GenerationStore::new(Arc::new(store.clone()));
        Coordinator::new(generations, Arc::clone(&clock), configured.slice())
    });
    let (number, shards) = match &mut coordinator {
        Some(coordinator) => match coordinator.start().await {
            Ok(record) => match coordinator.state().slice_of(record.total) {
                Some(slice) => (record.generation, slice.into()),
                None => {
                    return Stopped::Config(format!(
                        "the shard range {configured} runs no shard of the current generation of \
                         {} shards",
                        record.total
                    ));
                }
            },
            Err(error) => {
                return Stopped::Failed(format!(
                    "cannot read the shard generation in Redis: {error}"
                ));
            }
        },
        None => (0, configured),
    };
    let sessions = SessionStore::new(Arc::new(store.clone()), Arc::new(store.clone()));
    let snapshots = SnapshotStore::new(Arc::new(store.clone()));
    let owner = match owner() {
        Ok(owner) => owner,
        Err(error) => return Stopped::Failed(format!("cannot name this process: {error}")),
    };
    // The leases given up: the generation and the place among its shards.
    let (losses, mut lost) = mpsc::unbounded_channel::<(u64, usize)>();
    let leasing = Leasing {
        losses,
        sessions: sessions.clone(),
        snapshots: snapshots.clone(),
        cache: Arc::clone(&cache),
        config: Arc::clone(&config),
        owner,
        clock: Arc::clone(&clock),
    };
    let starting = Cancellation::new();
    let taking = leasing.take(number, shards, true, starting.clone());
    let mut taking = std::pin::pin!(taking);
    let taken = tokio::select! {
        taken = &mut taking => taken,
        () = &mut signal => {
            starting.cancel();
            let _ = taking.await;
            None
        }
    };
    let Some(mut current) = taken else {
        return Stopped::Clean;
    };
    // Without GET /gateway/bot (`--gateway-url`) there is no limit to count.
    let session_starts = match &limit {
        Some((http, limit)) => {
            let gate = starts::gate(
                limit,
                http.clone(),
                Arc::clone(&clock),
                shards.total,
                &config,
                stats.metrics.clone(),
            )
            // Every proxy of the bot counts its starts in Redis.
            .ledger(SessionStartLedger::new(Arc::new(store.clone())));
            // Discord's answer just read counts every process's starts so far.
            gate.publish(limit).await;
            Some(Arc::new(gate))
        }
        None => None,
    };
    if let Some(gate) = &session_starts {
        // Resumed sessions take no start.
        let identifying = current
            .slots
            .iter()
            .filter(|(_, stored, _)| stored.is_none())
            .count();
        let identifying = u32::try_from(identifying).unwrap_or(u32::MAX);
        if let Err(stopped) = starts::check_startup(gate, identifying) {
            current.leases.release().await;
            return stopped;
        }
    }
    let identify = Arc::new(RedisIdentifyQueue::new(store.clone()));
    let shard_tasks = TaskTracker::new();
    let publishers = TaskTracker::new();
    let cancel = Cancellation::new();
    let stop_publishing = Cancellation::new();
    let (exits, mut exited) = mpsc::unbounded_channel();
    let routes = Arc::new(commands::Routes::default());
    let defer = match (config.auto_defer_after, &broker) {
        (Some(delay), Bus::Redis(redis)) => {
            match auto_defer(&config, delay, redis, &clock, &stats, &shard_tasks, &cancel) {
                Ok(queue) => Some(queue),
                Err(stopped) => {
                    current.leases.release().await;
                    return stopped;
                }
            }
        }
        _ => None,
    };
    // Each dispatch both generations deliver around a cut-over is
    // published once.
    let overlap = Overlap::new(Arc::clone(&clock), DEFAULT_OVERLAP_WINDOW);
    let launcher = Launcher {
        config: Arc::clone(&config),
        url,
        broker: broker.clone(),
        caches: (Arc::clone(&cache), projection),
        // One count for all shards: a guild keeps its count whichever
        // shard reports it.
        lost_guild_creates: Arc::new(LostGuildCreates::new()),
        identify,
        max_concurrency,
        session_starts: session_starts.clone(),
        clock: Arc::clone(&clock),
        stats: Arc::clone(&stats),
        routes: Arc::clone(&routes),
        defer,
        shard_tasks: shard_tasks.clone(),
        publishers: publishers.clone(),
        stop_publishing: stop_publishing.clone(),
        exits,
    };
    let generation_cancel = cancel.child();
    let (shards_running, presences) = launcher
        .launch(
            number,
            &mut current.slots,
            Arc::new(overlap.generation()),
            None,
            &generation_cancel,
        )
        .await;
    for (shard, ..) in &current.slots {
        stats.add_shard((shard.number(), shard.total()));
    }
    let mut current = Running {
        number,
        taken: current,
        running: shards_running,
        presences,
        cancel: generation_cancel,
        watch: None,
    };
    if number > 0 {
        reshard::count_generation(&stats, number);
    }
    if let Some(gate) = session_starts.clone() {
        let stop = cancel.clone();
        let _ = shard_tasks.spawn(async move { gate.run_refresh(stop.cancelled()).await });
    }
    let mut forwarding = cancel.child();
    let serving = current.serving();
    let mut handles = serving.handles.clone();
    let _ = shard_tasks.spawn(forward_commands(
        broker.clone(),
        serving,
        Arc::clone(&routes),
        Arc::clone(&clock),
        Arc::clone(&stats),
        forwarding.clone(),
    ));
    tracing::info!(%shards, generation = number, partitions = config.partitions, "rda-proxy gateway is running");
    // Reads the recommended shard count when Discord requires more shards.
    let rest = limit.map(|(http, _)| starts::rest(http));
    // The generation being prepared, the leases of one being taken, and a
    // request for the next generation.
    let mut prepared: Option<Running> = None;
    let mut acquiring: Option<Pin<Box<dyn Future<Output = Option<Taken>> + Send>>> = None;
    let mut asking: Option<BoxFuture<'static, Result<bool, Refused>>> = None;
    // The shards that stopped because their session lease was lost, and
    // those whose lease is back.
    let mut suspended = std::collections::HashSet::<u32>::new();
    let (returning, mut returned) = mpsc::unbounded_channel::<Returned>();
    let mut counting = std::pin::pin!(keep_partitions(broker.clone(), Arc::clone(&clock)));
    let stopped = loop {
        // The cut-over, once this proxy's part of the new generation runs.
        let running = prepared.as_ref().map(|prepared| prepared.number);
        if let Some(coordinator) = &mut coordinator
            && coordinator.state_mut().cut_over(running)
        {
            let new = prepared.take().expect("checked");
            tracing::info!(
                generation = new.number,
                shards = %new.taken.shards,
                "every process of the bot has its new shards connected: cutting over"
            );
            overlap.open();
            if let Some(watch) = &new.watch {
                watch.release();
            }
            // The new shards all received READY before the cut-over.
            stats.replace_shards(
                new.taken.slots.iter().map(|(shard, ..)| shard.number()),
                new.taken.shards.total,
            );
            // Workers route their commands by the new count from now on.
            forwarding.cancel();
            forwarding = cancel.child();
            let serving = new.serving();
            handles = serving.handles.clone();
            let _ = shard_tasks.spawn(forward_commands(
                broker.clone(),
                serving,
                Arc::clone(&routes),
                Arc::clone(&clock),
                Arc::clone(&stats),
                forwarding.clone(),
            ));
            reshard::count(&stats, "cut_over");
            reshard::count_generation(&stats, new.number);
            suspended.clear();
            let old = std::mem::replace(&mut current, new);
            let _ = shard_tasks.spawn(retire(
                old.retire(),
                overlap.clone(),
                Arc::clone(&clock),
                cancel.clone(),
            ));
        }
        // The leases of this proxy's part of a new generation are taken
        // before its shards start.
        if let Some(coordinator) = &coordinator
            && prepared.is_none()
            && acquiring.is_none()
            && let Some((next, total)) = coordinator.state().wanted()
            && let Some(slice) = coordinator.state().slice_of(total)
        {
            acquiring = Some(Box::pin(leasing.take(
                next,
                slice.into(),
                false,
                cancel.child(),
            )));
        }
        // What the coordinator decided about what happened, if anything.
        let mut action = Action::None;
        tokio::select! {
            // In this order: the exit of a shard that lost its lease is sent
            // before the shard is reported back.
            biased;
            () = &mut signal => break Stopped::Clean,
            error = &mut counting => break Stopped::Failed(partitions_failed(&error)),
            exit = exited.recv() => match exit {
                Some((generation, _, ShardExit::Fatal(FatalReason::ShardingRequired)))
                    if generation >= current.number && coordinator.is_some() =>
                {
                    let state = coordinator.as_mut().expect("guarded").state_mut();
                    action = state.sharding_required(generation);
                }
                // A replaced generation's shards closing.
                Some((generation, ..)) if generation < current.number => {}
                // Stopped on purpose until its session lease is back.
                Some((generation, shard, ShardExit::Cancelled))
                    if generation == current.number && suspended.contains(&shard) => {}
                // A shard of a newer generation ended without a fatal reason.
                // One of a generation given up was stopped on purpose; one
                // still being prepared cannot become ready any more. The
                // serving shards go on either way.
                Some((generation, _, exit))
                    if generation > current.number && !matches!(exit, ShardExit::Fatal(_)) =>
                {
                    if prepared.as_ref().is_some_and(|prepared| prepared.number == generation)
                        && let Some(coordinator) = &coordinator
                    {
                        tracing::warn!(
                            generation,
                            "a shard of the new generation stopped; giving the generation up"
                        );
                        let _ = shard_tasks.spawn(coordinator.give_up(generation));
                    }
                }
                Some((_, _, exit)) => break starts::stopped_by(Some(exit)),
                None => break starts::stopped_by(None),
            },
            // A serving shard without its lease may be started by another
            // process any moment: it stops, resumably, and comes back with
            // the lease. The others go on.
            Some((generation, index)) = lost.recv() => {
                if generation == current.number
                    && current.taken.leases.get(index).is_none()
                    && let Some((shard, ..)) = current.taken.slots.get(index)
                    && let Some(running) = current.running.get_mut(&shard.number())
                    && suspended.insert(shard.number())
                {
                    tracing::error!(
                        shard = shard.number(),
                        "lost the shard's session lease; the shard waits for it to come back"
                    );
                    running.cancel.cancel();
                    let published = running.published.take();
                    stats.set_session((shard.number(), shard.total()), false);
                    let bringing_back = leasing.take_back(&current, index, published);
                    let returning = returning.clone();
                    let _ = shard_tasks.spawn(async move {
                        if let Some(back) = bringing_back.await {
                            let _ = returning.send(back);
                        }
                    });
                }
            }
            Some(back) = returned.recv() => {
                let slot = current.taken.slots.get(back.index).map(|(shard, _, park)| (*shard, park.clone()));
                if back.number == current.number
                    && let Some((shard, park)) = slot
                    && suspended.contains(&shard.number())
                {
                    if current.taken.leases.get(back.index).is_none() {
                        // Lost once more after it was back. The shard has
                        // not run since, so its last epoch is known.
                        let (epoch, known) = oneshot::channel();
                        let _ = epoch.send(back.epoch);
                        let bringing_back = leasing.take_back(&current, back.index, Some(known));
                        let returning = returning.clone();
                        let _ = shard_tasks.spawn(async move {
                            if let Some(back) = bringing_back.await {
                                let _ = returning.send(back);
                            }
                        });
                        continue;
                    }
                    suspended.remove(&shard.number());
                    let presence = current.presences.get(&shard.number()).cloned();
                    let started = launcher.start(
                        current.number,
                        shard,
                        back.resume,
                        back.epoch,
                        &park,
                        presence.as_deref(),
                        Arc::new(overlap.generation()),
                        None,
                        &current.cancel,
                    );
                    // The commands go to the new task from now on.
                    handles.replace(shard.number(), started.handle.clone());
                    current.running.insert(shard.number(), started);
                }
            }
            () = async { prepared.as_ref().expect("guarded").taken.leases.lost().await },
                if prepared.is_some() =>
            {
                // The preparation cannot complete here any more: stop this
                // part and give the generation up; the deadline would.
                let lost = prepared.take().expect("guarded");
                tracing::error!(
                    generation = lost.number,
                    "lost a new shard's session lease; giving up the new generation"
                );
                if let Some(coordinator) = &coordinator {
                    let _ = shard_tasks.spawn(coordinator.give_up(lost.number));
                }
                reshard::count(&stats, "aborted");
                let _ = shard_tasks.spawn(lost.retire());
            }
            decided = async { coordinator.as_mut().expect("guarded").next().await },
                if coordinator.is_some() => action = decided,
            acquired = async { acquiring.as_mut().expect("guarded").await },
                if acquiring.is_some() =>
            {
                acquiring = None;
                let Some(mut taken) = acquired else { continue };
                let wanted = coordinator
                    .as_ref()
                    .and_then(|coordinator| coordinator.state().wanted());
                if prepared.is_some() || wanted != Some((taken.number, taken.shards.total)) {
                    // Given up or replaced while the leases were taken.
                    let _ = shard_tasks.spawn(async move { taken.leases.release().await });
                    continue;
                }
                let number = taken.number;
                let slice = taken.shards;
                tracing::info!(
                    generation = number,
                    shards = %slice,
                    "starting this proxy's part of the new shard generation"
                );
                let watch = Arc::new(ReadyWatch::held(overlap.clone(), slice.end - slice.start));
                let generation_cancel = cancel.child();
                let (running, presences) = launcher
                    .launch(
                        number,
                        &mut taken.slots,
                        Arc::clone(&watch) as Arc<dyn FrameFilter>,
                        Some(Arc::clone(&watch)),
                        &generation_cancel,
                    )
                    .await;
                if let Some(coordinator) = &coordinator {
                    let (store, report, clock, stop) = (
                        coordinator.store().clone(),
                        Arc::clone(&watch),
                        Arc::clone(&clock),
                        generation_cancel.clone(),
                    );
                    let _ = shard_tasks.spawn(async move {
                        let reporting = report_ready(
                            &store,
                            (number, slice.total),
                            slice.start,
                            slice.end,
                            &report,
                            &*clock,
                        );
                        tokio::select! {
                            () = reporting => {}
                            () = stop.cancelled() => {}
                        }
                    });
                }
                prepared = Some(Running {
                    number,
                    taken,
                    running,
                    presences,
                    cancel: generation_cancel,
                    watch: Some(watch),
                });
            }
            asked = async { asking.as_mut().expect("guarded").await }, if asking.is_some() => {
                asking = None;
                if let Some(coordinator) = &mut coordinator {
                    coordinator.state_mut().asked();
                }
                match asked {
                    Ok(true) => reshard::count(&stats, "requested"),
                    Ok(false) => {}
                    Err(refused) => break Stopped::RetryLater(refused.message),
                }
            }
        }
        let Some(coordinator) = &coordinator else {
            continue;
        };
        let ask = match action {
            Action::None => false,
            Action::Ask => true,
            Action::GiveUp { generation } => {
                tracing::warn!(
                    generation,
                    "Discord requires more shards than the new generation has; giving it up"
                );
                let _ = shard_tasks.spawn(coordinator.give_up(generation));
                false
            }
            Action::Discard { generation, ask } => {
                if let Some(given_up) = prepared.take_if(|prepared| prepared.number == generation) {
                    reshard::count(&stats, "aborted");
                    let _ = shard_tasks.spawn(given_up.retire());
                }
                ask
            }
            Action::LeftBehind { serving, now } => {
                break Stopped::Failed(format!(
                    "the bot's processes moved from shard generation {serving} to {now} without \
                     this proxy; restart it to join the current generation"
                ));
            }
        };
        if ask && let Some(rest) = &rest {
            asking = Some(coordinator.ask(
                Arc::clone(rest),
                Arc::clone(&clock),
                None,
                session_starts.clone(),
            ));
        }
    };
    drop((acquiring, asking, coordinator, rest));
    tracing::info!("shutting down: publishing the last events");
    stats.stop();
    cancel.cancel();
    let _ = shard_tasks.shutdown(&*clock, Duration::from_secs(10)).await;
    // The shards are closed; what they received is published, or left
    // unfinished after the grace period.
    let publishing = publishers.shutdown(&*clock, config.shutdown_grace);
    let drained = tokio::select! {
        drained = publishing => drained.is_ok(),
        () = clock.sleep(config.shutdown_grace) => false,
    };
    if !drained {
        stop_publishing.cancel();
        let _ = publishers.shutdown(&*clock, Duration::from_secs(5)).await;
    }
    // A prepared generation is saved too: if it takes over while this
    // proxy is down, the next start resumes it.
    for running in std::iter::once(current).chain(prepared) {
        let taken = running.taken;
        save(
            &taken.sessions,
            &snapshots,
            &cache,
            &taken.leases,
            &taken.slots,
            &config,
            &*clock,
        )
        .await;
        taken.leases.release().await;
    }
    stopped
}

/// A shard with the session it resumes and where it parks its session.
type Slot = (ShardId, Option<StoredSession>, SessionPark);

/// The shards of one generation whose leases the proxy holds.
pub(crate) struct Taken {
    /// The generation.
    number: u64,
    /// Its shards this proxy runs.
    shards: Shards,
    /// The sessions and leases of the generation.
    sessions: SessionStore,
    leases: Arc<ShardLeases>,
    slots: Vec<Slot>,
}

/// A shard whose session lease was lost and is back.
struct Returned {
    /// The generation.
    number: u64,
    /// The shard's place among the generation's shards.
    index: usize,
    /// The session to resume; `None` to start a new one.
    resume: Option<StoredSession>,
    /// The session epoch to count from.
    epoch: u64,
}

/// A running shard.
struct RunningShard {
    handle: control::ShardHandle,
    /// Stops the shard, leaving its session resumable in its park.
    cancel: Cancellation,
    /// Gives the last session epoch once the shard has stopped and its
    /// events are published.
    published: Option<oneshot::Receiver<u64>>,
}

/// The shards that send the workers' commands.
struct Serving {
    shards: Shards,
    handles: commands::Handles,
    /// The presences the shards identified with.
    presences: presence::Presences,
}

/// A generation of the proxy's shards that runs.
struct Running {
    number: u64,
    taken: Taken,
    /// Its shards, by number.
    running: std::collections::HashMap<u32, RunningShard>,
    /// The presences its shards identified with.
    presences: presence::Presences,
    /// Stops its shard tasks (their publishers drain).
    cancel: Cancellation,
    /// The hold and ready watch of a generation started next to another.
    watch: Option<Arc<ReadyWatch>>,
}

impl Running {
    /// What forwards the workers' commands to these shards.
    fn serving(&self) -> Serving {
        Serving {
            shards: self.taken.shards,
            handles: commands::Handles::new(
                self.running
                    .iter()
                    .map(|(shard, running)| (*shard, running.handle.clone()))
                    .collect(),
            ),
            presences: self.presences.clone(),
        }
    }

    /// Stops the generation for good: its shards close with 1000 (their
    /// sessions end), and its leases are released without saving.
    async fn retire(self) {
        for running in self.running.values() {
            running.handle.stop();
        }
        self.cancel.cancel();
        self.taken.leases.release().await;
    }
}

/// What taking a generation's leases needs.
struct Leasing {
    /// Told of every lease given up, with its generation.
    losses: mpsc::UnboundedSender<(u64, usize)>,
    sessions: SessionStore,
    snapshots: SnapshotStore,
    cache: Arc<Cache>,
    config: Arc<GatewayConfig>,
    owner: String,
    clock: Arc<dyn Clock>,
}

impl Leasing {
    /// Takes the session lease of every shard of `shards` in generation
    /// `number` (waiting while another process holds one) and reads their
    /// saved sessions: resumable ones are kept when `resume` is set, and
    /// removed otherwise (the shards of a generation being prepared start
    /// with new sessions). `None` once `stop` fired; the leases taken so
    /// far are released then.
    ///
    /// Without `resume` every lease is held at the end. With it, one may
    /// have been lost again; the losses given out tell.
    ///
    /// The leases are renewed from the moment each is taken until the
    /// sessions are saved: waiting for a later shard's lease, restoring a
    /// snapshot and the drain at shutdown may each take longer than a
    /// lease lasts.
    fn take(
        &self,
        number: u64,
        shards: Shards,
        resume: bool,
        stop: Cancellation,
    ) -> impl Future<Output = Option<Taken>> + Send + 'static {
        let sessions = self.sessions.clone().generation(number);
        let snapshots = self.snapshots.clone();
        let cache = Arc::clone(&self.cache);
        let config = Arc::clone(&self.config);
        let owner = self.owner.clone();
        let clock = Arc::clone(&self.clock);
        let losses = self.losses.clone();
        async move {
            loop {
                let losses = losses.clone();
                let on_loss: lease::LossHandler = Box::new(move |index, _| {
                    let _ = losses.send((number, index));
                });
                let leases = Arc::new(ShardLeases::start(
                    sessions.clone(),
                    SESSION_LEASE,
                    Arc::clone(&clock),
                    on_loss,
                ));
                let mut slots = Vec::new();
                for shard in shards.start..shards.end {
                    let leased =
                        lease::acquire(&sessions, shard, &owner, SESSION_LEASE, &*clock, &stop)
                            .await;
                    let Some((lease, asked)) = leased else {
                        leases.release().await;
                        return None;
                    };
                    leases.push(lease.clone(), asked);
                    // The range was checked against its total when parsed.
                    let Some(shard) = ShardId::new(shard, shards.total) else {
                        tracing::error!(
                            shard,
                            total = shards.total,
                            "a shard outside the shard count"
                        );
                        leases.release().await;
                        return None;
                    };
                    let stored = if resume {
                        resumable(
                            &sessions, &snapshots, &cache, shard, &lease, &config, &*clock,
                        )
                        .await
                    } else {
                        discard(&sessions, &snapshots, shard.number(), &lease).await;
                        None
                    };
                    slots.push((shard, stored, SessionPark::new()));
                }
                // A generation can only be prepared with every lease: one lost
                // while waiting for the others would end it for every
                // process. No shard of it runs yet, so start over instead.
                if !resume && (0..slots.len()).any(|index| leases.get(index).is_none()) {
                    tracing::warn!(
                        generation = number,
                        "lost a session lease of the new shard generation while waiting for \
                         the others; taking them again"
                    );
                    leases.release().await;
                    continue;
                }
                return Some(Taken {
                    number,
                    shards,
                    sessions,
                    leases,
                    slots,
                });
            }
        }
    }

    /// Takes the lease of the shard at `index` of `running` again after it
    /// was lost, and finds out how the shard, which has been told to stop,
    /// goes on: it resumes its own session if no other process ran the
    /// shard meanwhile, and otherwise the one the other process saved, if
    /// any. `published` completes once everything the shard had received is
    /// published. `None` once the generation is stopped.
    fn take_back(
        &self,
        running: &Running,
        index: usize,
        published: Option<oneshot::Receiver<u64>>,
    ) -> impl Future<Output = Option<Returned>> + Send + 'static {
        let sessions = running.taken.sessions.clone();
        let leases = Arc::clone(&running.taken.leases);
        let slot = running.taken.slots.get(index);
        let slot = slot.map(|(shard, _, park)| (*shard, park.clone()));
        let (number, stop) = (running.number, running.cancel.clone());
        let snapshots = self.snapshots.clone();
        let cache = Arc::clone(&self.cache);
        let config = Arc::clone(&self.config);
        let owner = self.owner.clone();
        let clock = Arc::clone(&self.clock);
        async move {
            let (shard, park) = slot?;
            let shard_number = shard.number();
            let (mut lease, mut undisturbed) =
                leases.take_back(index, shard_number, &owner, &stop).await?;
            // The publisher finishes once the store answers again. Without
            // it (a shard that never ran) no epoch was used.
            let epoch = match published {
                Some(published) => stop.run_until_cancelled(published).await?.unwrap_or(0),
                None => 0,
            };
            // Lost once more meanwhile.
            while leases.get(index).is_none() {
                let (again, alone) = leases.take_back(index, shard_number, &owner, &stop).await?;
                lease = again;
                undisturbed &= alone;
            }
            let parked = park.take();
            let epoch = epoch
                .max(parked.as_ref().map_or(0, |parked| parked.epoch()))
                .max(number * GENERATION_EPOCHS);
            let resume = if undisturbed {
                parked.and_then(|mut parked| {
                    let record = parked.record(shard, config.intents, &config.token, clock.mono());
                    resume_from(
                        &record,
                        shard,
                        config.intents,
                        &config.token,
                        clock.wall(),
                        DEFAULT_MAX_SESSION_AGE,
                    )
                    .ok()
                })
            } else {
                resumable(
                    &sessions, &snapshots, &cache, shard, &lease, &config, &*clock,
                )
                .await
            };
            tracing::info!(
                shard = shard_number,
                resuming = resume.is_some(),
                "the shard's session lease is back; starting the shard again"
            );
            Some(Returned {
                number,
                index,
                resume,
                epoch,
            })
        }
    }
}

/// Starts the shards of a generation, with their publishers.
struct Launcher {
    config: Arc<GatewayConfig>,
    url: String,
    broker: Bus,
    caches: (Arc<Cache>, Option<Arc<RedisCacheProjection>>),
    lost_guild_creates: Arc<LostGuildCreates>,
    identify: Arc<RedisIdentifyQueue>,
    max_concurrency: u16,
    session_starts: Option<Arc<SessionStartGate>>,
    clock: Arc<dyn Clock>,
    stats: Arc<GatewayStats>,
    routes: Arc<commands::Routes>,
    defer: Option<defer::DeferQueue>,
    shard_tasks: TaskTracker,
    publishers: TaskTracker,
    stop_publishing: Cancellation,
    /// Told of every shard that ended, with its generation and number.
    exits: mpsc::UnboundedSender<(u64, u32, ShardExit)>,
}

impl Launcher {
    /// Starts a shard per slot of generation `number`, until `cancel`
    /// fires, and returns their handles and the presences they identify
    /// with. `filter` sees every dispatch frame; while `hold` holds the
    /// generation, its publishers drop the events instead of publishing
    /// them.
    async fn launch(
        &self,
        number: u64,
        slots: &mut [Slot],
        filter: Arc<dyn FrameFilter>,
        hold: Option<Arc<ReadyWatch>>,
        cancel: &Cancellation,
    ) -> (
        std::collections::HashMap<u32, RunningShard>,
        presence::Presences,
    ) {
        let numbers: Vec<u32> = slots.iter().map(|(shard, ..)| shard.number()).collect();
        let presences = presence::of_shards(&self.broker, &numbers).await;
        let mut running = std::collections::HashMap::new();
        for (shard, stored, park) in slots {
            // The generations' session epochs never meet, so the positions
            // workers see do not repeat across a reshard.
            let started = self.start(
                number,
                *shard,
                stored.take(),
                number * GENERATION_EPOCHS,
                park,
                presences.get(&shard.number()).map(|payload| &**payload),
                Arc::clone(&filter),
                hold.clone(),
                cancel,
            );
            running.insert(shard.number(), started);
        }
        (running, presences)
    }

    /// Starts `shard` of generation `number` until `cancel` fires, resuming
    /// `resume` if given; the epochs of new sessions count from above
    /// `epoch_base`. It identifies with the presence `presence` and leaves
    /// its session in `park` when it stops. See [`launch`](Self::launch) for
    /// `filter` and `hold`.
    #[allow(clippy::too_many_arguments)]
    fn start(
        &self,
        number: u64,
        shard: ShardId,
        resume: Option<StoredSession>,
        epoch_base: u64,
        park: &SessionPark,
        presence: Option<&[u8]>,
        filter: Arc<dyn FrameFilter>,
        hold: Option<Arc<ReadyWatch>>,
        cancel: &Cancellation,
    ) -> RunningShard {
        let mut session = SessionConfig::new(self.config.token.clone(), shard, self.config.intents);
        session.presence = presence.and_then(BotPresence::from_payload);
        let mut options = ShardOptions::new(session, self.url.clone());
        let (handle, control) = control::channel();
        options.control = Some(control);
        options.metrics = Some(self.stats.metrics.clone());
        options.session_starts = self.session_starts.clone();
        options.max_concurrency = self.max_concurrency;
        options.filter = Some(filter);
        options.epoch_base = epoch_base;
        let session_id = resume.as_ref().map(|stored| stored.session_id.clone());
        options.resume = resume;
        options.park = Some(park.clone());
        let (events, received) = mpsc::channel(EVENT_SLOTS);
        let cancel = cancel.child();
        let run = task::run(
            options,
            Arc::clone(&self.clock),
            self.identify.clone(),
            events,
            cancel.clone(),
        );
        let exits = self.exits.clone();
        let (ended, end) = oneshot::channel::<()>();
        let _ = self.shard_tasks.spawn(async move {
            let exit = run.await;
            // First, so that the exit is never seen after the shard is back.
            let _ = exits.send((number, shard.number(), exit));
            let _ = ended.send(());
        });
        let publishing = publish::run(
            (shard.number(), shard.total()),
            received,
            self.broker.clone(),
            publish::Caches {
                cache: Arc::clone(&self.caches.0),
                projection: self.caches.1.clone(),
                lost: Arc::clone(&self.lost_guild_creates),
                metrics: self.stats.metrics.clone(),
            },
            session_id,
            Arc::clone(&self.clock),
            Arc::clone(&self.stats),
            Arc::clone(&self.routes),
            self.defer.clone(),
            hold,
            self.stop_publishing.clone(),
        );
        let (done, published) = oneshot::channel();
        let _ = self.publishers.spawn(async move {
            let epoch = publishing.await;
            // The shard has left its session in its park by then.
            let _ = end.await;
            let _ = done.send(epoch);
        });
        RunningShard {
            handle,
            cancel,
            published: Some(published),
        }
    }
}

/// Deletes the session saved for `shard` (and its snapshot) under `lease`:
/// the shards of a generation being prepared connect with new sessions.
async fn discard(sessions: &SessionStore, snapshots: &SnapshotStore, shard: u32, lease: &Lease) {
    let record = match sessions.load(shard).await {
        Ok(Some(record)) => record,
        Ok(None) => return,
        Err(error) => {
            tracing::debug!(%error, shard, "the saved session is unreadable");
            return;
        }
    };
    if let Err(error) = sessions.delete(shard, lease).await {
        tracing::warn!(%error, shard, "cannot remove the saved session");
        return;
    }
    if let Some(id) = record.snapshot
        && let Err(error) = snapshots.delete(shard, id).await
    {
        tracing::warn!(%error, shard, "cannot delete an unused cache snapshot");
    }
}

/// Starts deferring interactions no worker read within `delay` of
/// publishing (`--auto-defer-after`), in a task of `tracker` that stops
/// with `cancel`; returns the queue the publishers hand interactions to.
fn auto_defer(
    config: &GatewayConfig,
    delay: Duration,
    broker: &RedisBroker,
    clock: &Arc<dyn Clock>,
    stats: &Arc<GatewayStats>,
    tracker: &TaskTracker,
    cancel: &Cancellation,
) -> Result<defer::DeferQueue, Stopped> {
    // Interaction callbacks carry their token in the path and never the
    // bot's authorization, whatever the client holds.
    // The client's own background task is detached, as for the client of
    // GET /gateway/bot: it must not hold up the shutdown.
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _limiter) = Http::builder(config.token.clone())
        .base_url(&config.upstream)
        .build(&runtime, Arc::clone(clock))
        .map_err(|error| Stopped::Config(format!("cannot set up the REST client: {error}")))?;
    let deferrer = defer::Deferrer {
        delay,
        claims: broker.interaction_claims(),
        http,
        clock: Arc::clone(clock),
        stats: Arc::clone(&stats.defer),
    };
    let (queue, task) = deferrer.start(tracker, cancel.clone());
    let _ = tracker.spawn(task);
    tracing::info!(?delay, "deferring interactions no worker has read in time");
    Ok(queue)
}

/// The broker of `config`: Redis Streams on `store`, or NATS JetStream
/// coordinated through `store`.
async fn broker(
    config: &GatewayConfig,
    store: &RedisStore,
    clock: &Arc<dyn Clock>,
) -> Result<Bus, Stopped> {
    match &config.broker {
        BrokerChoice::Redis => {
            let mut broker = RedisBroker::new(store.clone())
                .partitions(config.partitions)
                .max_len(config.max_len);
            if let Some(keys) = config.keys.clone() {
                broker = broker.keys(keys);
            }
            Ok(Bus::Redis(broker))
        }
        BrokerChoice::Nats {
            url,
            credentials,
            tls,
            prefix,
        } => {
            let mut log = NatsLog::builder(url).prefix(prefix).max_len(config.max_len);
            if let Some(path) = credentials {
                log = log.credentials_file(path);
            }
            if let Some(tls) = tls {
                let invalid = |error| Stopped::Failed(format!("cannot use TLS for NATS: {error}"));
                let (roots, identity) = tls.read().map_err(invalid)?;
                if let Some(roots) = roots {
                    log = log.tls_roots(roots);
                }
                if let Some(identity) = identity {
                    log = log.tls_identity(identity);
                }
            }
            // The error never holds the URL, so never its password.
            let log = log
                .connect()
                .await
                .map_err(|error| Stopped::Failed(format!("cannot connect to NATS: {error}")))?;
            Ok(Bus::Log(log_broker(Arc::new(log), config, store, clock)))
        }
        BrokerChoice::Kafka {
            brokers,
            sasl,
            tls,
            prefix,
        } => {
            let mut log = KafkaLog::builder(brokers.clone())
                .prefix(prefix)
                .partitions(config.partitions);
            if let Some((mechanism, user, password)) = sasl {
                let mechanism = match mechanism {
                    KafkaSasl::Plain => SaslMechanism::Plain,
                    KafkaSasl::ScramSha256 => SaslMechanism::ScramSha256,
                    KafkaSasl::ScramSha512 => SaslMechanism::ScramSha512,
                };
                log = log.sasl(mechanism, user, password);
            }
            if let Some(tls) = tls {
                let invalid = |error| Stopped::Failed(format!("cannot use TLS for Kafka: {error}"));
                let (roots, identity) = tls.read().map_err(invalid)?;
                log = log.tls();
                if let Some(roots) = roots {
                    log = log.tls_roots(roots);
                }
                if let Some(identity) = identity {
                    log = log.tls_identity(identity);
                }
            }
            let log = log
                .connect()
                .await
                .map_err(|error| Stopped::Failed(format!("cannot connect to Kafka: {error}")))?;
            Ok(Bus::Log(log_broker(Arc::new(log), config, store, clock)))
        }
    }
}

/// Connects to the proxy's Redis server; the message of a failure otherwise.
pub(crate) async fn connect(config: &GatewayConfig) -> Result<RedisStore, String> {
    crate::redis_store(&config.redis_url, &config.prefix, &config.redis_tls).await
}

/// The log broker on `log`, coordinated through `store`.
fn log_broker(
    log: Arc<dyn PartitionLog>,
    config: &GatewayConfig,
    store: &RedisStore,
    clock: &Arc<dyn Clock>,
) -> LogBroker {
    let mut broker = LogBroker::new(log, Arc::new(store.clone()), Arc::new(store.clone()))
        .partitions(config.partitions)
        .clock(Arc::clone(clock));
    if let Some(keys) = config.keys.clone() {
        broker = broker.keys(keys);
    }
    broker
}

/// The REST client and the session start limit it read.
type Limit = (Http, GatewayBotSessionStartLimit);

/// The gateway URL, the shard range, `max_concurrency` and the session
/// start limit: from the settings with `--gateway-url` (no limit then),
/// else from `GET /gateway/bot`.
async fn gateway(
    config: &GatewayConfig,
    clock: &Arc<dyn Clock>,
) -> Result<(String, Shards, u16, Option<Limit>), Stopped> {
    if let (Some(url), Some(shards)) = (&config.gateway_url, config.shards) {
        return Ok((url.clone(), shards, config.max_concurrency, None));
    }
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _limiter) = Http::builder(config.token.clone())
        .base_url(&config.upstream)
        .build(&runtime, Arc::clone(clock))
        .map_err(|error| Stopped::Config(format!("cannot set up the REST client: {error}")))?;
    let gateway = http
        .api()
        .get_bot_gateway()
        .await
        .map_err(|error| match error {
            // discord: discord-api-docs developers/topics/
            // opcodes-and-status-codes.mdx, "HTTP Response Codes": 401,
            // the Authorization header was missing or invalid.
            HttpError::Unauthorized { .. } => Stopped::Config(format!(
                "Discord rejected the bot token (401 from GET /gateway/bot): {}",
                FatalReason::TokenInvalid.advice()
            )),
            error => Stopped::Failed(format!("cannot read GET /gateway/bot: {error}")),
        })?;
    // discord: developers/events/gateway.mdx, "Get Gateway Bot": the recommended
    // shard count and `session_start_limit.max_concurrency`.
    let total = u32::try_from(gateway.shards.max(1)).unwrap_or(1);
    let shards = config.shards.unwrap_or(Shards {
        start: 0,
        end: total,
        total,
    });
    let max_concurrency =
        u16::try_from(gateway.session_start_limit.max_concurrency.max(1)).unwrap_or(u16::MAX);
    Ok((
        gateway.url.to_string(),
        shards,
        max_concurrency,
        Some((http, gateway.session_start_limit)),
    ))
}

/// Why the partition count could not be recorded. A restart may help: the
/// proxies with the other count may be on their way out.
fn partitions_failed(error: &rda_store::StoreError) -> String {
    format!("cannot use this partition count: {error}")
}

/// Records the partition count again and again while the proxy runs. Returns
/// only when another proxy of the bot started with another count, which can
/// happen after the store lost the record.
async fn keep_partitions(broker: Bus, clock: Arc<dyn Clock>) -> rda_store::StoreError {
    loop {
        clock.sleep(COUNT_TTL / 3).await;
        match broker.announce_partitions().await {
            Err(error) if !is_passing(&error) => return error,
            Err(error) => tracing::warn!(%error, "cannot record the partition count; retrying"),
            Ok(()) => {}
        }
    }
}

/// The name this process holds leases under. Random, because processes in
/// containers often have the same ID, and two of them may start in the same
/// millisecond.
fn owner() -> Result<String, rda_rt::crypto::RandomError> {
    let mut random = [0; 8];
    rda_rt::crypto::fill_random(&mut random)?;
    Ok(format!(
        "rda-proxy-{}-{:016x}",
        std::process::id(),
        u64::from_be_bytes(random)
    ))
}

/// Announces the shard count to the workers, then reads their commands and
/// sends them on the shards, until `cancel` fires. Shards the count adds get
/// the presence of the others. Retries while Redis fails.
async fn forward_commands(
    broker: Bus,
    serving: Serving,
    routes: Arc<commands::Routes>,
    clock: Arc<dyn Clock>,
    stats: Arc<GatewayStats>,
    cancel: Cancellation,
) {
    let Serving {
        shards,
        handles,
        presences,
    } = serving;
    let (reader, missed) = loop {
        let started = async {
            presence::keep(&broker, shards.total).await?;
            broker.announce_shards(shards.total).await?;
            let owned = shards.start..shards.end;
            let reader = broker.command_reader(owned.clone()).await?;
            // Read after the reader is there: a presence set from now on
            // reaches it.
            let missed = presence::missed(&broker, owned, &presences).await?;
            Ok::<_, rda_store::StoreError>((reader, missed))
        };
        let result = tokio::select! {
            () = cancel.cancelled() => return,
            result = started => result,
        };
        match result {
            Ok(started) => break started,
            Err(error) => {
                tracing::warn!(%error, "cannot set up the worker command streams; retrying");
            }
        }
        tokio::select! {
            () = cancel.cancelled() => return,
            () = clock.sleep(Duration::from_secs(1)) => {}
        }
    };
    let sources = commands::Sources {
        reader,
        first: missed,
        broker,
        presences,
    };
    commands::run(sources, handles, routes, clock, stats, cancel).await;
}

/// The saved session of `shard`, if it can be resumed; its cache snapshot
/// is loaded into `cache` then. Without a loadable snapshot the session is
/// not resumed: a resumed session gets no `GUILD_CREATE`, so the cache
/// would stay without the shard's guilds.
///
/// The record and its snapshot are used at most once: both are deleted
/// here (the record under `lease`), so a crash later in this run cannot
/// resume from the old watermark and no snapshot stays behind.
async fn resumable(
    sessions: &SessionStore,
    snapshots: &SnapshotStore,
    cache: &Arc<Cache>,
    shard: ShardId,
    lease: &Lease,
    config: &GatewayConfig,
    clock: &dyn Clock,
) -> Option<StoredSession> {
    let record = match sessions.load(shard.number()).await {
        Ok(record) => record?,
        Err(error) => {
            tracing::warn!(%error, shard = shard.number(), "cannot read the saved session; identifying");
            return None;
        }
    };
    let removed = sessions.delete(shard.number(), lease).await;
    if let Err(error) = &removed {
        tracing::warn!(%error, shard = shard.number(), "cannot remove the saved session");
    }
    let eligible = match removed {
        Ok(_) => resume_from(
            &record,
            shard,
            config.intents,
            &config.token,
            clock.wall(),
            DEFAULT_MAX_SESSION_AGE,
        )
        .map_err(|reason| reason.to_string()),
        Err(_) => Err("the saved session could not be removed".to_owned()),
    };
    let restored = match (&eligible, record.snapshot) {
        (Err(_), _) => Ok(()),
        (Ok(_), None) => Err("the session has no cache snapshot".to_owned()),
        (Ok(_), Some(id)) => restore(snapshots, cache, shard, id).await,
    };
    if let Some(id) = record.snapshot
        && let Err(error) = snapshots.delete(shard.number(), id).await
    {
        tracing::warn!(%error, shard = shard.number(), "cannot delete the used cache snapshot");
    }
    match eligible.and_then(|stored| restored.map(|()| stored)) {
        Ok(stored) => {
            tracing::info!(
                shard = shard.number(),
                seq = stored.seq,
                "resuming the saved session"
            );
            Some(stored)
        }
        Err(reason) => {
            tracing::info!(shard = shard.number(), %reason, "the saved session cannot be resumed; identifying");
            None
        }
    }
}

/// Loads cache snapshot `id` of `shard` into `cache`.
async fn restore(
    snapshots: &SnapshotStore,
    cache: &Arc<Cache>,
    shard: ShardId,
    id: u64,
) -> Result<(), String> {
    let bytes = match snapshots.get(shard.number(), id).await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err("the cache snapshot is gone".to_owned()),
        Err(error) => return Err(format!("the cache snapshot is unreadable: {error}")),
    };
    let cache = Arc::clone(cache);
    let report =
        tokio::task::spawn_blocking(move || cache.restore(&bytes, shard.number(), shard.total()))
            .await
            .map_err(|error| format!("restoring the cache snapshot failed: {error}"))?
            .map_err(|error| error.to_string())?;
    tracing::info!(
        shard = shard.number(),
        guilds = report.guilds,
        "restored the cache from the snapshot"
    );
    Ok(())
}

/// Saves the parked session of every shard that still holds its lease,
/// with its watermark and a snapshot of the shard's guilds. The publishers
/// have stopped, so the cache holds exactly the events up to the
/// watermark. `held` is in the order the leases were taken.
async fn save(
    sessions: &SessionStore,
    snapshots: &SnapshotStore,
    cache: &Arc<Cache>,
    leases: &ShardLeases,
    held: &[(ShardId, Option<StoredSession>, SessionPark)],
    config: &GatewayConfig,
    clock: &dyn Clock,
) {
    for (index, (shard, _, park)) in held.iter().enumerate() {
        let Some(mut parked) = park.take() else {
            continue;
        };
        // Renewed once more right before the writes, so the lease surely
        // stays ours while the snapshot is written; a shard whose lease
        // was given up may run in another process by now.
        let Some(lease) = leases.confirm(index).await else {
            continue;
        };
        let mut record = parked.record(*shard, config.intents, &config.token, clock.mono());
        let snapshot = cache.snapshot(shard.number(), shard.total());
        let bytes = match tokio::task::spawn_blocking(move || snapshot.encode()).await {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(%error, shard = shard.number(), "cannot encode the cache snapshot; not saving the session");
                continue;
            }
        };
        match snapshots
            .put(shard.number(), &bytes, DEFAULT_MAX_SESSION_AGE)
            .await
        {
            Ok(id) => record.snapshot = Some(id),
            Err(error) => {
                // Without its snapshot the session cannot be resumed.
                tracing::warn!(%error, shard = shard.number(), "cannot save the cache snapshot; not saving the session");
                continue;
            }
        }
        match sessions
            .save(&mut record, &lease, DEFAULT_MAX_SESSION_AGE)
            .await
        {
            Ok(()) => tracing::info!(
                shard = shard.number(),
                watermark = record.watermark_seq,
                "saved the session for the next start"
            ),
            Err(error) => {
                tracing::warn!(%error, shard = shard.number(), "cannot save the session");
                // No record points at the snapshot: nothing would read or
                // delete it before it expires.
                if let Some(id) = record.snapshot
                    && let Err(error) = snapshots.delete(shard.number(), id).await
                {
                    tracing::warn!(%error, shard = shard.number(), "cannot delete the unused cache snapshot");
                }
            }
        }
    }
}

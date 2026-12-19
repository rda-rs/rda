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

mod bus;
mod commands;
pub(crate) mod config;
mod defer;
pub(crate) mod health;
mod leases;
mod publish;
mod starts;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod workers;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::{Clock, Mono};
use rda_cache::Cache;
use rda_gateway::persist::{DEFAULT_MAX_SESSION_AGE, SessionPark, StoredSession, resume_from};
use rda_gateway::pipeline::lost_guilds::LostGuildCreates;
use rda_gateway::shard::command::BotPresence;
use rda_gateway::shard::control;
use rda_gateway::shard::session::{SessionConfig, ShardId};
use rda_gateway::shard::task::{self, ShardOptions};
use rda_gateway::source::log::{LogBroker, PartitionLog};
use rda_http::client::Http;
use rda_kafka::{KafkaLog, SaslMechanism};
use rda_model::gateway::GatewayBotSessionStartLimit;
use rda_nats::NatsLog;
use rda_redis::broker::RedisBroker;
use rda_redis::{RedisCacheProjection, RedisIdentifyQueue, RedisStore};
use rda_rt::tokio::{Cancellation, TaskTracker, TokioRuntime};
use rda_store::Lease;
use rda_store::identify::SessionStartLedger;
use rda_store::session::{SessionStore, SnapshotStore};
use tokio::sync::mpsc;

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
    /// not help.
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
pub(crate) async fn run(
    config: GatewayConfig,
    cache: Arc<Cache>,
    clock: Arc<dyn Clock>,
    stats: Arc<GatewayStats>,
    signal: impl Future<Output = ()>,
) -> Stopped {
    let store = match RedisStore::builder(&config.redis_url)
        .prefix(&config.prefix)
        .connect()
        .await
    {
        Ok(store) => store,
        // The error never holds the URL, so never its password.
        Err(error) => return Stopped::Failed(format!("cannot connect to Redis: {error}")),
    };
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
    let broker = match broker(&config, &store, &clock).await {
        Ok(broker) => broker,
        Err(stopped) => return stopped,
    };
    let (url, shards, max_concurrency, limit) = match gateway(&config, &clock).await {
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
    let sessions = SessionStore::new(Arc::new(store.clone()), Arc::new(store.clone()));
    let snapshots = SnapshotStore::new(Arc::new(store.clone()));
    let owner = format!(
        "rda-proxy-{}-{}",
        std::process::id(),
        clock.wall().as_unix_millis()
    );
    let mut signal = std::pin::pin!(signal);
    // Renewed from the moment each is taken until the sessions are saved:
    // waiting here for a later shard's lease, restoring a snapshot and the
    // drain at shutdown may each take longer than a lease lasts.
    let leases = ShardLeases::start(sessions.clone(), SESSION_LEASE, Arc::clone(&clock));
    let mut held = Vec::new();
    for number in shards.start..shards.end {
        let leased = tokio::select! {
            leased = lease(&sessions, number, &owner, &*clock) => Some(leased),
            () = &mut signal => None,
        };
        let Some((lease, asked)) = leased else {
            leases.release().await;
            return Stopped::Clean;
        };
        leases.push(lease.clone(), asked);
        let shard = ShardId {
            number,
            total: shards.total,
        };
        let stored = resumable(
            &sessions, &snapshots, &cache, shard, &lease, &config, &*clock,
        )
        .await;
        held.push((shard, stored, SessionPark::new()));
    }
    // Without GET /gateway/bot (`--gateway-url`) there is no limit to count.
    let session_starts = match limit {
        Some((http, limit)) => {
            let gate = starts::gate(
                &limit,
                http,
                Arc::clone(&clock),
                shards.total,
                &config,
                stats.shard_metrics.clone(),
            )
            // Every proxy of the bot counts its starts in Redis.
            .ledger(SessionStartLedger::new(Arc::new(store.clone())));
            // Discord's answer just read counts every process's starts so far.
            gate.publish(&limit).await;
            Some(Arc::new(gate))
        }
        None => None,
    };
    if let Some(gate) = &session_starts {
        // Resumed sessions take no start.
        let identifying = held
            .iter()
            .filter(|(_, stored, _)| stored.is_none())
            .count();
        let identifying = u32::try_from(identifying).unwrap_or(u32::MAX);
        if let Err(stopped) = starts::check_startup(gate, identifying) {
            leases.release().await;
            return stopped;
        }
    }
    let identify = Arc::new(RedisIdentifyQueue::new(
        store.clone(),
        Arc::clone(&clock),
        max_concurrency,
    ));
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
                    leases.release().await;
                    return stopped;
                }
            }
        }
        _ => None,
    };
    // One count for all shards: a guild keeps its count whichever shard
    // reports it.
    let lost_guild_creates = Arc::new(LostGuildCreates::new());
    let mut handles = std::collections::HashMap::new();
    for (shard, stored, park) in &mut held {
        let mut session = SessionConfig::new(config.token.clone(), *shard, config.intents);
        session.presence = last_presence(&broker, shard.number).await;
        let mut options = ShardOptions::new(session, url.clone());
        let (handle, control) = control::channel();
        options.control = Some(control);
        options.metrics = Some(stats.shard_metrics.clone());
        options.session_starts = session_starts.clone();
        handles.insert(shard.number, handle);
        stats.add_shard(shard.number);
        let session_id = stored.as_ref().map(|stored| stored.session_id.clone());
        options.resume = stored.take();
        options.park = Some(park.clone());
        let (events, received) = mpsc::channel(EVENT_SLOTS);
        let run = task::run(
            options,
            Arc::clone(&clock),
            identify.clone(),
            events,
            cancel.clone(),
        );
        let exits = exits.clone();
        let _ = shard_tasks.spawn(async move {
            let _ = exits.send(run.await);
        });
        let _ = publishers.spawn(publish::run(
            (shard.number, shard.total),
            received,
            broker.clone(),
            publish::Caches {
                cache: Arc::clone(&cache),
                projection: projection.clone(),
                lost: Arc::clone(&lost_guild_creates),
                metrics: stats.shard_metrics.clone(),
            },
            session_id,
            Arc::clone(&clock),
            Arc::clone(&stats),
            Arc::clone(&routes),
            defer.clone(),
            stop_publishing.clone(),
        ));
    }
    drop(exits);
    if let Some(gate) = session_starts {
        let stop = cancel.clone();
        let _ = shard_tasks.spawn(async move { gate.run_refresh(stop.cancelled()).await });
    }
    let _ = shard_tasks.spawn(forward_commands(
        broker.clone(),
        shards,
        handles,
        routes,
        Arc::clone(&clock),
        Arc::clone(&stats),
        cancel.clone(),
    ));
    tracing::info!(%shards, partitions = config.partitions, "rda-proxy gateway is running");
    let stopped = tokio::select! {
        () = &mut signal => Stopped::Clean,
        exit = exited.recv() => starts::stopped_by(exit),
        () = leases.lost() => Stopped::Failed(
            "lost a shard's session lease: it expired or another process took it".to_owned(),
        ),
    };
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
    save(
        &sessions, &snapshots, &cache, &leases, &held, &config, &*clock,
    )
    .await;
    leases.release().await;
    stopped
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
            stream,
            subject,
        } => {
            let mut log = NatsLog::builder(url)
                .stream(stream)
                .subject(subject)
                .max_len(config.max_len);
            if let Some(path) = credentials {
                log = log.credentials_file(path);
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
            prefix,
        } => {
            let mut log = KafkaLog::builder(brokers.clone())
                .prefix(prefix)
                .partitions(config.partitions)
                .clock(Arc::clone(clock));
            if let Some((mechanism, user, password)) = sasl {
                let mechanism = match mechanism {
                    KafkaSasl::Plain => SaslMechanism::Plain,
                    KafkaSasl::ScramSha256 => SaslMechanism::ScramSha256,
                    KafkaSasl::ScramSha512 => SaslMechanism::ScramSha512,
                };
                log = log.sasl(mechanism, user, password);
            }
            let log = log
                .connect()
                .await
                .map_err(|error| Stopped::Failed(format!("cannot connect to Kafka: {error}")))?;
            Ok(Bus::Log(log_broker(Arc::new(log), config, store, clock)))
        }
    }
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
        .map_err(|error| Stopped::Failed(format!("cannot read GET /gateway/bot: {error}")))?;
    // discord: topics/gateway.mdx, "Get Gateway Bot": the recommended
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

/// The presence a worker last set for shard `number`, for the shard to
/// identify with; none when there is none or Redis fails.
async fn last_presence(broker: &Bus, number: u32) -> Option<BotPresence> {
    match broker.last_presence(number).await {
        Ok(command) => command.and_then(|command| BotPresence::from_payload(&command.payload)),
        Err(error) => {
            tracing::warn!(%error, shard = number, "cannot read the shard's last presence");
            None
        }
    }
}

/// Announces the shard count to the workers, then reads their commands and
/// sends them on the shards, until `cancel` fires. Retries while Redis
/// fails.
async fn forward_commands(
    broker: Bus,
    shards: Shards,
    handles: std::collections::HashMap<u32, rda_gateway::shard::control::ShardHandle>,
    routes: Arc<commands::Routes>,
    clock: Arc<dyn Clock>,
    stats: Arc<GatewayStats>,
    cancel: Cancellation,
) {
    let reader = loop {
        let started = async {
            broker.announce_shards(shards.total).await?;
            broker.command_reader(shards.start..shards.end).await
        };
        let result = tokio::select! {
            () = cancel.cancelled() => return,
            result = started => result,
        };
        match result {
            Ok(reader) => break reader,
            Err(error) => {
                tracing::warn!(%error, "cannot set up the worker command streams; retrying");
            }
        }
        tokio::select! {
            () = cancel.cancelled() => return,
            () = clock.sleep(Duration::from_secs(1)) => {}
        }
    };
    commands::run(reader, handles, routes, clock, stats, cancel).await;
}

/// Takes the session lease of shard `number`, waiting while another
/// process holds it and retrying while Redis fails; returns it with the
/// time it was asked for, from when it surely lasts its TTL.
async fn lease(
    sessions: &SessionStore,
    number: u32,
    owner: &str,
    clock: &dyn Clock,
) -> (Lease, Mono) {
    let mut warned = false;
    loop {
        let asked = clock.mono();
        match sessions.acquire(number, owner, SESSION_LEASE).await {
            Ok(Some(lease)) => return (lease, asked),
            Ok(None) if !warned => {
                tracing::warn!(
                    shard = number,
                    "another process runs this shard; waiting for its lease"
                );
                warned = true;
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, shard = number, "cannot take the shard's lease; retrying")
            }
        }
        clock.sleep(Duration::from_secs(1)).await;
    }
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
    let record = match sessions.load(shard.number).await {
        Ok(record) => record?,
        Err(error) => {
            tracing::warn!(%error, shard = shard.number, "cannot read the saved session; identifying");
            return None;
        }
    };
    let removed = sessions.delete(shard.number, lease).await;
    if let Err(error) = &removed {
        tracing::warn!(%error, shard = shard.number, "cannot remove the saved session");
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
        && let Err(error) = snapshots.delete(shard.number, id).await
    {
        tracing::warn!(%error, shard = shard.number, "cannot delete the used cache snapshot");
    }
    match eligible.and_then(|stored| restored.map(|()| stored)) {
        Ok(stored) => {
            tracing::info!(
                shard = shard.number,
                seq = stored.seq,
                "resuming the saved session"
            );
            Some(stored)
        }
        Err(reason) => {
            tracing::info!(shard = shard.number, %reason, "the saved session cannot be resumed; identifying");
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
    let bytes = match snapshots.get(shard.number, id).await {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err("the cache snapshot is gone".to_owned()),
        Err(error) => return Err(format!("the cache snapshot is unreadable: {error}")),
    };
    let cache = Arc::clone(cache);
    let report =
        tokio::task::spawn_blocking(move || cache.restore(&bytes, shard.number, shard.total))
            .await
            .map_err(|error| format!("restoring the cache snapshot failed: {error}"))?
            .map_err(|error| error.to_string())?;
    tracing::info!(
        shard = shard.number,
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
        let snapshot = cache.snapshot(shard.number, shard.total);
        let bytes = match tokio::task::spawn_blocking(move || snapshot.encode()).await {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(%error, shard = shard.number, "cannot encode the cache snapshot; not saving the session");
                continue;
            }
        };
        match snapshots
            .put(shard.number, &bytes, DEFAULT_MAX_SESSION_AGE)
            .await
        {
            Ok(id) => record.snapshot = Some(id),
            Err(error) => {
                // Without its snapshot the session cannot be resumed.
                tracing::warn!(%error, shard = shard.number, "cannot save the cache snapshot; not saving the session");
                continue;
            }
        }
        match sessions
            .save(&mut record, &lease, DEFAULT_MAX_SESSION_AGE)
            .await
        {
            Ok(()) => tracing::info!(
                shard = shard.number,
                watermark = record.watermark_seq,
                "saved the session for the next start"
            ),
            Err(error) => {
                tracing::warn!(%error, shard = shard.number, "cannot save the session");
                // No record points at the snapshot: nothing would read or
                // delete it before it expires.
                if let Some(id) = record.snapshot
                    && let Err(error) = snapshots.delete(shard.number, id).await
                {
                    tracing::warn!(%error, shard = shard.number, "cannot delete the unused cache snapshot");
                }
            }
        }
    }
}

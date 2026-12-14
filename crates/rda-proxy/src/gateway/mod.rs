//! `rda-proxy gateway`: runs a range of shards and publishes their
//! dispatches to the Redis broker, where worker processes consume them.
//!
//! The proxy keeps no cache: an event's partition comes from its own
//! payload (guild, then DM channel, then shard). Its shards' watermark is
//! the publish acknowledgement, so on a graceful stop it closes the
//! sessions resumably (code 4000) and saves them, with the watermark, in
//! the Redis session store; the next start resumes them and Discord
//! replays everything after the watermark. A session lease per shard keeps
//! two proxies from running the same shard.
//!
//! Workers send gateway commands (presence, voice state, member requests)
//! back through the broker's per-shard command streams; the proxy sends
//! them on its shards (see [`commands`]).

mod commands;
pub(crate) mod config;
pub(crate) mod health;
mod publish;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod workers;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Clock;
use rda_gateway::persist::{DEFAULT_MAX_SESSION_AGE, SessionPark, StoredSession, resume_from};
use rda_gateway::shard::command::BotPresence;
use rda_gateway::shard::control;
use rda_gateway::shard::session::{SessionConfig, ShardId};
use rda_gateway::shard::task::{self, ShardExit, ShardOptions};
use rda_http::client::Http;
use rda_redis::broker::RedisBroker;
use rda_redis::{RedisIdentifyQueue, RedisStore};
use rda_rt::tokio::{Cancellation, TaskTracker, TokioRuntime};
use rda_store::Lease;
use rda_store::session::SessionStore;
use tokio::sync::mpsc;

pub(crate) use self::config::GatewayConfig;
use self::config::Shards;
pub(crate) use self::health::{GatewayManagement, GatewayStats};

/// How long a shard's session lease lasts without renewal; it is renewed
/// every third of it.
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
}

/// Runs the gateway proxy until `signal` completes or a shard stops for
/// good.
pub(crate) async fn run(
    config: GatewayConfig,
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
    let mut broker = RedisBroker::new(store.clone())
        .partitions(config.partitions)
        .max_len(config.max_len);
    if let Some(keys) = config.keys.clone() {
        broker = broker.keys(keys);
    }
    let (url, shards, max_concurrency) = match gateway(&config, &clock).await {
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
    let owner = format!(
        "rda-proxy-{}-{}",
        std::process::id(),
        clock.wall().as_unix_millis()
    );
    let mut signal = std::pin::pin!(signal);
    let mut held = Vec::new();
    for number in shards.start..shards.end {
        let leased = tokio::select! {
            leased = lease(&sessions, number, &owner, &*clock) => Some(leased),
            () = &mut signal => None,
        };
        let Some(lease) = leased else {
            release(&sessions, held).await;
            return Stopped::Clean;
        };
        let shard = ShardId {
            number,
            total: shards.total,
        };
        let stored = resumable(&sessions, shard, &config, &*clock).await;
        held.push((shard, lease, stored, SessionPark::new()));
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
    let mut handles = std::collections::HashMap::new();
    for (shard, _, stored, park) in &mut held {
        let mut session = SessionConfig::new(config.token.clone(), *shard, config.intents);
        session.presence = last_presence(&broker, shard.number).await;
        let mut options = ShardOptions::new(session, url.clone());
        let (handle, control) = control::channel();
        options.control = Some(control);
        options.metrics = Some(stats.shard_metrics.clone());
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
            shard.number,
            received,
            broker.clone(),
            session_id,
            Arc::clone(&clock),
            Arc::clone(&stats),
            Arc::clone(&routes),
            stop_publishing.clone(),
        ));
    }
    drop(exits);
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
    let leases: Vec<Lease> = held.iter().map(|(_, lease, ..)| lease.clone()).collect();
    let stopped = tokio::select! {
        () = &mut signal => Stopped::Clean,
        exit = exited.recv() => match exit {
            Some(ShardExit::Fatal(reason)) => {
                Stopped::Config(format!("a shard stopped for good: {reason}"))
            }
            _ => Stopped::Failed("a shard stopped unexpectedly".to_owned()),
        },
        () = renew(&sessions, leases, &*clock) => {
            Stopped::Failed("lost a shard's session lease to another process".to_owned())
        }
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
    save(&sessions, &mut held, &config, &*clock).await;
    release(&sessions, held).await;
    stopped
}

/// The gateway URL, the shard range and `max_concurrency`: from the
/// settings with `--gateway-url`, else from `GET /gateway/bot`.
async fn gateway(
    config: &GatewayConfig,
    clock: &Arc<dyn Clock>,
) -> Result<(String, Shards, u16), Stopped> {
    if let (Some(url), Some(shards)) = (&config.gateway_url, config.shards) {
        return Ok((url.clone(), shards, config.max_concurrency));
    }
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _limiter) = Http::builder(config.token.clone())
        .base_url(&config.upstream)
        .build(&runtime, Arc::clone(clock))
        .map_err(|error| Stopped::Config(format!("cannot set up the REST client: {error}")))?;
    let gateway = http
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
    Ok((gateway.url.to_string(), shards, max_concurrency))
}

/// The presence a worker last set for shard `number`, for the shard to
/// identify with; none when there is none or Redis fails.
async fn last_presence(broker: &RedisBroker, number: u32) -> Option<BotPresence> {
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
    broker: RedisBroker,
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
/// process holds it and retrying while Redis fails.
async fn lease(sessions: &SessionStore, number: u32, owner: &str, clock: &dyn Clock) -> Lease {
    let mut warned = false;
    loop {
        match sessions.acquire(number, owner, SESSION_LEASE).await {
            Ok(Some(lease)) => return lease,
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

/// The saved session of `shard`, if it can be resumed.
async fn resumable(
    sessions: &SessionStore,
    shard: ShardId,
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
    match resume_from(
        &record,
        shard,
        config.intents,
        &config.token,
        clock.wall(),
        DEFAULT_MAX_SESSION_AGE,
    ) {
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

/// Renews the session leases until one is lost; returns then.
async fn renew(sessions: &SessionStore, mut leases: Vec<Lease>, clock: &dyn Clock) {
    loop {
        clock.sleep(SESSION_LEASE / 3).await;
        for lease in &mut leases {
            match sessions.renew(lease, SESSION_LEASE).await {
                Ok(renewed) => *lease = renewed,
                Err(error) if error.kind() == rda_store::StoreErrorKind::Conflict => {
                    tracing::error!(%error, "lost a shard's session lease");
                    return;
                }
                Err(error) => tracing::warn!(%error, "cannot renew a session lease; retrying"),
            }
        }
    }
}

/// Saves the parked session of every shard with its watermark.
async fn save(
    sessions: &SessionStore,
    held: &mut [(ShardId, Lease, Option<StoredSession>, SessionPark)],
    config: &GatewayConfig,
    clock: &dyn Clock,
) {
    for (shard, lease, _, park) in held {
        let Some(mut parked) = park.take() else {
            continue;
        };
        let mut record = parked.record(
            *shard,
            config.intents,
            &config.token,
            clock.wall(),
            clock.mono(),
        );
        match sessions
            .save(&mut record, lease, DEFAULT_MAX_SESSION_AGE)
            .await
        {
            Ok(()) => tracing::info!(
                shard = shard.number,
                watermark = record.watermark_seq,
                "saved the session for the next start"
            ),
            Err(error) => tracing::warn!(%error, shard = shard.number, "cannot save the session"),
        }
    }
}

/// Releases the session leases, so the next process starts at once.
async fn release(
    sessions: &SessionStore,
    held: Vec<(ShardId, Lease, Option<StoredSession>, SessionPark)>,
) {
    for (shard, lease, ..) in held {
        if let Err(error) = sessions.release(&lease).await {
            tracing::warn!(%error, shard = shard.number, "cannot release the session lease");
        }
    }
}

//! Worker mode: a client that takes its events from an external source
//! (features `redis-broker`, `nats`, `kafka`, `unstable-event-source`) instead of
//! running shards.

use std::sync::Arc;

use rda_base::time::Clock;
use rda_gateway::dispatch::Dispatch;
use rda_gateway::pipeline::process::{self, Stages};
use rda_gateway::shard::control::ShardHandle;
use rda_gateway::shard::interaction::InteractionSender;
use rda_gateway::source::command::{CommandSink, remote_shards};
use rda_gateway::source::router::{self, Router};
use rda_gateway::source::{EventSource, SourceError};
use rda_rt::tokio::{Cancellation, TaskTracker};
use tokio::sync::{mpsc, oneshot};

use super::ClientBuilder;

/// Makes the event source of one run.
pub(crate) type SourceFactory = Arc<dyn Fn() -> Box<dyn EventSource> + Send + Sync>;

/// Installs the handles of the gateway processes' shards in the client.
/// Called again when the gateway processes reshard.
pub(crate) type InstallShards = Box<dyn Fn(Vec<ShardHandle>) + Send>;

/// How often a worker asks the broker for the shard count until a gateway
/// process announced it.
const SHARD_COUNT_POLL: std::time::Duration = std::time::Duration::from_secs(1);

/// How often a worker checks whether the gateway processes announced a new
/// shard count (they reshard together, see the deployment guide).
const SHARD_COUNT_RECHECK: std::time::Duration = std::time::Duration::from_secs(5);

impl ClientBuilder {
    /// Takes the client's events from `source` instead of connecting
    /// shards: the client becomes a *worker* of a split deployment, where
    /// gateway processes (such as `rda-proxy gateway`) run the shards and
    /// publish their events to a broker. `source` comes from
    /// [`Broker`](crate::broker::Broker): `Broker::redis` (feature
    /// `redis-broker`), `Broker::nats` (feature `nats`) or `Broker::kafka`
    /// (feature `kafka`).
    ///
    /// Everything else stays as it is: handlers, commands, components,
    /// waits and the cache see the same events in the same order per guild,
    /// and REST calls go to Discord (or the REST proxy) as usual. A worker
    /// acknowledges an event to its source only after every handler is
    /// done with it, so an event a crashed worker was handling is delivered
    /// again, to it or another worker.
    ///
    /// Gateway commands work as well (every broker RDA ships carries them
    /// back to the gateway processes): [`Client::set_presence`](crate::client::Client::set_presence),
    /// [`Client::request_members`](crate::client::Client::request_members) and
    /// voice joins are published to the shard's command stream, and the
    /// gateway process sends them within the shard's outgoing limit. They
    /// complete once the broker stored them, not when the shard sent them,
    /// and they fail as "shard not running" until the worker learned the
    /// shard count from the broker (moments after it starts). The answers
    /// arrive as events: the chunks of a member request come to the worker
    /// that asked, voice events to the worker that holds the guild (so
    /// voice is driven from the worker that holds the guild: it is the one
    /// that receives the guild's interactions and commands anyway). A
    /// presence set with [`presence`](Self::presence) is not used, as the
    /// gateway processes identify. A [`Sharding::range`](super::Sharding::range) cannot be
    /// combined with a source. Each run takes a fresh clone of `source`.
    ///
    /// With the feature `redis-broker`, the Redis broker:
    ///
    /// ```no_run
    /// use rda::broker::Broker;
    /// use rda::prelude::*;
    ///
    /// # #[cfg(feature = "redis-broker")]
    /// # async fn run(token: rda::model::secret::Token) -> rda::Result {
    /// Client::builder(token)
    ///     .source(Broker::redis("redis://127.0.0.1:6379").group("bot").partitions(256))
    ///     .run()
    ///     .await
    /// # }
    /// ```
    ///
    /// On the Redis broker, the worker also takes each interaction's claim
    /// before its initial response and publishes which interactions the
    /// gateway proxy may defer, for a proxy started with
    /// `--auto-defer-after`; see the [`broker`](crate::broker#interactions-deferred-by-the-gateway-proxy)
    /// module.
    pub fn source<S: crate::broker::Source>(mut self, source: S) -> Self {
        #[cfg(feature = "redis-broker")]
        {
            self.settings.claim_link = (&source as &dyn std::any::Any)
                .downcast_ref::<crate::broker::RedisSource>()
                .map(crate::broker::RedisSource::claim_link);
        }
        self.settings.source = Some(Arc::new(move || {
            crate::broker::sealed::Sealed::event_source(&source)
        }));
        self
    }
}

/// Starts routing the events of `make`'s source into processing tasks, one
/// per shard the events come from, each handing its events to `executor`
/// (or dropping them when there is none) and running `stages`. When the
/// source carries gateway commands, `install` gets the shard handles once
/// the shard count is known. The source gets `cache`, the client's cache,
/// if any. Returns the source's result once it stops.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start(
    make: &SourceFactory,
    #[cfg(feature = "cache")] cache: Option<Arc<rda_cache::Cache>>,
    executor: Option<Arc<dyn Dispatch>>,
    stages: impl Fn() -> Stages + Send + 'static,
    interactions: InteractionSender,
    install: InstallShards,
    clock: &Arc<dyn Clock>,
    tracker: &TaskTracker,
    cancel: &Cancellation,
) -> oneshot::Receiver<Result<(), SourceError>> {
    #[cfg_attr(not(feature = "cache"), allow(unused_mut))]
    let mut source = make();
    #[cfg(feature = "cache")]
    if let Some(cache) = cache {
        source.cache(cache);
    }
    if let Some(sink) = source.commands() {
        // Tracked: shutdown waits for it.
        let _ = tracker.spawn(forward_commands(
            sink,
            install,
            Arc::clone(clock),
            cancel.clone(),
        ));
    }
    let start = {
        let (clock, tracker, cancel) = (Arc::clone(clock), tracker.clone(), cancel.clone());
        move |shard: u32| {
            let (events, mut received) = mpsc::channel(super::EVENT_SLOTS);
            match &executor {
                Some(executor) => {
                    // Tracked: shutdown waits for it.
                    let _ = tracker.spawn(process::run(
                        shard,
                        received,
                        Arc::clone(executor),
                        stages(),
                        Arc::clone(&clock),
                        cancel.clone(),
                    ));
                }
                None => {
                    // No event handlers: complete every event at once.
                    let _ = tracker.spawn(async move { while received.recv().await.is_some() {} });
                }
            }
            events
        }
    };
    let routing = router::run(
        source,
        Router::new(Box::new(start)).interactions(interactions),
        Arc::clone(clock),
        cancel.clone(),
    );
    let (done, result) = oneshot::channel();
    // Tracked: shutdown waits for it, so the source hands its partitions
    // over before the client stops.
    let _ = tracker.spawn(async move {
        let _ = done.send(routing.await);
    });
    result
}

/// Waits until the broker knows the shard count, installs a handle per
/// shard whose commands go to `sink`, and forwards them until `cancel`
/// fires. When the gateway processes announce a new shard count (after a
/// reshard), the handles are replaced by ones for the new count, so a
/// guild's commands go to the shard that serves it now.
async fn forward_commands(
    sink: Arc<dyn CommandSink>,
    install: InstallShards,
    clock: Arc<dyn Clock>,
    cancel: Cancellation,
) {
    let total = loop {
        let count = tokio::select! {
            () = cancel.cancelled() => return,
            count = sink.shard_count() => count,
        };
        if let Some(total) = count {
            break total;
        }
        tokio::select! {
            () = cancel.cancelled() => return,
            () = clock.sleep(SHARD_COUNT_POLL) => {}
        }
    };
    let mut total = total;
    loop {
        tracing::debug!(shards = total, "gateway commands go to the broker");
        let round = cancel.child();
        let (handles, forwarding) =
            remote_shards(total, Arc::clone(&sink), Arc::clone(&clock), round.clone());
        install(handles);
        let mut forwarding = std::pin::pin!(forwarding);
        let next = loop {
            tokio::select! {
                // Only `cancel` ends it: the client is stopping.
                () = &mut forwarding => return,
                () = clock.sleep(SHARD_COUNT_RECHECK) => {}
            }
            let count = tokio::select! {
                () = cancel.cancelled() => None,
                count = sink.shard_count() => count,
            };
            if let Some(count) = count.filter(|&count| count != total) {
                break count;
            }
        };
        tracing::info!(
            old = total,
            new = next,
            "the gateway processes run a new shard count; commands follow it"
        );
        round.cancel();
        forwarding.await;
        total = next;
    }
}

//! Worker mode: a client that takes its events from an external source
//! (feature `unstable-event-source`) instead of running shards.

use std::sync::Arc;

use rda_base::time::Clock;
use rda_gateway::dispatch::Dispatch;
use rda_gateway::pipeline::process::{self, Stages};
use rda_gateway::shard::interaction::InteractionSender;
use rda_gateway::source::router::{self, Router};
use rda_gateway::source::{EventSource, SourceError};
use rda_rt::tokio::{Cancellation, TaskTracker};
use tokio::sync::{mpsc, oneshot};

use super::ClientBuilder;

/// Makes the event source of one run.
pub(crate) type SourceFactory = Arc<dyn Fn() -> Box<dyn EventSource> + Send + Sync>;

impl ClientBuilder {
    /// Takes the client's events from `source` instead of connecting
    /// shards: the client becomes a *worker* of a split deployment, where
    /// gateway processes (such as `rda-proxy gateway`) run the shards and
    /// publish their events to a broker.
    ///
    /// Everything else stays as it is: handlers, commands, components,
    /// waits and the cache see the same events in the same order per guild,
    /// and REST calls go to Discord (or the REST proxy) as usual. A worker
    /// acknowledges an event to its source only after every handler is
    /// done with it, so an event a crashed worker was handling is delivered
    /// again, to it or another worker.
    ///
    /// What a worker cannot do without shards: gateway commands such as
    /// presence updates, `request_members` and voice joins fail with a
    /// "shard not running" error. [`shards`](Self::shards) cannot be
    /// combined with a source. Each run takes a fresh clone of `source`.
    ///
    /// With the feature `broker`, [`Broker::redis`](crate::broker::Broker::redis)
    /// is the source of the Redis broker:
    ///
    /// ```no_run
    /// use rda::broker::Broker;
    /// use rda::prelude::*;
    ///
    /// # async fn run(token: rda::model::secret::Token) -> rda::Result {
    /// Client::builder(token)
    ///     .source(Broker::redis("redis://127.0.0.1:6379").group("bot").partitions(256))
    ///     .run()
    ///     .await
    /// # }
    /// ```
    pub fn source<S: EventSource + Clone + Sync>(mut self, source: S) -> Self {
        self.source = Some(Arc::new(move || Box::new(source.clone())));
        self
    }
}

/// Starts routing the events of `make`'s source into processing tasks, one
/// per shard the events come from, each handing its events to `executor`
/// (or dropping them when there is none) and running `stages`. Returns
/// the source's result once it stops.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start(
    make: &SourceFactory,
    executor: Option<Arc<dyn Dispatch>>,
    stages: impl Fn() -> Stages + Send + 'static,
    interactions: InteractionSender,
    clock: &Arc<dyn Clock>,
    tracker: &TaskTracker,
    cancel: &Cancellation,
) -> oneshot::Receiver<Result<(), SourceError>> {
    let start = {
        let (clock, tracker, cancel) = (Arc::clone(clock), tracker.clone(), cancel.clone());
        move |shard: u32| {
            let (events, mut received) = mpsc::channel(64);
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
        make(),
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

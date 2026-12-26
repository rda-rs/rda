//! `--auto-defer-after`: deferring interactions that no worker has read in
//! time.
//!
//! The publisher hands every `INTERACTION_CREATE` it stored over with its
//! stream entry. Once the delay has passed since then, the interaction is
//! deferred by the proxy if all of these hold:
//!
//! 1. the workers' defer registry names it with a mode other than `off`
//!    (so autocomplete, unknown commands, Views and modal-opening handlers
//!    are never touched);
//! 2. no consumer group has read its entry yet (a worker that read it
//!    defers it itself if it has to);
//! 3. the proxy takes the interaction's claim (a worker that answered
//!    first holds it).
//!
//! The defer is the one the worker would send: a deferred message (type
//! 5, ephemeral as registered) for a command, a deferred update (type 6)
//! for a component or a modal submitted from one. It goes straight to
//! Discord with the interaction token; no bot authorization is involved.
//!
//! The claim is taken as being sent. When Discord accepted the defer the
//! proxy confirms it; when the defer failed in any way (refused, too
//! late, or not delivered) it releases it again with a compare-and-delete
//! that removes only its own value, so a worker that gets there in time
//! sends the initial response itself. A worker that finds the claim being
//! sent waits for one or the other.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use rda_base::metrics::{MetricsSink as _, PROXY_GATEWAY_AUTO_DEFER_TOTAL, Registry};
use rda_base::time::{Clock, Mono};
use rda_http::api::{CreateMessageInteractionCallbackRequest, IncomingWebhookInteractionRequest};
use rda_http::client::Http;
use rda_http::error::codes::INTERACTION_ALREADY_ACKNOWLEDGED;
use rda_model::id::InteractionId;
use rda_model::interaction::{ApplicationCommandType, InteractionCallbackType, InteractionType};
use rda_model::message::MessageFlags;
use rda_redis::broker::EntryId;
use rda_redis::broker::claims::{
    ClaimHolder, ClaimOutcome, DeferRegistry, InteractionClaims, InteractionFacts,
};
use rda_rt::tokio::{Cancellation, TaskTracker};
use serde::Deserialize;
use serde::de::IgnoredAny;
use tokio::sync::{Semaphore, mpsc};

// discord: developers/interactions/receiving-and-responding.mdx,
// "Responding to an Interaction": the initial response is due within 3
// seconds of receiving the event.
/// After this long since publishing, an interaction is too old for a
/// defer to arrive in time; it is left alone.
const TOO_LATE: Duration = Duration::from_millis(2800);
/// How often the workers' registry is read again.
const REGISTRY_REFRESH: Duration = Duration::from_secs(10);
/// Interactions waiting for their delay at most; more are dropped.
const SLOTS: usize = 4096;
/// Interactions being checked and deferred at once at most.
const IN_FLIGHT: usize = 64;

/// One outcome counted in `rda_proxy_gateway_auto_defer_total{outcome}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// A defer sent and accepted by Discord.
    Sent,
    /// A defer Discord refused, or that could not be sent; its claim was
    /// released for the workers.
    Failed,
    /// A worker had read the interaction in time.
    Read,
    /// A worker had answered the interaction first (it held the claim).
    Answered,
    /// The checks did not finish before the response window closed, or
    /// Redis failed.
    Late,
    /// The registry does not let the proxy defer the interaction.
    Skipped,
    /// Dropped because too many interactions were waiting.
    Dropped,
}

impl Outcome {
    /// Every outcome, in the order they are documented.
    pub(crate) const ALL: [Self; 7] = [
        Self::Sent,
        Self::Failed,
        Self::Read,
        Self::Answered,
        Self::Late,
        Self::Skipped,
        Self::Dropped,
    ];

    /// The `outcome` label value.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Failed => "failed",
            Self::Read => "read",
            Self::Answered => "answered",
            Self::Late => "late",
            Self::Skipped => "skipped",
            Self::Dropped => "dropped",
        }
    }
}

/// The counters of the automatic defer, in the proxy's registry.
#[derive(Debug)]
pub(crate) struct DeferStats {
    metrics: Arc<Registry>,
}

impl Default for DeferStats {
    fn default() -> Self {
        Self::new(Arc::new(Registry::new()))
    }
}

impl DeferStats {
    /// Counters in `metrics`, every outcome starting at `0`.
    pub(crate) fn new(metrics: Arc<Registry>) -> Self {
        for outcome in Outcome::ALL {
            metrics.add(PROXY_GATEWAY_AUTO_DEFER_TOTAL, &[outcome.as_str()], 0);
        }
        Self { metrics }
    }

    /// Counts one interaction with `outcome`.
    pub(crate) fn count(&self, outcome: Outcome) {
        self.metrics
            .increment(PROXY_GATEWAY_AUTO_DEFER_TOTAL, &[outcome.as_str()]);
    }

    /// How many interactions had `outcome`.
    #[cfg(test)]
    pub(crate) fn get(&self, outcome: Outcome) -> u64 {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        self.metrics
            .value(PROXY_GATEWAY_AUTO_DEFER_TOTAL, &[outcome.as_str()])
            .map_or(0, |value| value as u64)
    }
}

/// An interaction waiting for its delay.
#[derive(Debug)]
struct Pending {
    partition: u32,
    entry: EntryId,
    interaction: Interaction,
    published: Mono,
}

/// What the proxy reads of an `INTERACTION_CREATE`.
// discord: developers/interactions/receiving-and-responding.mdx,
// "Interaction Object": id, type, token, data (type, name, custom_id) and
// message.
#[derive(Debug, Deserialize)]
struct Interaction {
    id: String,
    #[serde(rename = "type")]
    kind: u8,
    token: String,
    #[serde(default)]
    data: Option<Data>,
    #[serde(default)]
    message: Option<IgnoredAny>,
}

#[derive(Debug, Default, Deserialize)]
struct Data {
    #[serde(rename = "type", default)]
    kind: Option<u8>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    custom_id: Option<String>,
}

impl Interaction {
    fn facts(&self) -> InteractionFacts<'_> {
        let data = self.data.as_ref();
        let mut facts = InteractionFacts::new(InteractionType::from_value(self.kind.into()));
        facts.command_type = data
            .and_then(|data| data.kind)
            .map(|kind| ApplicationCommandType::from_value(kind.into()));
        facts.name = data.and_then(|data| data.name.as_deref());
        facts.custom_id = data.and_then(|data| data.custom_id.as_deref());
        facts.has_message = self.message.is_some();
        facts
    }
}

/// Where the publishers hand stored interactions over. Cheap to clone.
#[derive(Clone)]
pub(crate) struct DeferQueue {
    sender: mpsc::Sender<Pending>,
    clock: Arc<dyn Clock>,
    stats: Arc<DeferStats>,
}

impl DeferQueue {
    /// Hands over the dispatch data `data` of an `INTERACTION_CREATE`
    /// stored at `entry` of `partition`. Autocomplete requests and pings
    /// are never deferred, so they are not even queued.
    pub(crate) fn offer(&self, partition: u32, entry: EntryId, data: &[u8]) {
        let Ok(interaction) = serde_json::from_slice::<Interaction>(data) else {
            return;
        };
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Type": APPLICATION_COMMAND 2, MESSAGE_COMPONENT 3,
        // MODAL_SUBMIT 5; autocomplete (4) cannot be deferred.
        if !matches!(interaction.kind, 2 | 3 | 5) {
            return;
        }
        let pending = Pending {
            partition,
            entry,
            interaction,
            published: self.clock.mono(),
        };
        if self.sender.try_send(pending).is_err() {
            self.stats.count(Outcome::Dropped);
        }
    }
}

/// The settings of the deferring task.
pub(crate) struct Deferrer {
    pub(crate) delay: Duration,
    pub(crate) claims: InteractionClaims,
    pub(crate) http: Http,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) stats: Arc<DeferStats>,
}

impl Deferrer {
    /// The queue the publishers hand interactions to, and the task that
    /// defers them until `cancel` fires; it runs its requests in
    /// `tracker`.
    pub(crate) fn start(
        self,
        tracker: &TaskTracker,
        cancel: Cancellation,
    ) -> (DeferQueue, impl Future<Output = ()> + Send + 'static) {
        let (sender, receiver) = mpsc::channel(SLOTS);
        let queue = DeferQueue {
            sender,
            clock: Arc::clone(&self.clock),
            stats: Arc::clone(&self.stats),
        };
        (queue, self.run(receiver, tracker.clone(), cancel))
    }

    async fn run(
        self,
        mut receiver: mpsc::Receiver<Pending>,
        tracker: TaskTracker,
        cancel: Cancellation,
    ) {
        let this = Arc::new(self);
        let permits = Arc::new(Semaphore::new(IN_FLIGHT));
        let mut waiting: VecDeque<Pending> = VecDeque::new();
        let mut registry: Arc<Option<DeferRegistry>> = Arc::new(None);
        let mut refresh_at = this.clock.mono();
        loop {
            let now = this.clock.mono();
            if now >= refresh_at {
                registry = Arc::new(this.registry().await);
                refresh_at = this.clock.mono().saturating_add(REGISTRY_REFRESH);
            }
            // The delay is the same for all, so they come due in order.
            let due = waiting
                .front()
                .map(|pending| pending.published.saturating_add(this.delay));
            let wake = due.map_or(refresh_at, |due| due.min(refresh_at));
            tokio::select! {
                biased;
                () = cancel.cancelled() => return,
                received = receiver.recv() => match received {
                    Some(pending) => waiting.push_back(pending),
                    None => return,
                },
                () = this.clock.sleep_until(wake) => {}
            }
            let now = this.clock.mono();
            while waiting
                .front()
                .is_some_and(|pending| pending.published.saturating_add(this.delay) <= now)
            {
                let Some(pending) = waiting.pop_front() else {
                    break;
                };
                let Some(registry) = (*registry).clone() else {
                    this.stats.count(Outcome::Skipped);
                    continue;
                };
                let Some(holder) = registry.defer_for(&pending.interaction.facts()) else {
                    this.stats.count(Outcome::Skipped);
                    continue;
                };
                let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                    this.stats.count(Outcome::Dropped);
                    continue;
                };
                let this = Arc::clone(&this);
                drop(tracker.spawn(async move {
                    this.defer(pending, holder).await;
                    drop(permit);
                }));
            }
        }
    }

    /// The registry the workers published; none when there is none or
    /// Redis fails (nothing is deferred then).
    async fn registry(&self) -> Option<DeferRegistry> {
        match self.claims.registry().await {
            Ok(registry) => registry,
            Err(error) => {
                tracing::warn!(%error, "cannot read the workers' defer registry; deferring nothing until it can");
                None
            }
        }
    }

    /// Defers `pending` with `holder`'s response unless a worker read or
    /// answered it first.
    async fn defer(&self, pending: Pending, holder: ClaimHolder) {
        let stats = &self.stats;
        let in_time = |clock: &dyn Clock| {
            clock.mono().saturating_duration_since(pending.published) < TOO_LATE
        };
        match self
            .claims
            .delivered(pending.partition, pending.entry)
            .await
        {
            Ok(true) => {
                stats.count(Outcome::Read);
                return;
            }
            Ok(false) => {}
            Err(error) => {
                tracing::debug!(%error, "cannot tell whether a worker read the interaction; not deferring it");
                stats.count(Outcome::Late);
                return;
            }
        }
        let Some(id) = pending
            .interaction
            .id
            .parse()
            .ok()
            .and_then(InteractionId::new)
        else {
            return;
        };
        if !in_time(&*self.clock) {
            stats.count(Outcome::Late);
            return;
        }
        match self.claims.claim(id, holder).await {
            Ok(ClaimOutcome::Taken) => {}
            Ok(_) => {
                stats.count(Outcome::Answered);
                return;
            }
            Err(error) => {
                tracing::debug!(%error, "cannot claim the interaction; not deferring it");
                stats.count(Outcome::Late);
                return;
            }
        }
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Callback Type": DEFERRED_CHANNEL_MESSAGE_WITH_SOURCE
        // 5 (only the EPHEMERAL flag allowed), DEFERRED_UPDATE_MESSAGE 6.
        let body = match holder {
            ClaimHolder::DeferredUpdate => CreateMessageInteractionCallbackRequest::new(
                InteractionCallbackType::DeferredUpdateMessage,
            ),
            ClaimHolder::Deferred { ephemeral } => {
                let body = CreateMessageInteractionCallbackRequest::new(
                    InteractionCallbackType::DeferredChannelMessageWithSource,
                );
                if ephemeral {
                    body.data(
                        IncomingWebhookInteractionRequest::new().flags(MessageFlags::EPHEMERAL),
                    )
                } else {
                    body
                }
            }
            _ => {
                self.release(id, holder).await;
                return;
            }
        };
        let sent = self
            .http
            .api()
            .create_interaction_response(id, &pending.interaction.token, &body.into())
            .await;
        // The claim settles before the outcome is counted, so whoever
        // watches the counters finds it settled.
        let outcome = match sent {
            Ok(()) => {
                tracing::debug!(
                    interaction = id.get(),
                    "deferred an interaction no worker had read in time"
                );
                if let Err(error) = self.claims.confirm(id, holder).await {
                    // Workers that find the claim still being sent take
                    // it as held once they waited long enough.
                    tracing::debug!(interaction = id.get(), %error, "cannot confirm the interaction's claim");
                }
                stats.count(Outcome::Sent);
                return;
            }
            // discord: developers/topics/opcodes-and-status-codes.mdx,
            // "JSON Error Codes": 40060 "Interaction has already been
            // acknowledged". Answered after all (a worker that could not
            // reach Redis); the proxy sent nothing, so its claim goes.
            Err(error) if error.code() == Some(INTERACTION_ALREADY_ACKNOWLEDGED) => {
                Outcome::Answered
            }
            // Refused (10062 "Unknown interaction" once the window
            // closed), or the request did not get through. A defer whose
            // request failed in transit may still have arrived; a worker
            // that then answers is told "already acknowledged".
            Err(error) => {
                tracing::warn!(interaction = id.get(), %error, "the automatic defer failed");
                Outcome::Failed
            }
        };
        self.release(id, holder).await;
        stats.count(outcome);
    }

    /// Releases the proxy's claim of `id` after its defer failed, so a
    /// worker can still answer; a claim that no longer holds the proxy's
    /// value being sent is left alone.
    async fn release(&self, id: InteractionId, holder: ClaimHolder) {
        match self.claims.release(id, holder).await {
            Ok(_) => {}
            Err(error) => tracing::debug!(
                interaction = id.get(),
                %error,
                "cannot release the interaction's claim; workers take it as deferred"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    //! Against a real Redis server, when `RDA_TEST_REDIS_URL` is set (for
    //! example `redis://127.0.0.1:6379/15`); they pass trivially otherwise.

    use rda_base::time::Wall;
    use rda_gateway::source::EventEnvelope;
    use rda_http::route::Method;
    use rda_model::secret::Token;
    use rda_redis::RedisStore;
    use rda_redis::broker::RedisBroker;
    use rda_redis::broker::claims::DeferMode;
    use rda_rt::tokio::{RealClock, TokioRuntime};
    use rda_test::mock::{MockDiscord, MockResponse};
    use redis::Value;
    use tokio::time::timeout;

    use super::*;
    use crate::gateway::tests::{cleanup, prefix, redis_url};
    use crate::test_redis;

    const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
    const LIMIT: Duration = Duration::from_secs(20);

    struct Setup {
        url: String,
        prefix: String,
        broker: RedisBroker,
        discord: MockDiscord,
        queue: DeferQueue,
        stats: Arc<DeferStats>,
        cancel: Cancellation,
    }

    async fn setup(test: &str) -> Option<Setup> {
        let url = redis_url()?;
        let prefix = prefix(test);
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let broker = RedisBroker::new(store).partitions(4);
        let mut registry = DeferRegistry::new();
        registry.command(None, "stats", DeferMode::Auto { ephemeral: false });
        registry.component("vote:", DeferMode::Auto { ephemeral: false });
        registry.command(None, "form", DeferMode::Off);
        broker
            .interaction_claims()
            .publish_registry(&registry, Duration::from_secs(60))
            .await
            .unwrap();
        let discord = MockDiscord::new();
        discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
        let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
        let tracker = TaskTracker::new();
        let runtime = TokioRuntime::new(TaskTracker::new());
        let (http, _limiter) = Http::builder(Token::new("bot.token").unwrap())
            .transport(discord.transport())
            .build(&runtime, Arc::clone(&clock))
            .unwrap();
        let stats = Arc::new(DeferStats::default());
        let cancel = Cancellation::new();
        let (queue, task) = Deferrer {
            delay: Duration::from_millis(100),
            claims: broker.interaction_claims(),
            http,
            clock,
            stats: Arc::clone(&stats),
        }
        .start(&tracker, cancel.clone());
        drop(tokio::spawn(task));
        Some(Setup {
            url,
            prefix,
            broker,
            discord,
            queue,
            stats,
            cancel,
        })
    }

    /// Publishes an `INTERACTION_CREATE` with `data` to partition 1 and
    /// hands it to the queue.
    async fn publish(setup: &Setup, data: &str) -> EntryId {
        let frame = format!(r#"{{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{data}}}"#);
        let envelope = EventEnvelope::new(
            0,
            "session",
            0,
            1,
            1,
            "INTERACTION_CREATE",
            bytes::Bytes::from(frame),
            Wall::from_unix_millis(0),
        );
        let id = setup.broker.publish(&[envelope]).await.unwrap()[0];
        setup.queue.offer(1, id, data.as_bytes());
        id
    }

    async fn settled(stats: &DeferStats, count: u64) {
        timeout(LIMIT, async {
            loop {
                let total = Outcome::ALL
                    .into_iter()
                    .filter(|outcome| *outcome != Outcome::Dropped)
                    .map(|outcome| stats.get(outcome))
                    .sum::<u64>();
                if total >= count {
                    return;
                }
                RealClock::new().sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the interactions are decided in time");
    }

    #[tokio::test]
    async fn an_unread_command_is_deferred_and_the_worker_learns_of_it() {
        let Some(setup) = setup("defer-unread").await else {
            return;
        };
        publish(
            &setup,
            r#"{"id":"11","type":2,"token":"tok","data":{"type":1,"name":"stats"}}"#,
        )
        .await;
        publish(
            &setup,
            r#"{"id":"12","type":3,"token":"tok","data":{"custom_id":"vote:1"},"message":{}}"#,
        )
        .await;
        // Never: an autocomplete request, a command that opens a modal,
        // and a command the workers do not know.
        publish(
            &setup,
            r#"{"id":"13","type":4,"token":"tok","data":{"name":"stats"}}"#,
        )
        .await;
        publish(
            &setup,
            r#"{"id":"14","type":2,"token":"tok","data":{"type":1,"name":"form"}}"#,
        )
        .await;
        publish(
            &setup,
            r#"{"id":"15","type":2,"token":"tok","data":{"type":1,"name":"other"}}"#,
        )
        .await;
        settled(&setup.stats, 4).await;
        assert_eq!(setup.stats.get(Outcome::Sent), 2);
        assert_eq!(setup.stats.get(Outcome::Skipped), 2);
        let bodies: Vec<String> = setup
            .discord
            .calls_to(Method::Post, CALLBACK)
            .iter()
            .map(|call| String::from_utf8(call.body.to_vec()).unwrap())
            .collect();
        assert_eq!(bodies.len(), 2);
        assert!(bodies.contains(&r#"{"type":5}"#.to_owned()), "{bodies:?}");
        assert!(bodies.contains(&r#"{"type":6}"#.to_owned()), "{bodies:?}");
        let calls = setup.discord.calls();
        assert!(
            calls
                .iter()
                .all(|call| !call.headers.contains_key("authorization")),
            "interaction callbacks never carry the bot token"
        );
        // Confirmed once Discord accepted them.
        let claims = setup.broker.interaction_claims();
        assert_eq!(
            claims
                .claim(
                    rda_model::id::InteractionId::new(11).unwrap(),
                    ClaimHolder::Worker
                )
                .await
                .unwrap(),
            ClaimOutcome::Held(ClaimHolder::Deferred { ephemeral: false })
        );
        assert_eq!(
            claims
                .claim(
                    rda_model::id::InteractionId::new(12).unwrap(),
                    ClaimHolder::Worker
                )
                .await
                .unwrap(),
            ClaimOutcome::Held(ClaimHolder::DeferredUpdate)
        );
        setup.cancel.cancel();
        cleanup(&setup.url, &setup.prefix).await;
    }

    #[tokio::test]
    async fn a_failed_defer_releases_the_claim_for_the_worker() {
        let Some(setup) = setup("defer-failed").await else {
            return;
        };
        // discord: developers/topics/opcodes-and-status-codes.mdx, "JSON
        // Error Codes": 10062 "Unknown interaction".
        setup.discord.respond(
            Method::Post,
            CALLBACK,
            MockResponse::error(404, 10062, "Unknown interaction"),
        );
        setup.discord.respond(
            Method::Post,
            CALLBACK,
            MockResponse::error(400, 50035, "Invalid Form Body"),
        );
        publish(
            &setup,
            r#"{"id":"31","type":2,"token":"tok","data":{"type":1,"name":"stats"}}"#,
        )
        .await;
        publish(
            &setup,
            r#"{"id":"32","type":3,"token":"tok","data":{"custom_id":"vote:1"},"message":{}}"#,
        )
        .await;
        settled(&setup.stats, 2).await;
        assert_eq!(setup.stats.get(Outcome::Failed), 2);
        assert_eq!(setup.discord.calls_to(Method::Post, CALLBACK).len(), 2);
        // A worker that gets there now sends the initial response itself.
        let claims = setup.broker.interaction_claims();
        for id in [31, 32] {
            assert_eq!(
                claims
                    .claim(
                        rda_model::id::InteractionId::new(id).unwrap(),
                        ClaimHolder::Worker
                    )
                    .await
                    .unwrap(),
                ClaimOutcome::Taken,
                "interaction {id}"
            );
        }
        setup.cancel.cancel();
        cleanup(&setup.url, &setup.prefix).await;
    }

    #[tokio::test]
    async fn an_interaction_a_worker_read_or_answered_is_left_alone() {
        let Some(setup) = setup("defer-read").await else {
            return;
        };
        let stream = format!("{}{{broker:1}}:events", setup.prefix);
        let mut create = redis::cmd("XGROUP");
        create
            .arg("CREATE")
            .arg(&stream)
            .arg("bot")
            .arg("$")
            .arg("MKSTREAM");
        let () = test_redis::run(&setup.url, &create).await;
        // Answered: the worker holds the claim.
        let claims = setup.broker.interaction_claims();
        assert_eq!(
            claims
                .claim(
                    rda_model::id::InteractionId::new(21).unwrap(),
                    ClaimHolder::Worker
                )
                .await
                .unwrap(),
            ClaimOutcome::Taken
        );
        publish(
            &setup,
            r#"{"id":"21","type":2,"token":"tok","data":{"type":1,"name":"stats"}}"#,
        )
        .await;
        settled(&setup.stats, 1).await;
        assert_eq!(setup.stats.get(Outcome::Answered), 1);
        // Read: the group's consumer took it before the delay passed.
        publish(
            &setup,
            r#"{"id":"22","type":2,"token":"tok","data":{"type":1,"name":"stats"}}"#,
        )
        .await;
        let mut read = redis::cmd("XREADGROUP");
        read.arg("GROUP")
            .arg("bot")
            .arg("worker")
            .arg("STREAMS")
            .arg(&stream)
            .arg(">");
        let _: Value = test_redis::run(&setup.url, &read).await;
        settled(&setup.stats, 2).await;
        assert_eq!(setup.stats.get(Outcome::Read), 1);
        assert!(setup.discord.calls().is_empty());
        setup.cancel.cancel();
        cleanup(&setup.url, &setup.prefix).await;
    }
}

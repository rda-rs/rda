//! Who sends an interaction's initial response, across processes: the
//! claims and the defer registry behind `rda-proxy gateway`'s
//! `--auto-defer-after`.
//!
//! With that flag on, the gateway proxy defers an interaction that no
//! worker has read a short while after it was published. A worker and the
//! proxy must then never both send an initial response, so whoever answers
//! first takes the interaction's claim key first (`SET NX`, kept for the
//! 15 minutes an interaction token works): the proxy before its defer, a
//! worker's responder before its initial response. The loser learns from
//! the key what the winner sent; a worker that lost to the proxy continues
//! on the deferred path (editing the placeholder, or following up).
//!
//! The proxy's claim starts out as *being sent*. Once Discord accepted
//! its defer, the proxy [confirms](InteractionClaims::confirm) it; when
//! the defer failed (Discord refused it, it came too late, or the request
//! did not get through), the proxy [releases](InteractionClaims::release)
//! it, so a worker can still send an initial response itself. Both are
//! compare-and-set operations that change the key only while it still
//! holds the proxy's own value. A worker that finds a claim being sent
//! ([`ClaimOutcome::Sending`]) waits for it to settle and claims again.
//!
//! The proxy does not know the bot's commands, so workers publish a
//! [`DeferRegistry`]: which commands, components and modals may be
//! deferred, and how. The proxy defers only what the registry names with
//! a mode other than [`DeferMode::Off`]; everything else (autocomplete,
//! unknown commands, in-memory Views, handlers that open modals) is left
//! to the workers.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;
use std::time::Duration;

use rda_model::id::InteractionId;
use rda_model::interaction::{ApplicationCommandType, InteractionType};
use rda_store::StoreError;
use redis::{Script, Value};

use super::{EntryId, RedisBroker};
use crate::{corrupt, millis, reply, unavailable};

// discord: developers/interactions/receiving-and-responding.mdx,
// "Responding to an Interaction": interaction tokens are valid for 15
// minutes.
/// How long a claim is kept: as long as an interaction token works.
pub const CLAIM_TTL: Duration = Duration::from_secs(15 * 60);

/// The registry format; a registry with another version is ignored.
const REGISTRY_VERSION: &str = "1";

/// `KEYS[1]` the claim; `ARGV[1]` the value being sent, `[2]` the value
/// once sent. Replaces the first with the second, keeping the expiry;
/// returns 1 when it did.
static CONFIRM: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"
if redis.call('GET', KEYS[1]) == ARGV[1] then
  redis.call('SET', KEYS[1], ARGV[2], 'KEEPTTL')
  return 1
end
return 0
",
    )
});

/// `KEYS[1]` the claim; `ARGV[1]` the caller's value. Deletes the claim
/// only while it holds that value; returns 1 when it did.
static RELEASE: LazyLock<Script> = LazyLock::new(|| {
    Script::new(
        r"
if redis.call('GET', KEYS[1]) == ARGV[1] then
  return redis.call('DEL', KEYS[1])
end
return 0
",
    )
});

/// What the holder of an interaction's claim sent (or is sending) as its
/// initial response.
///
/// A worker's claim is final once taken. A claim of the gateway proxy
/// (the other variants) starts out as being sent and is then
/// [confirmed](InteractionClaims::confirm) or
/// [released](InteractionClaims::release).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ClaimHolder {
    /// A worker: it answers the interaction itself, in whatever way.
    Worker,
    /// The gateway proxy, with a deferred message response (callback type
    /// 5): a "thinking..." placeholder that the worker fills in later.
    #[non_exhaustive]
    Deferred {
        /// Whether the placeholder is ephemeral.
        ephemeral: bool,
    },
    /// The gateway proxy, with a deferred update (callback type 6): the
    /// component's message stays as it is and can be edited later.
    DeferredUpdate,
}

impl ClaimHolder {
    /// The gateway proxy, with a [placeholder](Self::Deferred) that is
    /// `ephemeral` or not.
    pub const fn deferred(ephemeral: bool) -> Self {
        Self::Deferred { ephemeral }
    }

    /// The claim value once the initial response was sent.
    fn encode(self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::Deferred { ephemeral: false } => "proxy:5",
            Self::Deferred { ephemeral: true } => "proxy:5e",
            Self::DeferredUpdate => "proxy:6",
        }
    }

    /// The claim value while the initial response is on its way: a
    /// worker's claim is never in between.
    fn encode_sending(self) -> &'static str {
        match self {
            Self::Worker => "worker",
            Self::Deferred { ephemeral: false } => "proxy:5~",
            Self::Deferred { ephemeral: true } => "proxy:5e~",
            Self::DeferredUpdate => "proxy:6~",
        }
    }

    /// What a claim value says; anything unknown counts as a worker that
    /// answered in a way this version cannot tell.
    fn decode(text: &str) -> ClaimOutcome {
        match text {
            "proxy:5" => ClaimOutcome::Held(Self::Deferred { ephemeral: false }),
            "proxy:5e" => ClaimOutcome::Held(Self::Deferred { ephemeral: true }),
            "proxy:6" => ClaimOutcome::Held(Self::DeferredUpdate),
            "proxy:5~" => ClaimOutcome::Sending(Self::Deferred { ephemeral: false }),
            "proxy:5e~" => ClaimOutcome::Sending(Self::Deferred { ephemeral: true }),
            "proxy:6~" => ClaimOutcome::Sending(Self::DeferredUpdate),
            _ => ClaimOutcome::Held(Self::Worker),
        }
    }
}

/// What [`InteractionClaims::claim`] found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ClaimOutcome {
    /// The claim is now the caller's: it sends the initial response.
    Taken,
    /// The claim was taken first by this holder, whose initial response
    /// went out (or, for [`ClaimHolder::Worker`], is that worker's
    /// business). A worker that lost to the proxy continues on the
    /// deferred path.
    Held(ClaimHolder),
    /// The gateway proxy took the claim first and its defer is still on
    /// its way: the claim is confirmed once Discord accepted the defer,
    /// or released when it failed. Claim again after a short wait; a
    /// claim that stays like this for longer than a defer can take is
    /// best taken as [`Held`](Self::Held) (the proxy could not confirm
    /// it).
    Sending(ClaimHolder),
}

/// How an interaction may be deferred by the gateway proxy, as the workers
/// would defer it themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DeferMode {
    /// Never deferred by the proxy: the handler may open a modal, or must
    /// answer with a fresh response.
    Off,
    /// The worker's automatic defer: a component (or a modal submitted
    /// from one) without a placeholder, anything else with one.
    #[non_exhaustive]
    Auto {
        /// Whether a placeholder is ephemeral.
        ephemeral: bool,
    },
    /// Always with a "thinking..." placeholder, also for a component.
    #[non_exhaustive]
    Reply {
        /// Whether the placeholder is ephemeral.
        ephemeral: bool,
    },
}

impl DeferMode {
    /// The worker's [automatic defer](Self::Auto), whose placeholder is
    /// `ephemeral` or not.
    pub const fn auto(ephemeral: bool) -> Self {
        Self::Auto { ephemeral }
    }

    /// Always with a [placeholder](Self::Reply) that is `ephemeral` or not.
    pub const fn reply(ephemeral: bool) -> Self {
        Self::Reply { ephemeral }
    }

    fn encode(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto { ephemeral: false } => "auto",
            Self::Auto { ephemeral: true } => "auto-ephemeral",
            Self::Reply { ephemeral: false } => "reply",
            Self::Reply { ephemeral: true } => "reply-ephemeral",
        }
    }

    fn decode(text: &str) -> Option<Self> {
        Some(match text {
            "off" => Self::Off,
            "auto" => Self::Auto { ephemeral: false },
            "auto-ephemeral" => Self::Auto { ephemeral: true },
            "reply" => Self::Reply { ephemeral: false },
            "reply-ephemeral" => Self::Reply { ephemeral: true },
            _ => return None,
        })
    }
}

/// What the gateway proxy needs to know about an interaction to decide
/// whether and how to defer it, read from its `INTERACTION_CREATE`.
///
/// Start with [`new`](Self::new) and set the fields the interaction has.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct InteractionFacts<'a> {
    /// The interaction type (`type`).
    pub kind: InteractionType,
    /// The command type of an application command (`data.type`).
    pub command_type: Option<ApplicationCommandType>,
    /// The command name of an application command (`data.name`).
    pub name: Option<&'a str>,
    /// The custom ID of a component or modal (`data.custom_id`).
    pub custom_id: Option<&'a str>,
    /// Whether the interaction has a `message`: a component's, or that of
    /// the component a submitted modal was opened from.
    pub has_message: bool,
}

impl InteractionFacts<'_> {
    /// An interaction of type `kind` without anything else.
    pub fn new(kind: InteractionType) -> Self {
        Self {
            kind,
            command_type: None,
            name: None,
            custom_id: None,
            has_message: false,
        }
    }
}

/// Which commands, components and modals the gateway proxy may defer, and
/// how; published by the workers (see the [module docs](self)).
///
/// Components and modals are matched by the static prefix of their custom
/// IDs, the longest matching prefix winning, as a worker's router routes
/// them. A command registered for any command type (`None`) applies when
/// no entry for its exact type exists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeferRegistry {
    commands: HashMap<(Option<ApplicationCommandType>, String), DeferMode>,
    components: BTreeMap<String, DeferMode>,
    modals: BTreeMap<String, DeferMode>,
}

impl DeferRegistry {
    /// An empty registry: nothing is deferred by the proxy.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the mode of the command `name` of command type `command_type`
    /// (`None` for every type).
    pub fn command(
        &mut self,
        command_type: Option<ApplicationCommandType>,
        name: &str,
        mode: DeferMode,
    ) {
        self.commands.insert((command_type, name.to_owned()), mode);
    }

    /// Sets the mode of components whose custom ID starts with `prefix`.
    pub fn component(&mut self, prefix: &str, mode: DeferMode) {
        self.components.insert(prefix.to_owned(), mode);
    }

    /// Sets the mode of modals whose custom ID starts with `prefix`.
    pub fn modal(&mut self, prefix: &str, mode: DeferMode) {
        self.modals.insert(prefix.to_owned(), mode);
    }

    /// Whether nothing is registered.
    pub fn is_empty(&self) -> bool {
        self.commands.is_empty() && self.components.is_empty() && self.modals.is_empty()
    }

    /// The defer the proxy sends for the interaction described by `facts`,
    /// or `None` when it must leave it alone: autocomplete requests (they
    /// cannot be deferred), pings, and anything the registry does not name
    /// or names [`DeferMode::Off`].
    pub fn defer_for(&self, facts: &InteractionFacts<'_>) -> Option<ClaimHolder> {
        // discord: developers/interactions/receiving-and-responding.mdx,
        // "Interaction Callback Type": type 6 is valid only for components
        // and modal submits.
        let (mode, has_message) = match facts.kind {
            InteractionType::ApplicationCommand => {
                let name = facts.name?;
                let exact = facts
                    .command_type
                    .and_then(|kind| self.commands.get(&(Some(kind), name.to_owned())));
                let mode = exact.or_else(|| self.commands.get(&(None, name.to_owned())))?;
                (*mode, false)
            }
            InteractionType::MessageComponent => {
                (longest(&self.components, facts.custom_id?)?, true)
            }
            InteractionType::ModalSubmit => {
                (longest(&self.modals, facts.custom_id?)?, facts.has_message)
            }
            _ => return None,
        };
        match mode {
            DeferMode::Off => None,
            DeferMode::Auto { .. } if has_message => Some(ClaimHolder::DeferredUpdate),
            DeferMode::Auto { ephemeral } | DeferMode::Reply { ephemeral } => {
                Some(ClaimHolder::Deferred { ephemeral })
            }
        }
    }

    fn fields(&self) -> Vec<(String, &'static str)> {
        let mut fields = vec![("v".to_owned(), REGISTRY_VERSION)];
        for ((kind, name), mode) in &self.commands {
            let kind = kind.map_or_else(|| "*".to_owned(), |kind| kind.value().to_string());
            fields.push((format!("c:{kind}:{name}"), mode.encode()));
        }
        for (prefix, mode) in &self.components {
            fields.push((format!("k:{prefix}"), mode.encode()));
        }
        for (prefix, mode) in &self.modals {
            fields.push((format!("m:{prefix}"), mode.encode()));
        }
        fields
    }

    /// The registry of a hash's fields; `None` for another version.
    /// Unknown fields and modes are skipped.
    fn from_fields(fields: HashMap<String, String>) -> Option<Self> {
        if fields.get("v").map(String::as_str) != Some(REGISTRY_VERSION) {
            return None;
        }
        let mut registry = Self::new();
        for (field, value) in &fields {
            let Some(mode) = DeferMode::decode(value) else {
                continue;
            };
            if let Some(rest) = field.strip_prefix("c:")
                && let Some((kind, name)) = rest.split_once(':')
            {
                let kind = match kind {
                    "*" => None,
                    kind => match kind.parse() {
                        Ok(kind) => Some(ApplicationCommandType::from_value(kind)),
                        Err(_) => continue,
                    },
                };
                registry.command(kind, name, mode);
            } else if let Some(prefix) = field.strip_prefix("k:") {
                registry.component(prefix, mode);
            } else if let Some(prefix) = field.strip_prefix("m:") {
                registry.modal(prefix, mode);
            }
        }
        Some(registry)
    }
}

/// The mode of the longest prefix of `custom_id` in `entries`.
fn longest(entries: &BTreeMap<String, DeferMode>, custom_id: &str) -> Option<DeferMode> {
    entries
        .iter()
        .filter(|(prefix, _)| custom_id.starts_with(prefix.as_str()))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(_, mode)| *mode)
}

/// The interaction claims and the defer registry of a broker; see the
/// [module docs](self). Cheap to clone.
#[derive(Clone, Debug)]
pub struct InteractionClaims {
    broker: RedisBroker,
}

impl RedisBroker {
    /// The interaction claims and defer registry on this broker's server
    /// and key prefix.
    pub fn interaction_claims(&self) -> InteractionClaims {
        InteractionClaims {
            broker: self.clone(),
        }
    }
}

impl InteractionClaims {
    /// Claims the initial response of interaction `interaction` for
    /// `holder`, unless someone claimed it first; the claim is kept for
    /// [`CLAIM_TTL`].
    ///
    /// A worker's claim ([`ClaimHolder::Worker`]) is final. The claim of
    /// the gateway proxy (any other holder) is taken as being sent: once
    /// its defer completed, [`confirm`](Self::confirm) it when Discord
    /// accepted it, else [`release`](Self::release) it.
    ///
    /// Calling it again after [`ClaimOutcome::Sending`] is how a worker
    /// waits for the proxy: once the proxy released the claim, the call
    /// takes it.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached. Whether
    /// the claim was taken is then unknown.
    pub async fn claim(
        &self,
        interaction: InteractionId,
        holder: ClaimHolder,
    ) -> Result<ClaimOutcome, StoreError> {
        // `NX` with `GET` (Redis 7.0): sets only when absent and returns
        // what was there.
        let previous: Option<String> = redis::cmd("SET")
            .arg(self.claim_key(interaction))
            .arg(holder.encode_sending())
            .arg("NX")
            .arg("GET")
            .arg("PX")
            .arg(millis(CLAIM_TTL))
            .query_async(&mut self.broker.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(previous.map_or(ClaimOutcome::Taken, |text| ClaimHolder::decode(&text)))
    }

    /// Marks `holder`'s claim of interaction `interaction` as sent: its
    /// initial response was accepted by Discord. Workers that claim the
    /// interaction from now on get [`ClaimOutcome::Held`] at once. The
    /// claim keeps its expiry.
    ///
    /// Returns whether the claim was marked: `false` when the claim no
    /// longer holds `holder`'s value being sent (it was confirmed or
    /// released already, it expired, or someone else holds it), which is
    /// then left as it is.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached. The
    /// claim then stays as being sent; workers that find it take it as
    /// held after waiting.
    pub async fn confirm(
        &self,
        interaction: InteractionId,
        holder: ClaimHolder,
    ) -> Result<bool, StoreError> {
        let changed: i64 = CONFIRM
            .key(self.claim_key(interaction))
            .arg(holder.encode_sending())
            .arg(holder.encode())
            .invoke_async(&mut self.broker.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(changed == 1)
    }

    /// Gives up `holder`'s claim of interaction `interaction` because its
    /// initial response failed, so the next claim (a worker's) takes it
    /// and answers itself.
    ///
    /// The claim is deleted only while it still holds `holder`'s own
    /// value being sent (one atomic compare-and-delete), so a claim that
    /// someone else holds, or one that was confirmed, is never removed.
    /// Returns whether the claim was deleted.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached. The
    /// claim then stays as being sent; workers that find it take it as
    /// held after waiting, and their first answer fails like an answer to
    /// an expired interaction.
    pub async fn release(
        &self,
        interaction: InteractionId,
        holder: ClaimHolder,
    ) -> Result<bool, StoreError> {
        let deleted: i64 = RELEASE
            .key(self.claim_key(interaction))
            .arg(holder.encode_sending())
            .invoke_async(&mut self.broker.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(deleted == 1)
    }

    /// Whether a consumer group has read the entry `entry` of partition
    /// `partition` yet (it was delivered to a worker, whether or not the
    /// worker finished with it). A partition no group reads counts as not
    /// read.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached,
    /// (`Corrupt`) for a reply this version cannot read.
    pub async fn delivered(&self, partition: u32, entry: EntryId) -> Result<bool, StoreError> {
        let stream = self.broker.stream(partition % self.broker.partitions);
        let groups: Value = match redis::cmd("XINFO")
            .arg("GROUPS")
            .arg(&stream)
            .query_async(&mut self.broker.store.connection())
            .await
        {
            Ok(groups) => groups,
            // A stream nothing was published to yet.
            Err(error) if error.to_string().contains("no such key") => return Ok(false),
            Err(error) => return Err(unavailable(error)),
        };
        for group in reply::array(groups, "XINFO GROUPS")? {
            let pairs = match group {
                Value::Map(pairs) => pairs,
                Value::Array(flat) => {
                    let mut flat = flat.into_iter();
                    let mut pairs = Vec::new();
                    while let (Some(name), Some(value)) = (flat.next(), flat.next()) {
                        pairs.push((name, value));
                    }
                    pairs
                }
                _ => return Err(corrupt("XINFO GROUPS")),
            };
            for (name, value) in pairs {
                if reply::text(name, "XINFO GROUPS")? == "last-delivered-id" {
                    let last = reply::text(value, "XINFO GROUPS")?;
                    if EntryId::parse(&last).is_some_and(|last| last >= entry) {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    /// Replaces the defer registry with `registry`, kept for `ttl` unless
    /// published again: a worker republishes it well within that time, so
    /// the registry of a bot whose workers all stopped expires and the
    /// proxy stops deferring.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached.
    pub async fn publish_registry(
        &self,
        registry: &DeferRegistry,
        ttl: Duration,
    ) -> Result<(), StoreError> {
        let key = self.registry_key();
        let mut pipe = redis::pipe();
        pipe.atomic().cmd("DEL").arg(&key).ignore();
        let mut hset = redis::cmd("HSET");
        hset.arg(&key);
        for (field, value) in registry.fields() {
            hset.arg(field).arg(value);
        }
        pipe.add_command(hset)
            .ignore()
            .cmd("PEXPIRE")
            .arg(&key)
            .arg(millis(ttl).max(1))
            .ignore();
        pipe.query_async::<()>(&mut self.broker.store.connection())
            .await
            .map_err(unavailable)
    }

    /// The defer registry the workers published, if there is one in this
    /// version's format.
    ///
    /// # Errors
    ///
    /// [`StoreError`] (`Unavailable`) when Redis cannot be reached.
    pub async fn registry(&self) -> Result<Option<DeferRegistry>, StoreError> {
        let fields: HashMap<String, String> = redis::cmd("HGETALL")
            .arg(self.registry_key())
            .query_async(&mut self.broker.store.connection())
            .await
            .map_err(unavailable)?;
        Ok(DeferRegistry::from_fields(fields))
    }

    fn claim_key(&self, interaction: InteractionId) -> String {
        format!(
            "{}interaction:{interaction}:claim",
            self.broker.store.prefix()
        )
    }

    fn registry_key(&self) -> String {
        self.broker.shared("auto-defer")
    }
}

#[cfg(test)]
mod tests {
    //! The Redis tests run against a real server when `RDA_TEST_REDIS_URL`
    //! is set (for example `redis://127.0.0.1:6379/15`).

    use super::*;
    use crate::RedisStore;
    use rda_gateway::source::EventEnvelope;

    fn id(id: u64) -> InteractionId {
        InteractionId::new(id).unwrap()
    }

    fn facts<'a>(
        kind: i64,
        name: Option<&'a str>,
        custom_id: Option<&'a str>,
    ) -> InteractionFacts<'a> {
        let kind = InteractionType::from_value(kind);
        InteractionFacts {
            command_type: Some(ApplicationCommandType::Chat),
            name,
            custom_id,
            has_message: kind == InteractionType::MessageComponent,
            ..InteractionFacts::new(kind)
        }
    }

    #[test]
    fn the_registry_decides_like_a_worker_would() {
        let mut registry = DeferRegistry::new();
        registry.command(None, "stats", DeferMode::Auto { ephemeral: false });
        registry.command(
            Some(ApplicationCommandType::Chat),
            "secret",
            DeferMode::Auto { ephemeral: true },
        );
        registry.command(None, "form", DeferMode::Off);
        registry.component("vote:", DeferMode::Auto { ephemeral: false });
        registry.component("vote:open", DeferMode::Off);
        registry.component("report:", DeferMode::Reply { ephemeral: true });
        registry.modal("feedback:", DeferMode::Auto { ephemeral: false });

        let deferred = Some(ClaimHolder::Deferred { ephemeral: false });
        assert_eq!(registry.defer_for(&facts(2, Some("stats"), None)), deferred);
        assert_eq!(
            registry.defer_for(&facts(2, Some("secret"), None)),
            Some(ClaimHolder::Deferred { ephemeral: true })
        );
        assert_eq!(registry.defer_for(&facts(2, Some("form"), None)), None);
        assert_eq!(registry.defer_for(&facts(2, Some("unknown"), None)), None);
        // Autocomplete is never deferred.
        assert_eq!(registry.defer_for(&facts(4, Some("stats"), None)), None);
        assert_eq!(
            registry.defer_for(&facts(3, None, Some("vote:12"))),
            Some(ClaimHolder::DeferredUpdate)
        );
        // The longest prefix wins.
        assert_eq!(
            registry.defer_for(&facts(3, None, Some("vote:open:1"))),
            None
        );
        assert_eq!(
            registry.defer_for(&facts(3, None, Some("report:1"))),
            Some(ClaimHolder::Deferred { ephemeral: true })
        );
        assert_eq!(
            registry.defer_for(&facts(5, None, Some("feedback:1"))),
            deferred
        );
        let from_component = InteractionFacts {
            has_message: true,
            ..facts(5, None, Some("feedback:1"))
        };
        assert_eq!(
            registry.defer_for(&from_component),
            Some(ClaimHolder::DeferredUpdate)
        );

        let fields = registry
            .fields()
            .into_iter()
            .map(|(field, value)| (field, value.to_owned()))
            .collect();
        assert_eq!(DeferRegistry::from_fields(fields), Some(registry));
        assert_eq!(DeferRegistry::from_fields(HashMap::new()), None);
    }

    async fn claims(name: &str) -> Option<(RedisBroker, InteractionClaims)> {
        let url = crate::test_url()?;
        let clock = rda_rt::tokio::RealClock::new();
        let prefix = format!(
            "rda-test:claims-{name}:{}:",
            rda_base::time::Clock::wall(&clock).as_unix_millis()
        );
        let store = RedisStore::builder(&url)
            .prefix(&prefix)
            .connect()
            .await
            .unwrap();
        let broker = RedisBroker::new(store).partitions(4);
        let claims = broker.interaction_claims();
        Some((broker, claims))
    }

    #[tokio::test]
    async fn the_first_claim_wins_and_the_loser_learns_what_was_sent() {
        let Some((_, claims)) = claims("race").await else {
            return;
        };
        let proxy = ClaimHolder::Deferred { ephemeral: true };
        assert_eq!(
            claims.claim(id(7), proxy).await.unwrap(),
            ClaimOutcome::Taken
        );
        assert_eq!(
            claims.claim(id(7), ClaimHolder::Worker).await.unwrap(),
            ClaimOutcome::Sending(proxy)
        );
        assert!(claims.confirm(id(7), proxy).await.unwrap());
        assert_eq!(
            claims.claim(id(7), ClaimHolder::Worker).await.unwrap(),
            ClaimOutcome::Held(proxy)
        );
        // Confirmed: it can no longer be released.
        assert!(!claims.release(id(7), proxy).await.unwrap());
        assert_eq!(
            claims.claim(id(7), ClaimHolder::Worker).await.unwrap(),
            ClaimOutcome::Held(proxy)
        );
        assert_eq!(
            claims.claim(id(8), ClaimHolder::Worker).await.unwrap(),
            ClaimOutcome::Taken
        );
        assert_eq!(
            claims
                .claim(id(8), ClaimHolder::DeferredUpdate)
                .await
                .unwrap(),
            ClaimOutcome::Held(ClaimHolder::Worker)
        );
    }

    #[tokio::test]
    async fn a_released_claim_goes_to_the_next_worker() {
        let Some((_, claims)) = claims("release").await else {
            return;
        };
        let proxy = ClaimHolder::DeferredUpdate;
        assert_eq!(
            claims.claim(id(9), proxy).await.unwrap(),
            ClaimOutcome::Taken
        );
        // Another value than the proxy's own is never released.
        assert!(
            !claims
                .release(id(9), ClaimHolder::Deferred { ephemeral: false })
                .await
                .unwrap()
        );
        assert!(claims.release(id(9), proxy).await.unwrap());
        assert!(
            !claims.release(id(9), proxy).await.unwrap(),
            "released once"
        );
        assert!(
            !claims.confirm(id(9), proxy).await.unwrap(),
            "nothing to confirm"
        );
        assert_eq!(
            claims.claim(id(9), ClaimHolder::Worker).await.unwrap(),
            ClaimOutcome::Taken
        );
    }

    #[tokio::test]
    async fn releasing_never_removes_a_claim_a_worker_holds() {
        let Some((_, claims)) = claims("release-worker").await else {
            return;
        };
        assert_eq!(
            claims.claim(id(10), ClaimHolder::Worker).await.unwrap(),
            ClaimOutcome::Taken
        );
        let proxy = ClaimHolder::Deferred { ephemeral: false };
        assert_eq!(
            claims.claim(id(10), proxy).await.unwrap(),
            ClaimOutcome::Held(ClaimHolder::Worker)
        );
        assert!(!claims.release(id(10), proxy).await.unwrap());
        assert!(!claims.confirm(id(10), proxy).await.unwrap());
        assert_eq!(
            claims.claim(id(10), proxy).await.unwrap(),
            ClaimOutcome::Held(ClaimHolder::Worker)
        );
    }

    #[tokio::test]
    async fn an_entry_counts_as_delivered_once_a_group_read_it() {
        let Some((broker, claims)) = claims("delivered").await else {
            return;
        };
        let at = EntryId::new(1, 0);
        assert!(!claims.delivered(1, at).await.unwrap(), "no stream yet");
        let envelope = |seq| {
            EventEnvelope::new(
                0,
                "session",
                0,
                seq,
                1,
                "INTERACTION_CREATE",
                bytes::Bytes::from_static(b"{}"),
                rda_base::time::Wall::from_unix_millis(0),
            )
        };
        let ids = broker.publish(&[envelope(1), envelope(2)]).await.unwrap();
        let mut connection = broker.store.connection();
        let stream = broker.stream(1);
        let () = redis::cmd("XGROUP")
            .arg("CREATE")
            .arg(&stream)
            .arg("bot")
            .arg("0")
            .query_async(&mut connection)
            .await
            .unwrap();
        assert!(!claims.delivered(1, ids[0]).await.unwrap(), "not read yet");
        let _: Value = redis::cmd("XREADGROUP")
            .arg("GROUP")
            .arg("bot")
            .arg("a")
            .arg("COUNT")
            .arg(1)
            .arg("STREAMS")
            .arg(&stream)
            .arg(">")
            .query_async(&mut connection)
            .await
            .unwrap();
        assert!(claims.delivered(1, ids[0]).await.unwrap());
        assert!(!claims.delivered(1, ids[1]).await.unwrap());
    }

    #[tokio::test]
    async fn a_published_registry_reads_back_until_it_expires() {
        let Some((_, claims)) = claims("registry").await else {
            return;
        };
        assert_eq!(claims.registry().await.unwrap(), None);
        let mut registry = DeferRegistry::new();
        registry.command(
            Some(ApplicationCommandType::User),
            "Report message",
            DeferMode::Reply { ephemeral: true },
        );
        claims
            .publish_registry(&registry, Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(claims.registry().await.unwrap(), Some(registry));
        // An empty registry replaces it and still says "nothing".
        claims
            .publish_registry(&DeferRegistry::new(), Duration::from_secs(60))
            .await
            .unwrap();
        assert_eq!(claims.registry().await.unwrap(), Some(DeferRegistry::new()));
    }
}

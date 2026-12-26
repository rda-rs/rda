//! Leader-only command sync: with several processes, only the one that
//! holds a lease syncs the commands; the others read the registered IDs.

use std::future::Future;
use std::hash::BuildHasher as _;
use std::time::Duration;

use rda_http::commands::RegisteredCommand;
use rda_model::command::CommandSpec;
use rda_model::id::{ApplicationId, GuildId};
use rda_model::interaction::ApplicationCommandType;
use rda_store::{Expect, StoreError};

use crate::store::LeaderLease;

/// When a client syncs its commands at start-up; set with
/// [`ClientBuilder::command_sync`](super::ClientBuilder::command_sync).
///
/// A single process syncs [on every start](Self::every_start) (the
/// default): the sync compares the registered commands with the local ones
/// first and changes nothing when they match, so a restart costs one
/// request. A bot that runs several processes (for example one per shard
/// range) uses [`leader`](Self::leader), so that a deployment syncs once
/// instead of once per process and the processes do not race each other's
/// bulk overwrites.
#[derive(Clone, Debug, Default)]
#[must_use]
pub struct CommandSyncPolicy {
    leader: Option<LeaderLease>,
}

impl CommandSyncPolicy {
    /// Every process syncs when it starts. The default.
    pub fn every_start() -> Self {
        Self { leader: None }
    }

    /// Only the process that acquires `lease` syncs; the others skip the
    /// sync with a log line.
    ///
    /// The lease is taken per command set: its key is the lease's name,
    /// the sync target (global, the dev guild, or a server with commands of
    /// its own) and a fingerprint of the
    /// normalized commands. So a deployment that changes the commands
    /// syncs again at once, and a process of the same version skips the
    /// sync for the lease's [TTL](LeaderLease::ttl). The leader does not
    /// release the lease after a successful sync (that would let the next
    /// process sync again); it releases it when the sync fails or the bot
    /// is stopped meanwhile, so another process can try.
    ///
    /// The version that started last wins. Its leader gives up the lease
    /// of the version whose commands it replaces, so going back to the
    /// version before (a rollback) brings its commands back at once, too.
    /// Two versions that start at the same time sync one after the other,
    /// never at once. While a deployment replaces the processes one by
    /// one, a process of the old version that starts again brings the old
    /// commands back until the next process of the new version starts.
    ///
    /// The leader writes the IDs of the registered commands to the store
    /// (key `rda:commands:{application}:{target}`), where the other
    /// processes read them for
    /// [`Client::command_ids`](super::Client::command_ids) and command
    /// mentions. A process that finds no IDs for its command set there
    /// (the leader has not finished yet) reads them from Discord with one
    /// request. If the store cannot be reached, the process syncs as if
    /// it were the leader: a sync that finds nothing to change sends no
    /// overwrite, so this costs at most a duplicate request.
    ///
    /// ```no_run
    /// # async fn run(store: rda::store::Store) -> rda::Result {
    /// use rda::client::{Client, CommandSyncPolicy};
    /// use rda_model::secret::Token;
    ///
    /// Client::builder(Token::from_env()?)
    ///     .store(store.clone())
    ///     .command_sync(CommandSyncPolicy::leader(store.lease("command-sync")))
    ///     .run()
    ///     .await
    /// # }
    /// ```
    pub fn leader(lease: LeaderLease) -> Self {
        Self {
            leader: Some(lease),
        }
    }

    /// The lease of a [`leader`](Self::leader) policy.
    pub fn lease(&self) -> Option<&LeaderLease> {
        self.leader.as_ref()
    }
}

/// What this process does about the sync.
pub(super) enum Claim {
    /// Syncs, and tells the other processes about it.
    Lead,
    /// Syncs without the lease: the store cannot be reached.
    Alone,
    /// Another process syncs; these are the registered commands.
    Follow(Option<Vec<RegisteredCommand>>),
}

/// How long the turn to sync is held unless it is renewed: how long the
/// others wait for a process that died during its sync.
const TURN_TTL: Duration = Duration::from_secs(60);

/// How often a process that waits for its turn asks again.
const TURN_POLL: Duration = Duration::from_secs(1);

/// What a record starts with while the sync it names still runs.
const SYNCING: &str = "syncing ";

/// The part of this process in the command sync of the bot's processes.
///
/// Two leases are involved. The one of the *version* (of the command set)
/// is taken once per deployment and kept, so the other processes of the
/// version skip the sync. The *turn* is taken for the time of one sync, so
/// two versions that start at the same time sync one after the other.
///
/// The record in the store names the version whose commands are
/// registered. A process that syncs another version gives up the lease of
/// the one it replaces, so going back to that one syncs again.
///
/// It is kept outside the work that syncs, so that
/// [`give_up`](Self::give_up) works when that work was dropped half-way.
#[derive(Debug)]
pub(super) struct Leadership {
    lease: LeaderLease,
    owner: String,
    /// Where the commands go: `global` or the dev guild's ID.
    target: String,
    fingerprint: String,
    /// The key of the record of the registered commands.
    registry: String,
}

impl Leadership {
    /// The part of this process in the sync of `commands` to `guild` (or
    /// globally); `None` when every process syncs.
    pub(super) fn new(
        policy: &CommandSyncPolicy,
        application: ApplicationId,
        guild: Option<GuildId>,
        commands: &[CommandSpec],
    ) -> Option<Self> {
        let lease = policy.leader.clone()?;
        let target = guild.map_or_else(|| "global".to_owned(), |guild| guild.get().to_string());
        let now = lease.store().clock().mono();
        Some(Self {
            owner: format!("rda-{:016x}", std::hash::RandomState::new().hash_one(now)),
            fingerprint: format!("{:016x}", fingerprint(commands)),
            registry: format!("rda:commands:{}:{target}", application.get()),
            target,
            lease,
        })
    }

    /// The key of the lease of the command set `fingerprint`.
    fn version_key(&self, fingerprint: &str) -> String {
        self.lease.key(&format!("{}:{fingerprint}", self.target))
    }

    /// The key of the lease that the process syncing right now holds.
    fn turn_key(&self) -> String {
        self.lease.key(&format!("{}:turn", self.target))
    }

    /// Decides whether this process syncs. If it does, waits for its turn:
    /// a process of another version may be syncing.
    pub(super) async fn claim(&self) -> Claim {
        let key = self.version_key(&self.fingerprint);
        let leases = self.lease.store().leases();
        match leases
            .acquire(&key, &self.owner, self.lease.duration())
            .await
        {
            Ok(Some(_)) => {
                self.take_turn().await;
                self.replace_version().await;
                Claim::Lead
            }
            Ok(None) => {
                tracing::info!(
                    lease = %key,
                    "another process holds the command sync lease; skipping the sync"
                );
                Claim::Follow(self.registered().await)
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "the command sync lease could not be read; syncing the commands anyway"
                );
                Claim::Alone
            }
        }
    }

    /// Waits until no other process syncs.
    async fn take_turn(&self) {
        let (store, key) = (self.lease.store(), self.turn_key());
        let mut waiting = false;
        loop {
            match store.leases().acquire(&key, &self.owner, TURN_TTL).await {
                Ok(Some(_)) => return,
                Ok(None) => {
                    if !std::mem::replace(&mut waiting, true) {
                        tracing::info!(
                            "a process with other commands is syncing them; waiting until it is \
                             done"
                        );
                    }
                    store.clock().sleep(TURN_POLL).await;
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        "could not check whether another process syncs the commands; syncing \
                         them anyway"
                    );
                    return;
                }
            }
        }
    }

    /// Records that the commands of this version replace the registered
    /// ones, and gives up the lease of the version they belong to.
    async fn replace_version(&self) {
        let replaced = async {
            let (kv, leases) = (self.lease.store().kv(), self.lease.store().leases());
            let entry = kv.get(&self.registry).await?;
            if let Some(live) = entry.as_ref().and_then(|entry| version(&entry.value)) {
                if live == self.fingerprint {
                    return Ok(());
                }
                if let Some(lease) = leases.current(&self.version_key(live)).await? {
                    leases.release(&lease).await?;
                }
            }
            // From here on the registered commands may be of either
            // version. If this process dies, the next one that syncs still
            // finds whose lease to give up.
            let record = format!("{SYNCING}{}\n", self.fingerprint);
            kv.put(&self.registry, record.into_bytes(), None, Expect::Any)
                .await?;
            Ok::<_, StoreError>(())
        };
        if let Err(error) = replaced.await {
            tracing::warn!(
                %error,
                "could not give up the command sync lease of the version before this one; going \
                 back to it within the lease's TTL may not sync its commands"
            );
        }
    }

    /// Runs `sync`, keeping the turn as long as it takes (a sync that hits
    /// a rate limit waits).
    pub(super) async fn hold<T>(&self, sync: impl Future<Output = T>) -> T {
        let (store, key) = (self.lease.store(), self.turn_key());
        let renew = async {
            loop {
                store.clock().sleep(TURN_TTL / 3).await;
                match store.leases().acquire(&key, &self.owner, TURN_TTL).await {
                    Ok(Some(_)) => {}
                    Ok(None) => tracing::warn!(
                        "another process started to sync its commands before this one was done"
                    ),
                    Err(error) => {
                        tracing::warn!(%error, "could not renew the lease of a command sync");
                    }
                }
            }
        };
        tokio::select! {
            done = sync => done,
            () = renew => unreachable!("renews until the sync is done"),
        }
    }

    /// The commands the leader recorded for this command set, if any.
    async fn registered(&self) -> Option<Vec<RegisteredCommand>> {
        let entry = match self.lease.store().kv().get(&self.registry).await {
            Ok(entry) => entry?,
            Err(error) => {
                tracing::warn!(%error, "the registered command IDs could not be read from the store");
                return None;
            }
        };
        decode(&entry.value, &self.fingerprint)
    }

    /// Records the synced `commands` for the other processes and ends the
    /// turn. If they cannot be recorded, the next process syncs again.
    pub(super) async fn publish(&self, commands: &[RegisteredCommand]) {
        let value = encode(&self.fingerprint, commands);
        let kv = self.lease.store().kv();
        if let Err(error) = kv.put(&self.registry, value, None, Expect::Any).await {
            tracing::warn!(%error, "the registered command IDs could not be written to the store");
            self.release(&self.version_key(&self.fingerprint)).await;
        }
        self.release(&self.turn_key()).await;
    }

    /// Gives up the leases of this process after a sync that failed or was
    /// cut short, so that another process can try.
    pub(super) async fn give_up(&self) {
        self.release(&self.version_key(&self.fingerprint)).await;
        self.release(&self.turn_key()).await;
    }

    /// Releases the lease `key` if this process holds it.
    async fn release(&self, key: &str) {
        let leases = self.lease.store().leases();
        let released = async {
            match leases.current(key).await? {
                Some(held) if *held.owner == *self.owner => leases.release(&held).await,
                _ => Ok(()),
            }
        };
        if let Err(error) = released.await {
            tracing::warn!(%error, lease = %key, "a command sync lease could not be released");
        }
    }
}

/// The fingerprint of the command set that a record is about, whether its
/// sync is done or not.
fn version(record: &[u8]) -> Option<&str> {
    let first = std::str::from_utf8(record).ok()?.lines().next()?;
    Some(first.strip_prefix(SYNCING).unwrap_or(first))
}

/// The record the leader writes for the other processes: the
/// fingerprint on the first line, then `{id} {type} {name}` per command
/// (a name has no line break, but a context menu name can have spaces).
fn encode(fingerprint: &str, commands: &[RegisteredCommand]) -> Vec<u8> {
    let mut text = format!("{fingerprint}\n");
    for command in commands {
        text.push_str(&format!(
            "{} {} {}\n",
            command.id.get(),
            command.kind.value(),
            command.name
        ));
    }
    text.into_bytes()
}

/// The commands of a record written by [`encode`] for `fingerprint`;
/// `None` for a record of another command set or one that cannot be read.
fn decode(bytes: &[u8], fingerprint: &str) -> Option<Vec<RegisteredCommand>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    if lines.next()? != fingerprint {
        return None;
    }
    lines
        .map(|line| {
            let mut parts = line.splitn(3, ' ');
            let id = parts.next()?.parse().ok()?;
            let kind = ApplicationCommandType::from_value(parts.next()?.parse().ok()?);
            let name = parts.next()?;
            Some(RegisteredCommand::new(id, name, kind))
        })
        .collect()
}

/// A fingerprint of the normalized `commands` that is the same in every
/// process and build: FNV-1a over their JSON.
fn fingerprint(commands: &[CommandSpec]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = OFFSET;
    for spec in commands {
        let json = spec.normalized().as_value().to_string();
        for byte in json.bytes().chain([0]) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(PRIME);
        }
    }
    hash
}

#[cfg(test)]
mod tests {
    use rda_model::command::{CommandKind, CommandSpec};

    use rda_http::commands::RegisteredCommand;
    use rda_model::id::CommandId;

    use super::{SYNCING, decode, encode, fingerprint, version};

    #[test]
    fn registry_round_trips() {
        let commands = vec![
            RegisteredCommand::new(CommandId::new(77).unwrap(), "ping", CommandKind::Slash),
            RegisteredCommand::new(
                CommandId::new(78).unwrap(),
                "Show profile",
                CommandKind::User,
            ),
        ];
        let bytes = encode("00ff", &commands);
        assert_eq!(decode(&bytes, "00ff"), Some(commands));
        assert_eq!(decode(&bytes, "0100"), None, "another command set");
        assert_eq!(decode(b"00ff\nbroken", "00ff"), None);
        assert_eq!(version(&bytes), Some("00ff"));
        // A record of a sync that still runs has no commands yet, but
        // names the version.
        let running = format!("{SYNCING}00ff\n").into_bytes();
        assert_eq!(decode(&running, "00ff"), None);
        assert_eq!(version(&running), Some("00ff"));
        assert_eq!(version(b""), None);
    }

    #[test]
    fn fingerprint_follows_the_definitions() {
        let ping = CommandSpec::slash("ping", "Checks the latency");
        let info = CommandSpec::slash("info", "Shows the bot's details");
        let one = fingerprint(std::slice::from_ref(&ping));
        assert_eq!(one, fingerprint(std::slice::from_ref(&ping)));
        assert_ne!(one, fingerprint(&[ping.clone(), info]));
        assert_ne!(one, fingerprint(&[CommandSpec::slash("ping", "Checks it")]));
        assert_ne!(one, fingerprint(&[]));
    }

    /// The registry RDA 0.1.1 wrote for the commands in the test below. The
    /// fingerprint is part of a lease's key too, so processes of two
    /// versions agree on who syncs only while it stays the same.
    const RELEASED: &[u8] = b"\
        2b6c9f4504a20709\n\
        77 1 ping\n\
        78 2 Show profile\n";

    #[test]
    fn a_registry_of_the_released_version_is_read_and_written() {
        let commands = vec![
            RegisteredCommand::new(CommandId::new(77).unwrap(), "ping", CommandKind::Slash),
            RegisteredCommand::new(
                CommandId::new(78).unwrap(),
                "Show profile",
                CommandKind::User,
            ),
        ];
        let specs = [
            CommandSpec::slash("ping", "Checks the latency"),
            CommandSpec::slash("info", "Shows the bot's details"),
        ];
        let hash = format!("{:016x}", fingerprint(&specs));
        assert_eq!(encode(&hash, &commands), RELEASED);
        assert_eq!(decode(RELEASED, &hash), Some(commands));
    }
}

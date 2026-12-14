//! Leader-only command sync: with several processes, only the one that
//! holds a lease syncs the commands; the others read the registered IDs.

use std::fmt;
use std::hash::BuildHasher;

use rda_http::commands::RegisteredCommand;
use rda_model::command::CommandSpec;
use rda_model::id::{ApplicationId, GuildId};
use rda_store::{Expect, Lease};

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
    /// the sync target (global or the dev guild) and a fingerprint of the
    /// normalized commands. So a deployment that changes the commands
    /// syncs again at once, even while the processes of the previous
    /// version still hold their lease, and a process of the same version
    /// skips the sync for the lease's [TTL](LeaderLease::ttl). The leader
    /// does not release the lease after a successful sync (that would let
    /// the next process sync again); it releases it when the sync fails,
    /// so another process can try.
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
    /// Syncs; holds the lease, if the policy has one.
    Lead(Option<Held>),
    /// Another process syncs; these are the registered commands.
    Follow(Option<Vec<RegisteredCommand>>),
}

/// A lease this process took to sync.
pub(super) struct Held {
    lease: LeaderLease,
    taken: Lease,
    registry: String,
    fingerprint: String,
}

impl fmt::Debug for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Held")
            .field("key", &self.taken.key)
            .finish_non_exhaustive()
    }
}

/// Decides whether this process syncs `commands` to `guild` (or
/// globally).
pub(super) async fn claim(
    policy: &CommandSyncPolicy,
    application: ApplicationId,
    guild: Option<GuildId>,
    commands: &[CommandSpec],
) -> Claim {
    let Some(lease) = &policy.leader else {
        return Claim::Lead(None);
    };
    let target = guild.map_or_else(|| "global".to_owned(), |guild| guild.get().to_string());
    let fingerprint = format!("{:016x}", fingerprint(commands));
    let key = lease.key(&format!("{target}:{fingerprint}"));
    let registry = format!("rda:commands:{}:{target}", application.get());
    let store = lease.store();
    let owner = format!(
        "rda-{:016x}",
        std::hash::RandomState::new().hash_one(store.clock().mono())
    );
    match store.leases().acquire(&key, &owner, lease.duration()).await {
        Ok(Some(taken)) => Claim::Lead(Some(Held {
            lease: lease.clone(),
            taken,
            registry,
            fingerprint,
        })),
        Ok(None) => {
            tracing::info!(
                lease = %key,
                "another process holds the command sync lease; skipping the sync"
            );
            Claim::Follow(read_registry(lease, &registry, &fingerprint).await)
        }
        Err(error) => {
            tracing::warn!(
                %error,
                "the command sync lease could not be read; syncing the commands anyway"
            );
            Claim::Lead(None)
        }
    }
}

/// The commands the leader recorded for this command set, if any.
async fn read_registry(
    lease: &LeaderLease,
    key: &str,
    fingerprint: &str,
) -> Option<Vec<RegisteredCommand>> {
    let entry = match lease.store().kv().get(key).await {
        Ok(entry) => entry?,
        Err(error) => {
            tracing::warn!(%error, "the registered command IDs could not be read from the store");
            return None;
        }
    };
    decode(&entry.value, fingerprint)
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
            command.kind,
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
            Some(RegisteredCommand {
                id: parts.next()?.parse().ok()?,
                kind: parts.next()?.parse().ok()?,
                name: parts.next()?.to_owned(),
            })
        })
        .collect()
}

impl Held {
    /// Records the synced `commands` for the other processes. A failure
    /// is logged: they then read the IDs from Discord.
    pub(super) async fn publish(self, commands: &[RegisteredCommand]) {
        let value = encode(&self.fingerprint, commands);
        if let Err(error) = self
            .lease
            .store()
            .kv()
            .put(&self.registry, value, None, Expect::Any)
            .await
        {
            tracing::warn!(%error, "the registered command IDs could not be written to the store");
        }
    }

    /// Gives the lease up after a failed sync, so another process can
    /// try.
    pub(super) async fn release(self) {
        if let Err(error) = self.lease.store().leases().release(&self.taken).await {
            tracing::warn!(%error, "the command sync lease could not be released");
        }
    }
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
    use rda_model::command::CommandSpec;

    use rda_http::commands::RegisteredCommand;
    use rda_model::id::CommandId;

    use super::{decode, encode, fingerprint};

    #[test]
    fn registry_round_trips() {
        let commands = vec![
            RegisteredCommand {
                id: CommandId::new(77).unwrap(),
                name: "ping".to_owned(),
                kind: 1,
            },
            RegisteredCommand {
                id: CommandId::new(78).unwrap(),
                name: "Show profile".to_owned(),
                kind: 2,
            },
        ];
        let bytes = encode("00ff", &commands);
        assert_eq!(decode(&bytes, "00ff"), Some(commands));
        assert_eq!(decode(&bytes, "0100"), None, "another command set");
        assert_eq!(decode(b"00ff\nbroken", "00ff"), None);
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
}

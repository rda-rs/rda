//! Crash-loop protection across restarts: a marker in the bot's store that
//! remembers a fatal error.
//!
//! Not part of the public API: the other crates of RDA use it, and it may
//! change in any release.
//!
//! An orchestrator restarts a process that exits, so a bot whose token was
//! revoked or whose intents are not allowed would otherwise reconnect to
//! Discord in a tight loop, each time spending a session start and adding
//! to the invalid request count. When a run ends with an error its owner
//! must fix (a rejected token, intents Discord refuses, a wrong shard
//! setting), the process [records](FatalMarkers::record) a marker under a
//! key derived from the token. The next start with the same token reads it
//! ([`pending`](FatalMarkers::pending)) and waits before it contacts
//! Discord: [1 minute](FIRST_DELAY) after the first fatal error, doubling
//! with each one that follows with the same settings, up to
//! [30 minutes](MAX_DELAY). The wait is measured from when the marker was
//! written, in store time ([`Kv::now`]), so restarting does not shorten
//! it.
//!
//! - **Changed settings start at once.** The marker records a fingerprint
//!   of the gateway intents and the shard range set in code or
//!   configuration; a start with different ones does not wait. A new token
//!   has a different key, so it never waits either.
//! - **Cleared once the bot is up.** The owner [clears](FatalMarkers::clear)
//!   the marker as soon as every shard of a run was ready, and it expires
//!   [24 hours](MARKER_TTL) after it was written. An operator who fixed the
//!   cause can also delete it by hand ([`remove`](FatalMarkers::remove)).
//! - **Never in the way.** A store that cannot be reached, or a marker that
//!   cannot be read, only logs a warning; [`pending`](FatalMarkers::pending)
//!   then reports no wait.
//!
//! The RDA client (`rda::client`) and the gateway proxy (`rda-proxy
//! gateway`) both use this protocol, so a marker written by one is honoured
//! by the other when they share a store and a token.
//!
//! The marker key is `rda:fatal:` followed by 32 hex digits of an
//! HMAC-SHA-256 of the token under a fixed key: the token cannot be read
//! back from it. The value is a small line-based text record.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Wall;
use rda_model::gateway::Intents;
use rda_model::secret::Token;
use rda_store::StoreError;
use rda_store::kv::{Expect, Kv};

/// The wait after the first fatal error: 1 minute.
pub const FIRST_DELAY: Duration = Duration::from_secs(60);

/// The longest wait, however many fatal errors came before: 30 minutes.
pub const MAX_DELAY: Duration = Duration::from_secs(30 * 60);

/// How long a marker lives without being cleared: 24 hours.
pub const MARKER_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// The version line of the stored format.
const FORMAT: &str = "rda-fatal-1";

/// The fixed HMAC key of the fingerprints, so they are stable across
/// processes and versions.
const FINGERPRINT_KEY: &[u8] = b"rda fatal marker v1";

/// The longest reason stored, in bytes.
const MAX_REASON: usize = 512;

/// The wait before connecting after `count` fatal errors in a row with the
/// same settings: [`FIRST_DELAY`], doubling with each error, at most
/// [`MAX_DELAY`]. A count of zero waits as long as a count of one.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
/// use rda_gateway::persist::fatal::{MAX_DELAY, delay};
///
/// assert_eq!(delay(1), Duration::from_secs(60));
/// assert_eq!(delay(3), Duration::from_secs(240));
/// assert_eq!(delay(100), MAX_DELAY);
/// ```
#[must_use]
pub fn delay(count: u32) -> Duration {
    let doublings = count.saturating_sub(1).min(16);
    FIRST_DELAY.saturating_mul(1 << doublings).min(MAX_DELAY)
}

/// A recorded fatal error, as stored.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Marker {
    /// How many fatal errors in a row had the same settings.
    count: u32,
    /// When it was written, in store time.
    at: Wall,
    /// The fingerprint of the settings of the run that failed.
    settings: String,
    /// What went wrong.
    reason: String,
}

impl Marker {
    fn encode(&self) -> Vec<u8> {
        format!(
            "{FORMAT}\n{}\n{}\n{}\n{}",
            self.count,
            self.at.as_unix_millis(),
            self.settings,
            self.reason
        )
        .into_bytes()
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.splitn(5, '\n');
        if lines.next()? != FORMAT {
            return None;
        }
        Some(Self {
            count: lines.next()?.parse().ok()?,
            at: Wall::from_unix_millis(lines.next()?.parse().ok()?),
            settings: lines.next()?.to_owned(),
            reason: lines.next()?.to_owned(),
        })
    }
}

/// A wait a marker asks for before the process may contact Discord; see
/// [`FatalMarkers::pending`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FatalWait {
    /// How much longer to wait.
    pub remaining: Duration,
    /// What went wrong in the run that recorded the marker.
    pub reason: String,
}

/// A stored marker as an operator sees it; see [`FatalMarkers::status`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FatalStatus {
    /// How many fatal errors in a row had the same settings.
    pub count: u32,
    /// When the last one was recorded, in store time.
    pub recorded_at: Wall,
    /// What went wrong.
    pub reason: String,
    /// Whether the marker was written with the intents and shard range of
    /// these [`FatalMarkers`]. A start with other settings does not wait.
    pub same_settings: bool,
    /// How much longer a start with these settings waits; zero when the
    /// wait is over or the settings differ.
    pub remaining: Duration,
}

/// The fatal error marker of one bot token and its settings, in a [`Kv`]
/// every process of the bot shares.
///
/// Build it with the token, the gateway intents and, when the process runs
/// a fixed shard range, [`shards`](Self::shards). Before connecting, ask
/// [`pending`](Self::pending) and wait as long as it says; when a run ends
/// with an error its owner must fix, [`record`](Self::record) it; once
/// every shard of a run was ready, [`clear`](Self::clear) it.
///
/// # Examples
///
/// ```
/// # async fn run(kv: std::sync::Arc<dyn rda_store::kv::Kv>) {
/// use rda_gateway::persist::fatal::FatalMarkers;
/// use rda_model::gateway::Intents;
/// use rda_model::secret::Token;
///
/// let token = Token::new("abc.def").unwrap();
/// let markers = FatalMarkers::new(kv, &token, Intents::GUILDS).shards(0, 4, 8);
/// if let Some(wait) = markers.pending().await {
///     eprintln!("waiting {:?} after: {}", wait.remaining, wait.reason);
/// }
/// // ... the run fails with a rejected token:
/// markers.record("the bot token is invalid").await;
/// # }
/// ```
pub struct FatalMarkers {
    kv: Arc<dyn Kv>,
    key: String,
    intents: Intents,
    settings: String,
}

impl fmt::Debug for FatalMarkers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FatalMarkers")
            .field("key", &self.key)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// The first 16 bytes of `bytes` as hex digits.
fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The fingerprint of `intents` with `shards` (`auto` or
/// `start..end/total`).
fn fingerprint(intents: Intents, shards: &str) -> String {
    hex(&rda_rt::crypto::hmac_sha256(
        FINGERPRINT_KEY,
        format!("intents={};shards={shards}", intents.bits()).as_bytes(),
    ))
}

impl FatalMarkers {
    /// The marker of `token` in `kv`, for a run with `intents` and the
    /// shard count Discord recommends (no fixed range; see
    /// [`shards`](Self::shards)).
    ///
    /// The key is derived from the token with HMAC-SHA-256, so neither the
    /// key nor the stored value shows the token.
    pub fn new(kv: Arc<dyn Kv>, token: &Token, intents: Intents) -> Self {
        let token = rda_rt::crypto::hmac_sha256(FINGERPRINT_KEY, token.expose_secret().as_bytes());
        Self {
            kv,
            key: format!("rda:fatal:{}", hex(&token)),
            intents,
            settings: fingerprint(intents, "auto"),
        }
    }

    /// For a run of the fixed shard range `start..end` of `total`, as set
    /// in code or configuration (not a range scaled by a reshard). A marker
    /// recorded with another range, or with none, does not delay a start
    /// with this one.
    #[must_use]
    pub fn shards(mut self, start: u32, end: u32, total: u32) -> Self {
        self.settings = fingerprint(self.intents, &format!("{start}..{end}/{total}"));
        self
    }

    /// The store key of the marker: `rda:fatal:` and 32 hex digits derived
    /// from the token. Useful to find or delete it with the store's own
    /// tools.
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The wait before this run may contact Discord, if an earlier run
    /// with the same token and settings ended with a fatal error less than
    /// its [`delay`] ago; `None` otherwise.
    ///
    /// A store that fails, or a marker that cannot be read, logs a warning
    /// and returns `None`: the protection never blocks a start by itself.
    /// A marker written with other settings logs that it is ignored. A
    /// marker from the future (the store's clock went back) waits at most
    /// the full delay.
    pub async fn pending(&self) -> Option<FatalWait> {
        let marker = self.read_logged().await?;
        if marker.settings != self.settings {
            tracing::info!(
                "the last run ended with a fatal error, but the intents or shards changed since; \
                 connecting at once"
            );
            return None;
        }
        let now = self.now_logged().await?;
        let remaining = remaining(&marker, now);
        (!remaining.is_zero()).then_some(FatalWait {
            remaining,
            reason: marker.reason,
        })
    }

    /// Records that this run ended with the fatal error `reason`.
    ///
    /// The count goes up by one when the stored marker has the same
    /// settings, and starts at one otherwise. Line breaks in `reason` are
    /// replaced with spaces and it is cut to 512 bytes. A store that fails
    /// logs a warning; nothing is returned, because the run is ending
    /// anyway.
    pub async fn record(&self, reason: &str) {
        let Some(at) = self.now_logged().await else {
            return;
        };
        let count = match self.read_logged().await {
            Some(marker) if marker.settings == self.settings => marker.count.saturating_add(1),
            _ => 1,
        };
        let mut reason = reason.replace(['\n', '\r'], " ");
        if reason.len() > MAX_REASON {
            let mut end = MAX_REASON;
            while !reason.is_char_boundary(end) {
                end -= 1;
            }
            reason.truncate(end);
        }
        let marker = Marker {
            count,
            at,
            settings: self.settings.clone(),
            reason,
        };
        match self
            .kv
            .put(&self.key, marker.encode(), Some(MARKER_TTL), Expect::Any)
            .await
        {
            Ok(_) => tracing::warn!(
                wait_secs = delay(count).as_secs(),
                "recorded the fatal error; a restart with the same token and settings waits \
                 before it connects to Discord"
            ),
            Err(error) => tracing::warn!(%error, "cannot record the fatal error in the store"),
        }
    }

    /// Deletes the marker because the bot started fine. A store that fails
    /// logs a warning; the marker then expires by itself.
    pub async fn clear(&self) {
        if let Err(error) = self.kv.delete(&self.key, Expect::Any).await {
            tracing::warn!(%error, "cannot delete the fatal error marker from the store");
        }
    }

    /// The stored marker of this token, if any, with what it means for a
    /// start with these settings. For tools that show it to an operator.
    ///
    /// # Errors
    ///
    /// A [`StoreError`] when the store fails, or of kind
    /// [`Corrupt`](rda_store::StoreErrorKind::Corrupt) when the stored
    /// value is not a marker.
    pub async fn status(&self) -> Result<Option<FatalStatus>, StoreError> {
        let Some(entry) = self.kv.get(&self.key).await? else {
            return Ok(None);
        };
        let marker = Marker::decode(&entry.value).ok_or_else(|| {
            StoreError::corrupt(format!(
                "the value under {} is not a fatal error marker",
                self.key
            ))
        })?;
        let now = self.kv.now().await?;
        let same_settings = marker.settings == self.settings;
        Ok(Some(FatalStatus {
            count: marker.count,
            recorded_at: marker.at,
            same_settings,
            remaining: if same_settings {
                remaining(&marker, now)
            } else {
                Duration::ZERO
            },
            reason: marker.reason,
        }))
    }

    /// Deletes the marker by hand, after the cause was fixed: the next
    /// start connects at once. Returns whether there was one.
    ///
    /// # Errors
    ///
    /// A [`StoreError`] when the store fails.
    pub async fn remove(&self) -> Result<bool, StoreError> {
        self.kv.delete(&self.key, Expect::Any).await
    }

    async fn read_logged(&self) -> Option<Marker> {
        match self.kv.get(&self.key).await {
            Ok(entry) => {
                let entry = entry?;
                let marker = Marker::decode(&entry.value);
                if marker.is_none() {
                    tracing::warn!(
                        "ignoring a fatal error marker in the store that cannot be read"
                    );
                }
                marker
            }
            Err(error) => {
                tracing::warn!(%error, "cannot read the fatal error marker from the store");
                None
            }
        }
    }

    async fn now_logged(&self) -> Option<Wall> {
        match self.kv.now().await {
            Ok(now) => Some(now),
            Err(error) => {
                tracing::warn!(%error, "cannot read the store's time for the fatal error marker");
                None
            }
        }
    }
}

/// How much of `marker`'s delay is left at `now`.
fn remaining(marker: &Marker, now: Wall) -> Duration {
    let elapsed = now.checked_duration_since(marker.at).unwrap_or_default();
    delay(marker.count).saturating_sub(elapsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    use rda_rt::test::TestClock;
    use rda_store::Memory;

    fn markers(kv: &Arc<Memory>, token: &str, intents: Intents) -> FatalMarkers {
        let kv: Arc<dyn Kv> = Arc::clone(kv) as Arc<dyn Kv>;
        FatalMarkers::new(kv, &Token::new(token).unwrap(), intents)
    }

    #[test]
    fn the_wait_doubles_up_to_half_an_hour() {
        assert_eq!(delay(0), Duration::from_secs(60));
        assert_eq!(delay(1), Duration::from_secs(60));
        assert_eq!(delay(2), Duration::from_secs(120));
        assert_eq!(delay(5), Duration::from_secs(960));
        assert_eq!(delay(6), MAX_DELAY);
        assert_eq!(delay(u32::MAX), MAX_DELAY);
    }

    #[test]
    fn markers_round_trip_and_garbage_is_refused() {
        let marker = Marker {
            count: 3,
            at: Wall::from_unix_millis(1_700_000_000_000),
            settings: "ab12".into(),
            reason: "the token was rejected: Über".into(),
        };
        assert_eq!(Marker::decode(&marker.encode()), Some(marker));
        assert_eq!(Marker::decode(b"something else"), None);
        assert_eq!(Marker::decode(b"rda-fatal-1\nx\n1\nab\nr"), None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_fatal_error_delays_the_next_start_with_the_same_settings() {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let kv = Arc::new(Memory::new(Arc::new(clock.clone())));
        let bot = markers(&kv, "abc.def", Intents::GUILDS);
        assert_eq!(bot.pending().await, None);

        bot.record("the token was rejected").await;
        let wait = bot.pending().await.unwrap();
        assert_eq!(wait.remaining, FIRST_DELAY);
        assert_eq!(wait.reason, "the token was rejected");
        assert!(!bot.key().contains("abc"), "the key never shows the token");
        assert!(bot.key().starts_with("rda:fatal:"));
        assert_eq!(bot.key().len(), "rda:fatal:".len() + 32);

        clock.advance(Duration::from_secs(45)).await;
        assert_eq!(
            bot.pending().await.unwrap().remaining,
            Duration::from_secs(15)
        );
        // Other settings or another token: no wait.
        assert_eq!(
            markers(&kv, "abc.def", Intents::GUILD_MESSAGES)
                .pending()
                .await,
            None
        );
        assert_eq!(
            markers(&kv, "abc.def", Intents::GUILDS)
                .shards(0, 1, 2)
                .pending()
                .await,
            None
        );
        assert_eq!(
            markers(&kv, "abc.deg", Intents::GUILDS).pending().await,
            None
        );

        clock.advance(Duration::from_secs(15)).await;
        assert_eq!(bot.pending().await, None);
        bot.record("the token was rejected").await;
        assert_eq!(bot.pending().await.unwrap().remaining, delay(2));

        bot.clear().await;
        assert_eq!(bot.pending().await, None);
        bot.record("again").await;
        assert_eq!(
            bot.pending().await.unwrap().remaining,
            FIRST_DELAY,
            "counting restarts"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn operators_see_and_remove_the_marker() {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let kv = Arc::new(Memory::new(Arc::new(clock.clone())));
        let bot = markers(&kv, "abc.def", Intents::GUILDS).shards(0, 2, 4);
        assert_eq!(bot.status().await.unwrap(), None);
        assert!(!bot.remove().await.unwrap());

        bot.record("first\nline").await;
        bot.record("the token was rejected").await;
        clock.advance(Duration::from_secs(20)).await;
        let status = bot.status().await.unwrap().unwrap();
        assert_eq!(status.count, 2);
        assert_eq!(status.reason, "the token was rejected");
        assert_eq!(
            status.recorded_at,
            Wall::from_unix_millis(1_700_000_000_000)
        );
        assert!(status.same_settings);
        assert_eq!(status.remaining, Duration::from_secs(100));

        let other = markers(&kv, "abc.def", Intents::GUILDS);
        let seen = other.status().await.unwrap().unwrap();
        assert!(!seen.same_settings);
        assert_eq!(seen.remaining, Duration::ZERO);

        assert!(other.remove().await.unwrap(), "one key per token");
        assert_eq!(bot.pending().await, None);

        kv.put(bot.key(), b"garbage".to_vec(), None, Expect::Any)
            .await
            .unwrap();
        assert!(bot.status().await.is_err());
        assert_eq!(bot.pending().await, None, "never in the way");
    }

    /// The marker RDA 0.1.1 stored in the test below, and its key. When the
    /// test fails, a bot that is updated after a fatal error starts without
    /// the wait: go on reading this form, under this key.
    const RELEASED: &[u8] = b"\
        rda-fatal-1\n1\n\
        1700000000000\n\
        3c2a550ce5f0658c10c4bc386b7346db\n\
        the token was rejected";
    const RELEASED_KEY: &str = "rda:fatal:a6884030cdaca42ec7e80297723669b1";

    #[tokio::test(start_paused = true)]
    async fn a_marker_of_the_released_version_delays_the_start() {
        let clock = TestClock::new(Wall::from_unix_millis(1_700_000_000_000));
        let kv = Arc::new(Memory::new(Arc::new(clock.clone())));
        let bot = markers(&kv, "abc.def", Intents::GUILDS).shards(0, 4, 8);
        bot.record("the token was rejected").await;
        let written = kv.get(bot.key()).await.unwrap().unwrap().value;
        assert_eq!((bot.key(), &written[..]), (RELEASED_KEY, RELEASED));

        bot.clear().await;
        kv.put(RELEASED_KEY, RELEASED.to_vec(), None, Expect::Any)
            .await
            .unwrap();
        let wait = bot.pending().await.unwrap();
        assert_eq!(wait.remaining, FIRST_DELAY);
        assert_eq!(wait.reason, "the token was rejected");
    }
}

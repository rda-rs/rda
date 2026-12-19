//! Crash-loop protection across restarts: a marker in the bot's
//! [`Store`](crate::store::Store) that remembers a fatal error.
//!
//! An orchestrator restarts a process that exits, so a bot whose token was
//! revoked or whose intents are not allowed would otherwise reconnect to
//! Discord in a tight loop, each time spending a session start and adding
//! to the invalid request count. When a run ends with an error its owner
//! must fix ([`Culprit::Config`](crate::error::Culprit::Config)), the
//! client writes a marker under a key derived from the token. The next
//! start with the same token reads it and waits before it contacts
//! Discord: 1 minute after the first fatal error, doubling with each one
//! that follows with the same settings, up to 30 minutes. The wait is
//! measured from when the marker was written, in store time, so restarting
//! does not shorten it.
//!
//! - **Changed settings start at once.** The marker records a fingerprint
//!   of the gateway intents and the shard range set in code or
//!   configuration; a start with different ones does not wait. A new token
//!   has a different key, so it never waits either.
//! - **Cleared once the bot is up.** The marker is deleted as soon as every
//!   shard of a run was ready, and it expires 24 hours after it was
//!   written.
//! - **Never in the way.** A store that cannot be reached, or a marker that
//!   cannot be read, only logs a warning; the client then starts as if
//!   there were none.

use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Wall;
use rda_model::gateway::Intents;
use rda_model::secret::Token;
use rda_store::kv::{Expect, Kv};

/// The wait after the first fatal error.
pub(crate) const FIRST_DELAY: Duration = Duration::from_secs(60);

/// The longest wait, however many fatal errors came before.
pub(crate) const MAX_DELAY: Duration = Duration::from_secs(30 * 60);

/// How long a marker lives without being cleared.
const MARKER_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// The version line of the stored format.
const FORMAT: &str = "rda-fatal-1";

/// The fixed HMAC key of the fingerprints, so they are stable across
/// processes and versions.
const FINGERPRINT_KEY: &[u8] = b"rda fatal marker v1";

/// The longest reason stored.
const MAX_REASON: usize = 512;

/// A recorded fatal error.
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

/// The wait before connecting after `count` fatal errors in a row.
pub(crate) fn delay(count: u32) -> Duration {
    let doublings = count.saturating_sub(1).min(16);
    FIRST_DELAY.saturating_mul(1 << doublings).min(MAX_DELAY)
}

/// A wait the marker asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Wait {
    /// How much longer to wait.
    pub(crate) remaining: Duration,
    /// The recorded reason.
    pub(crate) reason: String,
}

/// The fatal marker of one bot token and its settings.
pub(crate) struct FatalMarkers {
    kv: Arc<dyn Kv>,
    key: String,
    settings: String,
}

impl FatalMarkers {
    /// The marker of `token` in `kv`, for a run with `intents` and
    /// `shards` (the range set in code or configuration, if any).
    pub(crate) fn new(
        kv: Arc<dyn Kv>,
        token: &Token,
        intents: Intents,
        shards: Option<crate::config::ShardRange>,
    ) -> Self {
        let hex = |bytes: &[u8]| -> String {
            bytes
                .iter()
                .take(16)
                .map(|byte| format!("{byte:02x}"))
                .collect()
        };
        let token = rda_rt::crypto::hmac_sha256(FINGERPRINT_KEY, token.expose_secret().as_bytes());
        let shards = shards.map_or_else(
            || "auto".to_owned(),
            |range| format!("{}..{}/{}", range.start(), range.end(), range.total()),
        );
        let settings = rda_rt::crypto::hmac_sha256(
            FINGERPRINT_KEY,
            format!("intents={};shards={shards}", intents.bits()).as_bytes(),
        );
        Self {
            kv,
            key: format!("rda:fatal:{}", hex(&token)),
            settings: hex(&settings),
        }
    }

    /// The wait before this run may contact Discord, if an earlier run
    /// with the same token and settings ended with a fatal error recently.
    pub(crate) async fn pending(&self) -> Option<Wait> {
        let marker = self.read().await?;
        if marker.settings != self.settings {
            tracing::info!(
                "the last run ended with a fatal error, but the intents or shards changed since; \
                 connecting at once"
            );
            return None;
        }
        let now = self.now().await?;
        // A marker from the future (the store's clock went back) waits at
        // most the full delay.
        let elapsed = now.checked_duration_since(marker.at).unwrap_or_default();
        let remaining = delay(marker.count).saturating_sub(elapsed);
        (!remaining.is_zero()).then_some(Wait {
            remaining,
            reason: marker.reason,
        })
    }

    /// Records that this run ended with the fatal error `reason`.
    pub(crate) async fn record(&self, reason: &str) {
        let Some(at) = self.now().await else { return };
        let count = match self.read().await {
            Some(marker) if marker.settings == self.settings => marker.count.saturating_add(1),
            _ => 1,
        };
        let mut reason = reason.replace('\n', " ");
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

    /// Deletes the marker: the bot started fine.
    pub(crate) async fn clear(&self) {
        if let Err(error) = self.kv.delete(&self.key, Expect::Any).await {
            tracing::warn!(%error, "cannot delete the fatal error marker from the store");
        }
    }

    async fn read(&self) -> Option<Marker> {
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

    async fn now(&self) -> Option<Wall> {
        match self.kv.now().await {
            Ok(now) => Some(now),
            Err(error) => {
                tracing::warn!(%error, "cannot read the store's time for the fatal error marker");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use rda_rt::test::TestClock;
    use rda_store::Memory;

    fn markers(kv: &Arc<Memory>, token: &str, intents: Intents) -> FatalMarkers {
        let kv: Arc<dyn Kv> = Arc::clone(kv) as Arc<dyn Kv>;
        FatalMarkers::new(kv, &Token::new(token).unwrap(), intents, None)
    }

    #[test]
    fn the_wait_doubles_up_to_half_an_hour() {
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
        assert!(!bot.key.contains("abc"), "the key never shows the token");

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
}

//! Carrying a gateway session across a process restart.
//!
//! When a bot is stopped for a deploy and started again within Discord's
//! resume window, its shards can resume their sessions instead of
//! identifying: Discord replays every event after the sequence number the
//! resume names, so nothing is lost while the bot was down.
//!
//! The pieces:
//!
//! 1. While a shard runs, nothing extra happens. When it is cancelled (a
//!    graceful shutdown), it closes its connection with code 4000, which
//!    keeps the session valid, and leaves a [`ParkedSession`] in the
//!    [`SessionPark`] given in its
//!    [`ShardOptions::park`](crate::shard::task::ShardOptions::park).
//! 2. Once the event handlers have drained, the owner reads the
//!    [watermark](ParkedSession::watermark) (every event up to it is fully
//!    processed) and saves [`ParkedSession::record`] in an
//!    [`rda_store::session::SessionStore`].
//! 3. At the next start, [`resume_from`] checks the stored record against
//!    the new configuration and the age limit; an eligible record becomes a
//!    [`StoredSession`] for
//!    [`ShardOptions::resume`](crate::shard::task::ShardOptions::resume).
//!    The shard sends RESUME with the watermark, so events that were
//!    received but not finished before the shutdown are replayed as well.
//!
//! If Discord no longer knows the session (the window passed), it answers
//! with an invalid session and the shard identifies as usual.
//!
//! [`lease`] keeps a process's shard session leases renewed, so that two
//! processes never run the same shard at once.
//!
//! [`generation`] holds the process side of resharding a bot whose shards
//! run in several processes: they agree on a new shard generation through
//! their shared store.
//!
//! [`fatal`] keeps a restart loop from reconnecting to Discord after a
//! fatal error (a rejected token, intents Discord refuses): a marker in the
//! shared store makes the next start wait.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_base::time::{Mono, Wall};
use rda_model::gateway::Intents;
use rda_model::secret::Token;
use rda_store::session::SessionRecord;

use crate::pipeline::watermark::Watermark;
use crate::shard::session::ShardId;

pub mod fatal;
pub mod generation;
pub mod lease;

/// How old a saved session may be and still be resumed: 2 minutes.
///
/// Discord does not document how long a session stays resumable after its
/// connection closed; resuming a session it already dropped only costs one
/// invalid-session round trip before identifying, so the limit is a
/// conservative default rather than a hard boundary.
pub const DEFAULT_MAX_SESSION_AGE: Duration = Duration::from_secs(120);

/// A session from an earlier process for a shard to resume, with the
/// sequence number to resume from.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StoredSession {
    /// The gateway session ID.
    pub session_id: String,
    /// Where to resume; `None` resumes against the regular gateway URL.
    pub resume_url: Option<String>,
    /// The sequence number to resume from: Discord replays every event
    /// after it.
    pub seq: u64,
    /// The session epoch the earlier process counted event positions in.
    pub epoch: u64,
    /// The last sequence number the earlier process received: the replayed
    /// events after [`seq`](Self::seq) up to this one may have been handled
    /// already, so their tokens say
    /// [`is_replay`](crate::pipeline::watermark::SeqToken::is_replay). The
    /// same as `seq` when nothing was unfinished.
    pub received_seq: u64,
}

impl StoredSession {
    /// Session `session_id`, resumed from `seq` in session epoch `epoch`,
    /// where the earlier process received nothing after `seq` (set
    /// [`received_seq`](Self::received_seq) if it did).
    pub fn new(
        session_id: impl Into<String>,
        resume_url: Option<String>,
        seq: u64,
        epoch: u64,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            resume_url,
            seq,
            epoch,
            received_seq: seq,
        }
    }
}

/// The session of a shard that was cancelled while its session was still
/// resumable, left in a [`SessionPark`].
///
/// It holds the shard's watermark: events dispatched before the shutdown
/// complete their sequence numbers into it while the handlers drain, so read
/// [`watermark`](Self::watermark) only after they have.
#[derive(Debug)]
pub struct ParkedSession {
    session_id: String,
    resume_url: Option<String>,
    received_seq: u64,
    watermark: Watermark,
    parked_at: Wall,
}

impl ParkedSession {
    /// The session `session_id` of a shard whose connection closed at wall
    /// time `parked_at`, with its resume URL, the last sequence number it
    /// received and its watermark.
    ///
    /// A shard task makes one itself when it is cancelled with a resumable
    /// session (see [`SessionPark`]); construct one by hand only to run a
    /// shard loop of your own or to test the code that saves sessions.
    pub fn new(
        session_id: String,
        resume_url: Option<String>,
        received_seq: u64,
        watermark: Watermark,
        parked_at: Wall,
    ) -> Self {
        Self {
            session_id,
            resume_url,
            received_seq,
            watermark,
            parked_at,
        }
    }

    /// The wall time the shard's connection closed. A session's age, which
    /// decides whether it may still be resumed, counts from here: Discord's
    /// resume window starts when the connection closes, not when the
    /// session is saved after the handlers drained.
    pub fn parked_at(&self) -> Wall {
        self.parked_at
    }

    /// The gateway session ID.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// The session's resume URL, if known.
    pub fn resume_url(&self) -> Option<&str> {
        self.resume_url.as_deref()
    }

    /// The last sequence number the shard received. The
    /// [watermark](Self::watermark) never passes it; events after the
    /// watermark up to it were received but not finished, and a resume
    /// from the watermark replays them.
    pub fn received_seq(&self) -> u64 {
        self.received_seq
    }

    /// The session epoch of the shard's event positions.
    pub fn epoch(&self) -> u64 {
        self.watermark.epoch()
    }

    /// The watermark at `now`: every event up to this sequence number was
    /// fully processed (or deliberately dropped). Events after it that are
    /// still unfinished, or were left unfinished by the shutdown, are
    /// replayed by a resume from it.
    pub fn watermark(&mut self, now: Mono) -> u64 {
        self.watermark.advance(now)
    }

    /// The record to store for shard `shard`: the session, the watermark at
    /// `now`, and what [`resume_from`] checks at the next start (`intents`
    /// and a fingerprint of `token`). Its
    /// [`saved_at`](SessionRecord::saved_at) is [`parked_at`](Self::parked_at),
    /// so a drain that takes a while does not make the session look younger
    /// than it is. Set [`SessionRecord::snapshot`] yourself if a cache
    /// snapshot goes with it.
    pub fn record(
        &mut self,
        shard: ShardId,
        intents: Intents,
        token: &Token,
        now: Mono,
    ) -> SessionRecord {
        let mut record = SessionRecord::new(self.session_id.as_str(), shard.number, shard.total);
        record.session_epoch = self.epoch();
        record.watermark_seq = self.watermark(now);
        record.received_seq = self.received_seq;
        record.resume_url = self.resume_url.as_deref().unwrap_or_default().into();
        record.intents_bits = intents.bits();
        record.token_hash = token_fingerprint(token);
        record.saved_at = self.parked_at;
        record
    }
}

/// Where a cancelled shard leaves its session. Cheap to clone; give one
/// clone to the shard and keep the other.
#[derive(Clone, Debug, Default)]
pub struct SessionPark(Arc<Mutex<Option<ParkedSession>>>);

impl SessionPark {
    /// An empty park.
    pub fn new() -> Self {
        Self::default()
    }

    /// Leaves `session` here, replacing one parked before. A shard task
    /// does this itself when it is cancelled; call it only from a shard
    /// loop of your own or a test.
    pub fn park(&self, session: ParkedSession) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(session);
    }

    /// Takes the parked session, if the shard left one: it is only left
    /// when the shard was cancelled with a resumable session.
    pub fn take(&self) -> Option<ParkedSession> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

/// Why a stored session cannot be resumed; the shard then identifies.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Ineligible {
    /// The record belongs to another shard, or the shard count changed.
    Shard,
    /// The bot token changed.
    Token,
    /// The intents changed; a resumed session keeps the old ones.
    Intents,
    /// The record is older than the age limit.
    #[non_exhaustive]
    TooOld {
        /// How old the record is.
        age: Duration,
    },
    /// The record's watermark is past the last sequence number the shard
    /// received, which a shard never writes: the record is damaged.
    /// Resuming from it would make Discord skip the events between the two,
    /// which the shard never saw.
    #[non_exhaustive]
    Inconsistent {
        /// The record's watermark.
        watermark: u64,
        /// The last sequence number the record says was received.
        received: u64,
    },
}

impl std::fmt::Display for Ineligible {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shard => f.write_str("the shard number or shard count changed"),
            Self::Token => f.write_str("the bot token changed"),
            Self::Intents => f.write_str("the intents changed"),
            Self::TooOld { age } => write!(f, "the session was saved {} s ago", age.as_secs()),
            Self::Inconsistent {
                watermark,
                received,
            } => write!(
                f,
                "the saved watermark {watermark} is past the last received sequence number \
                 {received}"
            ),
        }
    }
}

impl std::error::Error for Ineligible {}

/// Checks whether `record` can be resumed by shard `shard` with `intents`
/// and `token` at wall time `now`, at most `max_age` after its connection
/// closed ([`SessionRecord::saved_at`]), and
/// returns the session to resume from its watermark.
///
/// The resume asks Discord to replay every event after the watermark
/// `W`: the events up to the last received sequence number `R`
/// ([`SessionRecord::received_seq`]) that were received but not finished,
/// and everything sent while no process was connected. Events up to `W`
/// are not replayed, so none of them is dispatched twice. A record with
/// `W > R` is refused as [`Ineligible::Inconsistent`].
///
/// # Errors
///
/// [`Ineligible`] says which check failed; identify instead.
pub fn resume_from(
    record: &SessionRecord,
    shard: ShardId,
    intents: Intents,
    token: &Token,
    now: Wall,
    max_age: Duration,
) -> Result<StoredSession, Ineligible> {
    if record.shard != shard.number || record.total != shard.total {
        return Err(Ineligible::Shard);
    }
    if record.watermark_seq > record.received_seq {
        return Err(Ineligible::Inconsistent {
            watermark: record.watermark_seq,
            received: record.received_seq,
        });
    }
    if !rda_rt::crypto::constant_time_eq(&record.token_hash, &token_fingerprint(token)) {
        return Err(Ineligible::Token);
    }
    if record.intents_bits != intents.bits() {
        return Err(Ineligible::Intents);
    }
    let age_ms = now
        .as_unix_millis()
        .saturating_sub(record.saved_at.as_unix_millis());
    let age = Duration::from_millis(u64::try_from(age_ms).unwrap_or(0));
    if age > max_age {
        return Err(Ineligible::TooOld { age });
    }
    let resume_url = (!record.resume_url.is_empty()).then(|| record.resume_url.to_string());
    let mut stored = StoredSession::new(
        record.session_id.to_string(),
        resume_url,
        record.watermark_seq,
        record.session_epoch,
    );
    stored.received_seq = record.received_seq;
    Ok(stored)
}

/// Whether a resume URL read from a store may be connected to, given the
/// gateway URL the shard was configured with (`gateway_url`).
///
/// A resume sends the bot token, so a stored URL is not trusted blindly:
/// anyone who can write to the store could otherwise point the next
/// process at a host of their choosing. A URL is accepted when it is
///
/// - `wss://` on Discord's gateway domain, `discord.gg` or a subdomain of
///   it (the regular gateway and the session-specific resume hosts), or
/// - on the same origin (scheme, host and port) as `gateway_url`, so a
///   gateway proxy or a test server configured as the gateway keeps
///   working.
///
/// A URL with user information (`user@host`) is never accepted.
// discord: developers/events/gateway.mdx (connecting to
// `wss://gateway.discord.gg`) and the change log entry introducing
// `resume_gateway_url` (session-specific gateway URLs on discord.gg).
pub(crate) fn trusted_resume_url(url: &str, gateway_url: &str) -> bool {
    let Some(stored) = Origin::parse(url) else {
        return false;
    };
    let discord = stored.scheme == "wss"
        && (stored.host == "discord.gg" || stored.host.ends_with(".discord.gg"));
    discord || Origin::parse(gateway_url).is_some_and(|configured| configured == stored)
}

/// The scheme, host and port of a WebSocket URL, lowercased.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Origin {
    scheme: String,
    pub(crate) host: String,
    pub(crate) port: u16,
}

impl Origin {
    /// Whether connections to it use TLS (`wss://`).
    pub(crate) fn is_secure(&self) -> bool {
        self.scheme == "wss"
    }

    /// `None` for anything but a `ws://` or `wss://` URL with a host, or
    /// one with user information.
    pub(crate) fn parse(url: &str) -> Option<Self> {
        let (scheme, rest) = url.split_once("://")?;
        let scheme = scheme.to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "wss" => 443,
            "ws" => 80,
            _ => return None,
        };
        let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
        if authority.contains('@') {
            return None;
        }
        let (host, port) = match authority.strip_prefix('[') {
            // An IPv6 literal: `[::1]:8080`.
            Some(literal) => {
                let (host, after) = literal.split_once(']')?;
                (host, after.strip_prefix(':'))
            }
            None => match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            },
        };
        if host.is_empty() {
            return None;
        }
        let port = match port {
            Some(port) => port.parse().ok()?,
            None => default_port,
        };
        Some(Self {
            scheme,
            host: host.trim_end_matches('.').to_ascii_lowercase(),
            port,
        })
    }
}

/// The key the token fingerprint is computed under. It is not a secret:
/// it separates this use of the token from any other digest of it, so a
/// fingerprint stored here can never be mistaken for, or compared with, a
/// value derived from the token elsewhere. Its version changes with the
/// fingerprint's definition.
const FINGERPRINT_KEY: &[u8] = b"rda-gateway/persist/session-token-fingerprint/v2";

/// A 256-bit fingerprint of `token`, to recognize a changed token without
/// storing it.
///
/// It is HMAC-SHA-256 of the token under a fixed, domain-separating key
/// (`rda-gateway/persist/session-token-fingerprint/v2`): collision
/// resistant, so two different tokens never share a fingerprint in
/// practice, and one-way, so the token cannot be read back from a stored
/// record. A bot token is long and random, which leaves no room for
/// guessing it from its fingerprint. Neither the token nor the fingerprint
/// is ever logged.
///
/// # Examples
///
/// ```
/// use rda_gateway::persist::token_fingerprint;
/// use rda_model::secret::Token;
///
/// let token = Token::new("abc.def").unwrap();
/// assert_eq!(token_fingerprint(&token), token_fingerprint(&token));
/// assert_ne!(token_fingerprint(&token), token_fingerprint(&Token::new("abc.deg").unwrap()));
/// ```
#[must_use]
pub fn token_fingerprint(token: &Token) -> [u8; 32] {
    rda_rt::crypto::hmac_sha256(FINGERPRINT_KEY, token.expose_secret().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(text: &str) -> Token {
        Token::new(text).unwrap()
    }

    #[test]
    fn a_parked_session_round_trips_through_its_record() {
        let mut watermark = Watermark::new(64);
        watermark.new_session();
        let tokens: Vec<_> = (1..=5)
            .map(|seq| watermark.issue(seq, Mono::ZERO).unwrap())
            .collect();
        let mut tokens = tokens.into_iter();
        drop(tokens.by_ref().take(3).collect::<Vec<_>>());
        let parked_at = Wall::from_unix_millis(1_000_000);
        let mut parked =
            ParkedSession::new("s".into(), Some("wss://r".into()), 5, watermark, parked_at);
        let shard = ShardId::new(1, 2).unwrap();
        let record = parked.record(shard, Intents::GUILDS, &token("a.b"), Mono::ZERO);
        assert_eq!((record.watermark_seq, record.received_seq), (3, 5));
        assert_eq!(record.saved_at, parked_at, "the age counts from the park");

        let later = Wall::from_unix_millis(1_060_000);
        let max = DEFAULT_MAX_SESSION_AGE;
        let mut stored = StoredSession::new("s", Some("wss://r".into()), 3, 1);
        assert_eq!(stored.received_seq, 3);
        // 4 and 5 are replayed although they were received.
        stored.received_seq = 5;
        assert_eq!(
            resume_from(&record, shard, Intents::GUILDS, &token("a.b"), later, max),
            Ok(stored)
        );
        let other = ShardId::new(1, 4).unwrap();
        let fail = |shard, intents, text: &str, now| {
            resume_from(&record, shard, intents, &token(text), now, max).unwrap_err()
        };
        assert_eq!(
            fail(other, Intents::GUILDS, "a.b", later),
            Ineligible::Shard
        );
        assert_eq!(
            fail(shard, Intents::GUILDS, "a.c", later),
            Ineligible::Token
        );
        assert_eq!(
            fail(shard, Intents::GUILD_MESSAGES, "a.b", later),
            Ineligible::Intents
        );
        assert_eq!(
            fail(
                shard,
                Intents::GUILDS,
                "a.b",
                Wall::from_unix_millis(1_121_000)
            ),
            Ineligible::TooOld {
                age: Duration::from_secs(121)
            }
        );
        drop(tokens);
    }

    #[test]
    fn a_watermark_past_the_last_received_event_is_not_resumed() {
        let shard = ShardId::SINGLE;
        let mut record = SessionRecord::new("s", 0, 1);
        record.intents_bits = Intents::GUILDS.bits();
        record.token_hash = token_fingerprint(&token("a.b"));
        record.saved_at = Wall::from_unix_millis(1_000_000);
        record.received_seq = 5;
        let resume = |record: &SessionRecord| {
            resume_from(
                record,
                shard,
                Intents::GUILDS,
                &token("a.b"),
                Wall::from_unix_millis(1_000_000),
                DEFAULT_MAX_SESSION_AGE,
            )
        };
        // Everything received was processed, or some of it was not: both
        // resume from the watermark, and Discord replays what follows it.
        for watermark in [5, 2] {
            record.watermark_seq = watermark;
            assert_eq!(resume(&record).map(|stored| stored.seq), Ok(watermark));
        }
        // A watermark past what was received would skip events the
        // shard never saw.
        record.watermark_seq = 6;
        assert_eq!(
            resume(&record),
            Err(Ineligible::Inconsistent {
                watermark: 6,
                received: 5
            })
        );
    }

    #[test]
    fn stored_resume_urls_are_trusted_only_on_discord_or_the_configured_gateway() {
        let discord = "wss://gateway.discord.gg";
        let trusted = |url| trusted_resume_url(url, discord);
        assert!(trusted("wss://gateway-us-east1-b.discord.gg"));
        assert!(trusted("wss://gateway.discord.gg/?v=10"));
        assert!(trusted("WSS://Gateway.Discord.GG."));
        assert!(!trusted("ws://gateway-us-east1-b.discord.gg"), "not TLS");
        assert!(!trusted("wss://evil.example"));
        assert!(!trusted("wss://discord.gg.evil.example"));
        assert!(!trusted("wss://evildiscord.gg"));
        assert!(!trusted("wss://user@gateway.discord.gg"));
        assert!(!trusted("https://gateway.discord.gg"));
        assert!(!trusted("gateway.discord.gg"));

        let local = "ws://127.0.0.1:4000";
        assert!(trusted_resume_url("ws://127.0.0.1:4000/", local));
        assert!(
            !trusted_resume_url("ws://127.0.0.1:4001", local),
            "other port"
        );
        assert!(
            !trusted_resume_url("wss://127.0.0.1:4000", local),
            "other scheme"
        );
        assert!(trusted_resume_url("ws://[::1]:9/x", "ws://[::1]:9"));
        assert!(trusted_resume_url(
            "wss://proxy.internal",
            "wss://proxy.internal:443/"
        ));
    }

    #[test]
    fn fingerprints_differ_and_hide_the_token() {
        let a = token_fingerprint(&token("abc.def"));
        assert_eq!(a, token_fingerprint(&token("abc.def")));
        assert_ne!(a, token_fingerprint(&token("abc.deg")));
        assert!(!a.windows(3).any(|window| window == b"abc"));
    }

    #[test]
    fn the_fingerprint_is_hmac_sha256_under_the_fixed_key() {
        // Pinned: a stored record stays usable only while its definition
        // does not change.
        let hex: String = token_fingerprint(&token("abc.def"))
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(
            hex,
            "4fd9621de07a0253e52375f40fcd72be6812eeeec09e77b78388470409685d2d"
        );
    }
}

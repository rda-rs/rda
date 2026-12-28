//! The settings of `rda-proxy gateway`: command-line options over
//! `RDA_PROXY_*` environment variables over defaults, plus the secrets read
//! from files. Everything is checked before the proxy starts.

use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

use rda_gateway::source::EnvelopeKeys;
use rda_gateway::source::partition::DEFAULT_PARTITIONS;
use rda_http::proxy::ProxySecret;
use rda_model::gateway::Intents;
use rda_model::secret::Token;
use rda_redis::broker::DEFAULT_MAX_LEN;
use rda_rt::tls::{Identity, TlsError, TrustRoots};

use crate::config::{ConfigError, Sources, check_environment, given, in_range, token_from_env};
use crate::tls::{ClientCa, ServerTls};

/// The options of `rda-proxy gateway`: flag, environment variable, help.
pub(crate) const OPTIONS: &[(&str, &str, &str)] = &[
    (
        "--redis",
        "RDA_PROXY_REDIS_URL",
        "Redis URL of the session store (and of the broker with `--broker redis`; required, or --redis-file)",
    ),
    (
        "--broker",
        "RDA_PROXY_BROKER",
        "Event broker: `redis` (the --redis server), a NATS JetStream URL nats://... or tls://..., or Kafka kafka://[user:password@]host:port[,host:port...], with TLS kafka+tls://... [default: redis]",
    ),
    (
        "--broker-file",
        "RDA_PROXY_BROKER_FILE",
        "File with the NATS or Kafka URL, when it holds a password (instead of --broker)",
    ),
    (
        "--nats-creds-file",
        "RDA_PROXY_NATS_CREDS_FILE",
        "NATS credentials file (.creds) to authenticate with",
    ),
    (
        "--nats-stream",
        "RDA_PROXY_NATS_STREAM",
        "JetStream stream name prefix; the workers use the same [default: RDA]",
    ),
    (
        "--nats-subject",
        "RDA_PROXY_NATS_SUBJECT",
        "NATS subject prefix; the workers use the same [default: rda]",
    ),
    (
        "--nats-ca-file",
        "RDA_PROXY_NATS_CA_FILE",
        "PEM certificates of the only authorities trusted for a NATS broker; the connection uses TLS then [default: the operating system's]",
    ),
    (
        "--nats-cert-file",
        "RDA_PROXY_NATS_CERT_FILE",
        "PEM client certificate chain shown to a NATS broker; the connection uses TLS then (with --nats-key-file)",
    ),
    (
        "--nats-key-file",
        "RDA_PROXY_NATS_KEY_FILE",
        "PEM private key of --nats-cert-file",
    ),
    (
        "--kafka-prefix",
        "RDA_PROXY_KAFKA_PREFIX",
        "Kafka topic prefix; the workers use the same [default: rda]",
    ),
    (
        "--kafka-sasl",
        "RDA_PROXY_KAFKA_SASL",
        "SASL mechanism for the user in the Kafka URL: scram-sha-256, scram-sha-512 or plain [default: scram-sha-512]",
    ),
    (
        "--kafka-ca-file",
        "RDA_PROXY_KAFKA_CA_FILE",
        "PEM certificates of the only authorities trusted for a kafka+tls:// broker [default: the operating system's]",
    ),
    (
        "--kafka-cert-file",
        "RDA_PROXY_KAFKA_CERT_FILE",
        "PEM client certificate chain shown to a kafka+tls:// broker (with --kafka-key-file)",
    ),
    (
        "--kafka-key-file",
        "RDA_PROXY_KAFKA_KEY_FILE",
        "PEM private key of --kafka-cert-file",
    ),
    (
        "--redis-ca-file",
        "RDA_PROXY_REDIS_CA_FILE",
        "PEM certificates of the only authorities trusted for a rediss:// server [default: the operating system's]",
    ),
    (
        "--redis-cert-file",
        "RDA_PROXY_REDIS_CERT_FILE",
        "PEM client certificate chain shown to a rediss:// server (with --redis-key-file)",
    ),
    (
        "--redis-key-file",
        "RDA_PROXY_REDIS_KEY_FILE",
        "PEM private key of --redis-cert-file",
    ),
    (
        "--redis-file",
        "RDA_PROXY_REDIS_URL_FILE",
        "File with the Redis URL, when it holds a password (instead of --redis)",
    ),
    (
        "--redis-prefix",
        "RDA_PROXY_REDIS_PREFIX",
        "Key prefix in Redis; the workers use the same [default: rda:]",
    ),
    (
        "--intents",
        "RDA_PROXY_INTENTS",
        "Gateway intents as a number, the bits of every intent the bot uses (required)",
    ),
    (
        "--shards",
        "RDA_PROXY_SHARDS",
        "Shard range as START..END/TOTAL, such as 0..16/64 [default: every shard Discord recommends]",
    ),
    (
        "--shards-per-proxy",
        "RDA_PROXY_SHARDS_PER_PROXY",
        "Shards per proxy and total as PER/TOTAL, such as 16/64; with --ordinal, instead of --shards",
    ),
    (
        "--ordinal",
        "RDA_PROXY_ORDINAL",
        "This proxy's number from 0 (a StatefulSet pod's index); runs shards ORDINAL*PER.. of --shards-per-proxy",
    ),
    (
        "--partitions",
        "RDA_PROXY_PARTITIONS",
        "Broker partitions; every proxy and worker of the bot needs the same, at most 65536 [default: 256]",
    ),
    (
        "--stream-max-len",
        "RDA_PROXY_STREAM_MAX_LEN",
        "Entries each partition stream keeps, at least 1 [default: 10000]",
    ),
    (
        "--mac-key-file",
        "RDA_PROXY_MAC_KEY_FILE",
        "File with the secret envelopes are signed with (at least 32 bytes)",
    ),
    (
        "--mac-key-id",
        "RDA_PROXY_MAC_KEY_ID",
        "ID of that secret, for key rotation [default: 1]",
    ),
    (
        "--upstream",
        "RDA_PROXY_UPSTREAM",
        "Discord API base URL, for GET /gateway/bot [default: https://discord.com/api/v10]",
    ),
    (
        "--gateway-url",
        "RDA_PROXY_GATEWAY_URL",
        "Gateway URL to connect to instead of the one from GET /gateway/bot; needs --shards, and session starts are not counted",
    ),
    (
        "--max-concurrency",
        "RDA_PROXY_MAX_CONCURRENCY",
        "Identify concurrency with --gateway-url [default: 1]",
    ),
    (
        "--allow-mass-identify",
        "RDA_PROXY_ALLOW_MASS_IDENTIFY",
        "`on` lets the shards identify at once even below the session start reserve [default: off]",
    ),
    (
        "--session-start-reserve",
        "RDA_PROXY_SESSION_START_RESERVE",
        "Daily session starts kept for single shards [default: max(5, 2% of the shard total)]",
    ),
    (
        "--shutdown-grace",
        "RDA_PROXY_SHUTDOWN_GRACE",
        "Seconds to publish the last events on shutdown [default: 30]",
    ),
    (
        "--metrics-listen",
        "RDA_PROXY_METRICS_LISTEN",
        "Address for /healthz, /readyz, /metrics and /snapshot/{partition} [default: 127.0.0.1:9091]",
    ),
    (
        "--snapshot-secret-file",
        "RDA_PROXY_SNAPSHOT_SECRET_FILE",
        "File with the secret workers send for /snapshot/{partition} (off loopback this or --tls-client-ca-file is required)",
    ),
    (
        "--tls-cert-file",
        "RDA_PROXY_TLS_CERT_FILE",
        "PEM certificate chain to serve the --metrics-listen port over TLS with (with --tls-key-file)",
    ),
    (
        "--tls-key-file",
        "RDA_PROXY_TLS_KEY_FILE",
        "PEM private key of --tls-cert-file",
    ),
    (
        "--tls-client-ca-file",
        "RDA_PROXY_TLS_CLIENT_CA_FILE",
        "PEM CA certificates: /snapshot/{partition} needs a client certificate one of them issued (mutual TLS)",
    ),
    (
        "--project-cache",
        "RDA_PROXY_PROJECT_CACHE",
        "`on` writes guilds, channels, threads, roles, emojis and stickers to a read-only cache projection in Redis [default: off]",
    ),
    (
        "--project-members",
        "RDA_PROXY_PROJECT_MEMBERS",
        "Members the projection keeps per guild (needs --project-cache) [default: 0]",
    ),
    (
        "--project-voice-states",
        "RDA_PROXY_PROJECT_VOICE_STATES",
        "`on` also projects the voice states of users in voice channels (needs --project-cache) [default: off]",
    ),
    (
        "--auto-defer-after",
        "RDA_PROXY_AUTO_DEFER_AFTER",
        "Defer interactions no worker has read this long after publishing, such as 2s or 1500ms (500ms to 2500ms; Redis broker only) [default: off]",
    ),
    (
        "--projection-ttl",
        "RDA_PROXY_PROJECTION_TTL",
        "Seconds a guild stays in the projection after its last event, at least 60 [default: 86400]",
    ),
    crate::telemetry::OTLP_OPTION,
];

/// The settings of the cache projection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Projection {
    /// The most members kept per guild.
    pub(crate) members: u32,
    /// Whether voice states are kept.
    pub(crate) voice_states: bool,
    /// How long a guild stays after its last write.
    pub(crate) ttl: Duration,
}

/// The broker the proxy publishes to.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum BrokerChoice {
    /// Redis Streams on the `--redis` server.
    Redis,
    /// NATS JetStream.
    Nats {
        /// The server URL; it may hold a password, so it is never shown.
        url: String,
        /// The path of a credentials file.
        credentials: Option<String>,
        /// Own certificates for TLS; `None` for what the URL says.
        tls: Option<TlsFiles>,
        /// The stream name prefix.
        stream: String,
        /// The subject prefix.
        subject: String,
    },
    /// Apache Kafka.
    Kafka {
        /// The bootstrap brokers, `host:port`.
        brokers: Vec<String>,
        /// The SASL mechanism, user and password; never shown.
        sasl: Option<(KafkaSasl, String, String)>,
        /// How to connect with TLS; `None` without.
        tls: Option<TlsFiles>,
        /// The topic prefix.
        prefix: String,
    },
}

/// The PEM texts for TLS connections to a server, already checked.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct TlsFiles {
    /// The authorities; the operating system's when `None`.
    pub(crate) ca: Option<String>,
    /// The client's certificate chain and private key; never shown.
    pub(crate) identity: Option<(String, String)>,
}

impl TlsFiles {
    /// The authorities and the client certificate, for a client.
    pub(crate) fn read(&self) -> Result<(Option<TrustRoots>, Option<Identity>), TlsError> {
        let roots = self
            .ca
            .as_ref()
            .map(|ca| TrustRoots::from_pem(ca.as_bytes()));
        let identity = self.identity.as_ref();
        let identity =
            identity.map(|(chain, key)| Identity::from_pem(chain.as_bytes(), key.as_bytes()));
        Ok((roots.transpose()?, identity.transpose()?))
    }
}

impl fmt::Debug for TlsFiles {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TlsFiles")
            .field("own_ca", &self.ca.is_some())
            .field("client_certificate", &self.identity.is_some())
            .finish()
    }
}

/// A SASL mechanism for Kafka.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KafkaSasl {
    Plain,
    ScramSha256,
    ScramSha512,
}

impl fmt::Debug for BrokerChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Redis => f.write_str("Redis"),
            Self::Nats {
                stream, subject, ..
            } => f
                .debug_struct("Nats")
                .field("stream", stream)
                .field("subject", subject)
                .finish_non_exhaustive(),
            Self::Kafka {
                brokers,
                sasl,
                tls,
                prefix,
            } => f
                .debug_struct("Kafka")
                .field("brokers", brokers)
                .field("sasl", &sasl.as_ref().map(|(mechanism, ..)| mechanism))
                .field("tls", tls)
                .field("prefix", prefix)
                .finish(),
        }
    }
}

/// A range of shards: `start..end` of `total`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shards {
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) total: u32,
}

impl Shards {
    /// Whether the range owns whole identify buckets for
    /// `max_concurrency`.
    pub(crate) fn is_aligned(self, max_concurrency: u32) -> bool {
        // discord: developers/events/gateway.mdx, "Max Concurrency": the identify
        // bucket of a shard is `shard_id % max_concurrency`.
        let concurrency = max_concurrency.max(1);
        self.start.is_multiple_of(concurrency)
            && (self.end.is_multiple_of(concurrency) || self.end == self.total)
    }
}

impl fmt::Display for Shards {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}/{}", self.start, self.end, self.total)
    }
}

/// The settings of a gateway proxy.
pub(crate) struct GatewayConfig {
    pub(crate) token: Token,
    pub(crate) intents: Intents,
    pub(crate) shards: Option<Shards>,
    /// The Redis URL; it may hold a password, so it is never shown.
    pub(crate) redis_url: String,
    /// Own certificates for a `rediss://` server.
    pub(crate) redis_tls: TlsFiles,
    /// The broker events go to.
    pub(crate) broker: BrokerChoice,
    pub(crate) prefix: String,
    pub(crate) partitions: u32,
    pub(crate) max_len: u64,
    pub(crate) keys: Option<EnvelopeKeys>,
    pub(crate) upstream: String,
    pub(crate) gateway_url: Option<String>,
    pub(crate) max_concurrency: u16,
    pub(crate) shutdown_grace: Duration,
    /// Where the health and metrics endpoints are served.
    pub(crate) metrics_listen: SocketAddr,
    /// The secret workers must send for partition snapshots, if any.
    pub(crate) snapshot_secret: Option<ProxySecret>,
    /// TLS on the management port, if configured.
    pub(crate) tls: Option<ServerTls>,
    /// The cache projection, when it is on.
    pub(crate) projection: Option<Projection>,
    /// Whether the shards may identify at once below the session start
    /// reserve.
    pub(crate) allow_mass_identify: bool,
    /// The session start reserve, when set instead of the default.
    pub(crate) session_start_reserve: Option<u32>,
    /// How long after publishing an interaction no worker has read is
    /// deferred by the proxy; `None` when it never is.
    pub(crate) auto_defer_after: Option<Duration>,
    /// Span and metric export, if configured.
    pub(crate) otlp: Option<crate::telemetry::Otlp>,
}

impl GatewayConfig {
    /// Whether partition snapshots are served: with a secret or client
    /// certificates, or without either while the management port is on a
    /// loopback address.
    pub(crate) fn serves_snapshots(&self) -> bool {
        self.snapshot_secret.is_some()
            || self.client_certificates()
            || self.metrics_listen.ip().is_loopback()
    }

    /// Whether `/snapshot/{partition}` needs a client certificate from the
    /// client CA.
    pub(crate) fn client_certificates(&self) -> bool {
        self.tls.as_ref().is_some_and(|tls| tls.client_ca)
    }
}

impl fmt::Debug for GatewayConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GatewayConfig")
            .field("intents", &self.intents.bits())
            .field("shards", &self.shards)
            .field("broker", &self.broker)
            .field("prefix", &self.prefix)
            .field("partitions", &self.partitions)
            .field("max_len", &self.max_len)
            .field("signed", &self.keys.is_some())
            .field("gateway_url", &self.gateway_url)
            .field("snapshot_secret", &self.snapshot_secret.is_some())
            .field("tls", &self.tls)
            .field("allow_mass_identify", &self.allow_mass_identify)
            .field("session_start_reserve", &self.session_start_reserve)
            .field("auto_defer_after", &self.auto_defer_after)
            .finish_non_exhaustive()
    }
}

impl GatewayConfig {
    /// Reads the settings from `args` (after `gateway`) and `sources`.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Usage`] for an unknown option or one without a
    /// value; [`ConfigError::Invalid`] for everything else that is wrong.
    pub(crate) fn load(args: &[String], sources: &Sources<'_>) -> Result<Self, ConfigError> {
        let given = given(args, OPTIONS)?;
        check_environment(sources)?;
        let value = |flag: &str| -> Option<(String, String)> {
            if let Some((_, value)) = given.iter().rev().find(|(name, _)| *name == flag) {
                return Some((flag.to_owned(), value.trim().to_owned()));
            }
            let (_, var, _) = OPTIONS.iter().find(|(name, _, _)| *name == flag)?;
            (sources.env)(var)
                .filter(|value| !value.trim().is_empty())
                .map(|value| ((*var).to_owned(), value.trim().to_owned()))
        };
        let number = |flag: &str| -> Result<Option<u64>, ConfigError> {
            value(flag)
                .map(|(source, text)| {
                    text.parse::<u64>().map_err(|_| {
                        ConfigError::Invalid(format!("`{source}` must be a whole number"))
                    })
                })
                .transpose()
        };
        let read = |source: &str, path: &str| {
            (sources.read)(path).map_err(|error| {
                ConfigError::Invalid(format!("cannot read the file named by `{source}`: {error}"))
            })
        };
        let redis_url = match (value("--redis"), value("--redis-file")) {
            (Some(_), Some(_)) => {
                return Err(ConfigError::Invalid(
                    "give the Redis URL once: `--redis` or `--redis-file`, not both".to_owned(),
                ));
            }
            (Some((_, url)), None) => url,
            (None, Some((source, path))) => read(&source, &path)?.trim().to_owned(),
            (None, None) => {
                return Err(ConfigError::Invalid(
                    "the gateway proxy needs Redis: set `--redis` or `--redis-file`".to_owned(),
                ));
            }
        };
        // The URL is not quoted: it may hold a password.
        if !crate::config::is_redis_url(&redis_url) {
            return Err(ConfigError::Invalid(
                "the Redis URL must start with redis://, rediss://, redis+cluster:// or \
                 rediss+cluster://"
                    .to_owned(),
            ));
        }
        let redis_tls = tls_files(REDIS_TLS, &value, &read)?;
        if !redis_url.starts_with("rediss")
            && let Some((source, _)) = REDIS_TLS.iter().find_map(|flag| value(flag))
        {
            return Err(ConfigError::Invalid(format!(
                "`{source}` only applies to a Redis server with TLS; start its URL with rediss://"
            )));
        }
        let prefix = value("--redis-prefix").map_or_else(|| "rda:".to_owned(), |(_, p)| p);
        if prefix.contains(['{', '}']) {
            return Err(ConfigError::Invalid(
                "`--redis-prefix` must not contain `{` or `}`".to_owned(),
            ));
        }
        let broker = match (value("--broker"), value("--broker-file")) {
            (Some(_), Some(_)) => {
                return Err(ConfigError::Invalid(
                    "give the broker once: `--broker` or `--broker-file`, not both".to_owned(),
                ));
            }
            (Some((_, text)), None) if text == "redis" => BrokerChoice::Redis,
            (None, None) => BrokerChoice::Redis,
            (Some((_, url)), None) => remote(url, &value, &read)?,
            (None, Some((source, path))) => {
                remote(read(&source, &path)?.trim().to_owned(), &value, &read)?
            }
        };
        if !matches!(broker, BrokerChoice::Nats { .. })
            && let Some((source, _)) = value("--nats-creds-file")
                .or_else(|| value("--nats-stream"))
                .or_else(|| value("--nats-subject"))
                .or_else(|| NATS_TLS.iter().find_map(|flag| value(flag)))
        {
            return Err(ConfigError::Invalid(format!(
                "`{source}` only applies to a NATS broker; set `--broker nats://...`"
            )));
        }
        if !matches!(broker, BrokerChoice::Kafka { .. })
            && let Some((source, _)) = value("--kafka-prefix")
                .or_else(|| value("--kafka-sasl"))
                .or_else(|| KAFKA_TLS.iter().find_map(|flag| value(flag)))
        {
            return Err(ConfigError::Invalid(format!(
                "`{source}` only applies to a Kafka broker; set `--broker kafka://...`"
            )));
        }
        let intents = match number("--intents")? {
            Some(bits) => Intents::from_bits(bits).ok_or_else(|| {
                let unknown = bits & !Intents::all().bits();
                ConfigError::Invalid(format!(
                    "`--intents {bits}` has bits that are no gateway intent ({unknown}); \
                     `client.intents().bits()` in the bot is the number to use"
                ))
            })?,
            None => {
                return Err(ConfigError::Invalid(
                    "set `--intents` (or RDA_PROXY_INTENTS) to the bot's gateway intents, as a \
                     number; the workers receive only these events"
                        .to_owned(),
                ));
            }
        };
        let shards = match (value("--shards"), value("--shards-per-proxy")) {
            (Some(_), Some(_)) => {
                return Err(ConfigError::Invalid(
                    "give the shard range once: `--shards` or `--shards-per-proxy` with \
                     `--ordinal`, not both"
                        .to_owned(),
                ));
            }
            (_, None) if value("--ordinal").is_some() => {
                return Err(ConfigError::Invalid(
                    "`--ordinal` needs `--shards-per-proxy` (or RDA_PROXY_SHARDS_PER_PROXY)"
                        .to_owned(),
                ));
            }
            (Some((source, text)), None) => Some(shards(&text, &source)?),
            (None, Some((source, text))) => {
                let Some(ordinal) = number("--ordinal")? else {
                    return Err(ConfigError::Invalid(
                        "`--shards-per-proxy` needs `--ordinal` (or RDA_PROXY_ORDINAL), this \
                         proxy's number"
                            .to_owned(),
                    ));
                };
                Some(shards_of(ordinal, &text, &source)?)
            }
            (None, None) => None,
        };
        let partitions = in_range(number("--partitions")?, DEFAULT_PARTITIONS.into())?;
        if partitions > 65_536 {
            return Err(ConfigError::Invalid(
                "`--partitions` must be at most 65536".to_owned(),
            ));
        }
        let keys = match value("--mac-key-file") {
            Some((source, path)) => {
                let id = in_range(number("--mac-key-id")?, 1)?;
                let secret = read(&source, &path)?;
                Some(EnvelopeKeys::new(id, secret.trim()).map_err(|error| {
                    ConfigError::Invalid(format!("the file named by `{source}`: {error}"))
                })?)
            }
            None => None,
        };
        let upstream = value("--upstream")
            .map_or_else(
                || rda_http::client::DEFAULT_BASE_URL.to_owned(),
                |(_, url)| url,
            )
            .trim_end_matches('/')
            .to_owned();
        if !(upstream.starts_with("https://") || upstream.starts_with("http://127.0.0.1")) {
            return Err(ConfigError::Invalid(
                "the upstream must be an https:// URL (plain http only to 127.0.0.1, for tests)"
                    .to_owned(),
            ));
        }
        let gateway_url = value("--gateway-url").map(|(_, url)| url);
        if gateway_url.is_some() && shards.is_none() {
            return Err(ConfigError::Invalid(
                "`--gateway-url` needs `--shards`: without GET /gateway/bot the shard count is \
                 unknown"
                    .to_owned(),
            ));
        }
        let max_concurrency = in_range(number("--max-concurrency")?, 1)?;
        let metrics_listen = match value("--metrics-listen") {
            Some((source, text)) => text.parse().map_err(|_| {
                ConfigError::Invalid(format!(
                    "`{source}` must be an IP address and port, such as 127.0.0.1:9091"
                ))
            })?,
            None => SocketAddr::from(([127, 0, 0, 1], 9091)),
        };
        let snapshot_secret = match value("--snapshot-secret-file") {
            Some((source, path)) => {
                Some(ProxySecret::new(read(&source, &path)?).map_err(|error| {
                    ConfigError::Invalid(format!("the file named by `{source}`: {error}"))
                })?)
            }
            None => None,
        };
        let tls = crate::tls::load(&value, &read, ClientCa::Optional)?;
        let voice_states = match value("--project-voice-states") {
            Some((_, text)) if text.trim() == "on" => true,
            Some((_, text)) if text.trim() == "off" => false,
            Some((source, _)) => {
                return Err(ConfigError::Invalid(format!(
                    "`{source}` must be `on` or `off`"
                )));
            }
            None => false,
        };
        let projection =
            match value("--project-cache").map(|(source, text)| (source, text.trim().to_owned())) {
                Some((_, text)) if text == "on" => Some(Projection {
                    members: number("--project-members")?
                        .map_or(Ok(0), u32::try_from)
                        .map_err(|_| {
                            ConfigError::Invalid("`--project-members` is too large".to_owned())
                        })?,
                    voice_states,
                    ttl: Duration::from_secs(number("--projection-ttl")?.unwrap_or(86_400).max(60)),
                }),
                Some((_, text)) if text == "off" => None,
                Some((source, _)) => {
                    return Err(ConfigError::Invalid(format!(
                        "`{source}` must be `on` or `off`"
                    )));
                }
                None => None,
            };
        if projection.is_none()
            && let Some((source, _)) = value("--project-members")
                .or_else(|| value("--project-voice-states"))
                .or_else(|| value("--projection-ttl"))
        {
            return Err(ConfigError::Invalid(format!(
                "`{source}` only applies to the cache projection; set `--project-cache on`"
            )));
        }
        let allow_mass_identify = match value("--allow-mass-identify") {
            Some((_, text)) if text == "on" => true,
            Some((_, text)) if text == "off" => false,
            Some((source, _)) => {
                return Err(ConfigError::Invalid(format!(
                    "`{source}` must be `on` or `off`"
                )));
            }
            None => false,
        };
        let session_start_reserve = number("--session-start-reserve")?
            .map(|reserve| {
                u32::try_from(reserve).map_err(|_| {
                    ConfigError::Invalid("`--session-start-reserve` is too large".to_owned())
                })
            })
            .transpose()?;
        if (allow_mass_identify || session_start_reserve.is_some()) && gateway_url.is_some() {
            let source = if allow_mass_identify {
                "--allow-mass-identify"
            } else {
                "--session-start-reserve"
            };
            return Err(ConfigError::Invalid(format!(
                "`{source}` does not apply with `--gateway-url`: session starts are counted only \
                 from GET /gateway/bot"
            )));
        }
        let auto_defer_after = match value("--auto-defer-after") {
            None => None,
            Some((_, text)) if text == "off" => None,
            Some((source, text)) => Some(auto_defer_after(&source, &text)?),
        };
        if auto_defer_after.is_some() && broker != BrokerChoice::Redis {
            return Err(ConfigError::Invalid(
                "`--auto-defer-after` works only with the Redis broker: the proxy can tell \
                 whether a worker read an interaction only from a Redis consumer group"
                    .to_owned(),
            ));
        }
        Ok(Self {
            auto_defer_after,
            projection,
            allow_mass_identify,
            session_start_reserve,
            token: token_from_env(sources)?,
            intents,
            shards,
            redis_url,
            redis_tls,
            broker,
            prefix,
            partitions,
            max_len: number("--stream-max-len")?
                .unwrap_or(DEFAULT_MAX_LEN)
                .max(1),
            keys,
            upstream,
            gateway_url,
            max_concurrency: u16::try_from(max_concurrency).unwrap_or(u16::MAX),
            shutdown_grace: Duration::from_secs(number("--shutdown-grace")?.unwrap_or(30)),
            metrics_listen,
            snapshot_secret,
            tls,
            otlp: crate::telemetry::load(&value, sources.env, "rda-proxy-gateway")?,
        })
    }
}

/// The delay `text` of `--auto-defer-after` (named `source`): a whole
/// number of milliseconds (`1500ms`) or seconds, decimals allowed (`2s`,
/// `1.5s`), between 500 ms and 2.5 s.
fn auto_defer_after(source: &str, text: &str) -> Result<Duration, ConfigError> {
    let invalid = || {
        ConfigError::Invalid(format!(
            "`{source}` must be `off` or a delay between 500ms and 2500ms, such as 2s or 1500ms"
        ))
    };
    let millis = if let Some(millis) = text.strip_suffix("ms") {
        millis.trim().parse::<u64>().map_err(|_| invalid())?
    } else if let Some(seconds) = text.strip_suffix('s') {
        let seconds = seconds.trim().parse::<f64>().map_err(|_| invalid())?;
        if !seconds.is_finite() || seconds < 0.0 {
            return Err(invalid());
        }
        // In range below, so the cast cannot truncate anything that matters.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let millis = (seconds * 1000.0).round() as u64;
        millis
    } else {
        return Err(invalid());
    };
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Responding to an Interaction": the initial response is due within 3
    // seconds; the defer needs a few hundred milliseconds of that.
    if !(500..=2500).contains(&millis) {
        return Err(invalid());
    }
    Ok(Duration::from_millis(millis))
}

/// The NATS or Kafka broker at `url`, with the other `--nats-*` or
/// `--kafka-*` settings `value` finds.
fn remote(
    url: String,
    value: &dyn Fn(&str) -> Option<(String, String)>,
    read: &dyn Fn(&str, &str) -> Result<String, ConfigError>,
) -> Result<BrokerChoice, ConfigError> {
    // The URL is never quoted: it may hold a password.
    if let Some(rest) = url.strip_prefix("kafka://") {
        if let Some((source, _)) = KAFKA_TLS.iter().find_map(|flag| value(flag)) {
            return Err(ConfigError::Invalid(format!(
                "`{source}` only applies to a Kafka broker with TLS; start its URL with \
                 kafka+tls://"
            )));
        }
        return kafka(rest, None, value);
    }
    if let Some(rest) = url.strip_prefix("kafka+tls://") {
        return kafka(rest, Some(tls_files(KAFKA_TLS, value, read)?), value);
    }
    if !(url.starts_with("nats://") || url.starts_with("tls://")) {
        return Err(ConfigError::Invalid(
            "the broker must be `redis`, a NATS URL starting with nats:// or tls://, or a Kafka \
             URL starting with kafka:// or kafka+tls://"
                .to_owned(),
        ));
    }
    let name = |flag: &str, default: &str, valid: fn(&str) -> bool| {
        let (source, text) = value(flag).unwrap_or_else(|| (flag.to_owned(), default.to_owned()));
        if valid(&text) {
            Ok(text)
        } else {
            Err(ConfigError::Invalid(format!(
                "`{source}` must not be empty or contain spaces, `.`, `*` or `>`"
            )))
        }
    };
    fn plain(text: &str) -> bool {
        !text.is_empty() && !text.contains([' ', '*', '>', '/', '\\'])
    }
    Ok(BrokerChoice::Nats {
        url,
        credentials: value("--nats-creds-file").map(|(_, path)| path),
        tls: match NATS_TLS.iter().any(|flag| value(flag).is_some()) {
            true => Some(tls_files(NATS_TLS, value, read)?),
            false => None,
        },
        stream: name("--nats-stream", "RDA", |text| {
            plain(text) && !text.contains('.')
        })?,
        subject: name("--nats-subject", "rda", |text| {
            plain(text) && !text.starts_with('.') && !text.ends_with('.')
        })?,
    })
}

/// The options for TLS connections to Kafka: authorities, certificate, key.
const KAFKA_TLS: [&str; 3] = ["--kafka-ca-file", "--kafka-cert-file", "--kafka-key-file"];

/// The same for the NATS broker.
const NATS_TLS: [&str; 3] = ["--nats-ca-file", "--nats-cert-file", "--nats-key-file"];

/// The same for the Redis server.
const REDIS_TLS: [&str; 3] = ["--redis-ca-file", "--redis-cert-file", "--redis-key-file"];

/// Reads the files that `flags` (authorities, certificate, key) name and checks
/// them.
fn tls_files(
    flags: [&str; 3],
    value: &dyn Fn(&str) -> Option<(String, String)>,
    read: &dyn Fn(&str, &str) -> Result<String, ConfigError>,
) -> Result<TlsFiles, ConfigError> {
    let [_, cert_flag, key_flag] = flags;
    let [ca, cert, key] = flags.map(value);
    let invalid = |source: &str, error: TlsError| {
        ConfigError::Invalid(format!("the file named by `{source}`: {error}"))
    };
    let ca = match ca {
        Some((source, path)) => {
            let pem = read(&source, &path)?;
            TrustRoots::from_pem(pem.as_bytes()).map_err(|error| invalid(&source, error))?;
            Some(pem)
        }
        None => None,
    };
    let identity = match (cert, key) {
        (None, None) => None,
        (Some(cert), Some(key)) => {
            let (chain, private) = (read(&cert.0, &cert.1)?, read(&key.0, &key.1)?);
            Identity::from_pem(chain.as_bytes(), private.as_bytes())
                .map_err(|error| invalid(&format!("{}` / `{}", cert.0, key.0), error))?;
            Some((chain, private))
        }
        (Some((source, _)), None) | (None, Some((source, _))) => {
            return Err(ConfigError::Invalid(format!(
                "`{source}` needs its pair; set both `{cert_flag}` and `{key_flag}`"
            )));
        }
    };
    Ok(TlsFiles { ca, identity })
}

/// The Kafka broker of the URL `rest` (after `kafka://` or `kafka+tls://`):
/// `[user:password@]host:port[,host:port...]`.
fn kafka(
    rest: &str,
    tls: Option<TlsFiles>,
    value: &dyn Fn(&str) -> Option<(String, String)>,
) -> Result<BrokerChoice, ConfigError> {
    let rest = rest.trim_end_matches('/');
    let (user, hosts) = match rest.rsplit_once('@') {
        Some((user, hosts)) => (Some(user), hosts),
        None => (None, rest),
    };
    let brokers: Vec<String> = hosts
        .split(',')
        .map(|host| host.trim().to_owned())
        .collect();
    if brokers.iter().any(|host| {
        host.rsplit_once(':')
            .is_none_or(|(name, port)| name.is_empty() || port.parse::<u16>().is_err())
    }) {
        return Err(ConfigError::Invalid(
            "a Kafka URL lists its brokers as host:port, separated by commas: \
             kafka://[user:password@]host:port[,host:port...]"
                .to_owned(),
        ));
    }
    let mechanism = match value("--kafka-sasl") {
        None => KafkaSasl::ScramSha512,
        Some((source, text)) => match text.as_str() {
            "plain" => KafkaSasl::Plain,
            "scram-sha-256" => KafkaSasl::ScramSha256,
            "scram-sha-512" => KafkaSasl::ScramSha512,
            _ => {
                return Err(ConfigError::Invalid(format!(
                    "`{source}` must be scram-sha-256, scram-sha-512 or plain"
                )));
            }
        },
    };
    let sasl = match user.map(|user| user.split_once(':')) {
        None => None,
        Some(Some((name, password))) if !name.is_empty() => {
            Some((mechanism, name.to_owned(), password.to_owned()))
        }
        Some(_) => {
            return Err(ConfigError::Invalid(
                "the user part of a Kafka URL must be user:password".to_owned(),
            ));
        }
    };
    let (source, prefix) =
        value("--kafka-prefix").unwrap_or_else(|| ("--kafka-prefix".to_owned(), "rda".to_owned()));
    if prefix.is_empty()
        || prefix.len() > 200
        || !prefix
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(ConfigError::Invalid(format!(
            "`{source}` must be 1 to 200 ASCII letters, digits, `.`, `_` or `-`"
        )));
    }
    Ok(BrokerChoice::Kafka {
        brokers,
        sasl,
        tls,
        prefix,
    })
}

/// The range of proxy `ordinal` for `PER/TOTAL`: shards
/// `ordinal × PER` up to `PER` more, at most `TOTAL`.
fn shards_of(ordinal: u64, text: &str, source: &str) -> Result<Shards, ConfigError> {
    let invalid = || {
        ConfigError::Invalid(format!(
            "`{source}` must be PER/TOTAL with 0 < PER <= TOTAL, such as 16/64"
        ))
    };
    let (per, total) = text.split_once('/').ok_or_else(invalid)?;
    let parse = |text: &str| text.trim().parse::<u32>().map_err(|_| invalid());
    let (per, total) = (parse(per)?, parse(total)?);
    if per == 0 || per > total {
        return Err(invalid());
    }
    let start = u32::try_from(ordinal)
        .ok()
        .and_then(|ordinal| ordinal.checked_mul(per))
        .filter(|start| *start < total)
        .ok_or_else(|| {
            ConfigError::Invalid(format!(
                "proxy {ordinal} with {per} shards each gets no shard of {total}; run fewer \
                 proxies or more shards per proxy"
            ))
        })?;
    Ok(Shards {
        start,
        end: start.saturating_add(per).min(total),
        total,
    })
}

/// Parses `START..END/TOTAL`.
fn shards(text: &str, source: &str) -> Result<Shards, ConfigError> {
    let invalid = || {
        ConfigError::Invalid(format!(
            "`{source}` must be a shard range START..END/TOTAL with START < END <= TOTAL, \
             such as 0..16/64"
        ))
    };
    let (range, total) = text.split_once('/').ok_or_else(invalid)?;
    let (start, end) = range.split_once("..").ok_or_else(invalid)?;
    let parse = |text: &str| text.trim().parse::<u32>().map_err(|_| invalid());
    let shards = Shards {
        start: parse(start)?,
        end: parse(end)?,
        total: parse(total)?,
    };
    if shards.start >= shards.end || shards.end > shards.total {
        return Err(invalid());
    }
    Ok(shards)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(args: &[&str], env: &[(&str, &str)]) -> Result<GatewayConfig, ConfigError> {
        let lookup = |name: &str| {
            env.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        };
        let read = |path: &str| match path {
            "redis.txt" => Ok("redis://:hunter2@10.0.0.5:6379/2\n".to_owned()),
            "mac.txt" => Ok("an envelope secret of at least thirty-two bytes\n".to_owned()),
            "short.txt" => Ok("too short".to_owned()),
            "snapshot.txt" => Ok("snapshot-secret\n".to_owned()),
            "nats.txt" => Ok("nats://worker:hunter3@10.0.0.6:4222\n".to_owned()),
            "kafka.txt" => Ok("kafka://bot:hunter4@k0:9092,k1:9092\n".to_owned()),
            _ if path.ends_with(".pem") => std::fs::read_to_string(format!(
                "{}/../rda-rt/tests/fixtures/tls/{path}",
                env!("CARGO_MANIFEST_DIR")
            )),
            _ => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "not found",
            )),
        };
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        GatewayConfig::load(
            &args,
            &Sources {
                env: &lookup,
                env_names: env.iter().map(|(name, _)| (*name).to_owned()).collect(),
                read: &read,
            },
        )
    }

    const BASE: &[(&str, &str)] = &[
        ("RDA_TOKEN", "bot.token"),
        ("RDA_PROXY_REDIS_URL", "redis://127.0.0.1:6379/0"),
        ("RDA_PROXY_INTENTS", "513"),
    ];

    #[test]
    fn auto_defer_is_off_by_default_and_needs_the_redis_broker() {
        assert_eq!(load(&[], BASE).unwrap().auto_defer_after, None);
        let after =
            |text: &str| load(&["--auto-defer-after", text], BASE).map(|c| c.auto_defer_after);
        assert_eq!(after("2s").unwrap(), Some(Duration::from_secs(2)));
        assert_eq!(after("1.5s").unwrap(), Some(Duration::from_millis(1500)));
        assert_eq!(after("800ms").unwrap(), Some(Duration::from_millis(800)));
        assert_eq!(after("off").unwrap(), None);
        for wrong in ["3s", "100ms", "2", "soon", "-1s", "NaNs"] {
            assert!(after(wrong).is_err(), "{wrong}");
        }
        let env = [
            BASE[0],
            BASE[1],
            BASE[2],
            ("RDA_PROXY_AUTO_DEFER_AFTER", "2s"),
        ];
        assert_eq!(
            load(&[], &env).unwrap().auto_defer_after,
            Some(Duration::from_secs(2))
        );
        let Err(ConfigError::Invalid(message)) = load(&["--broker", "nats://127.0.0.1:4222"], &env)
        else {
            panic!("accepted with NATS");
        };
        assert!(message.contains("Redis broker"), "{message}");
    }

    #[test]
    fn defaults_and_overrides() {
        let config = load(&[], BASE).unwrap();
        assert_eq!(config.intents.bits(), 513);
        assert_eq!((config.partitions, config.max_len), (256, 10_000));
        assert_eq!(config.prefix, "rda:");
        assert!(config.shards.is_none() && config.keys.is_none());
        assert_eq!(config.metrics_listen.to_string(), "127.0.0.1:9091");
        assert!(config.serves_snapshots(), "loopback: without a secret");
        let ranged = |ordinal: &str| {
            let env = [BASE[0], BASE[1], BASE[2], ("RDA_PROXY_ORDINAL", ordinal)];
            load(&["--shards-per-proxy", "16/40"], &env)
                .unwrap()
                .shards
                .unwrap()
                .to_string()
        };
        assert_eq!(ranged("1"), "16..32/40");
        assert_eq!(ranged("2"), "32..40/40");

        let config = load(
            &[
                "--shards",
                "16..32/64",
                "--partitions=512",
                "--mac-key-file",
                "mac.txt",
                "--mac-key-id",
                "4",
                "--redis-file",
                "redis.txt",
                "--redis-prefix",
                "bot:",
                "--metrics-listen",
                "0.0.0.0:9100",
            ],
            &[("RDA_TOKEN", "bot.token"), ("RDA_PROXY_INTENTS", "1")],
        )
        .unwrap();
        let shards = config.shards.unwrap();
        assert_eq!(shards.to_string(), "16..32/64");
        assert!(shards.is_aligned(16) && !shards.is_aligned(32));
        assert_eq!(config.partitions, 512);
        assert_eq!(config.keys.as_ref().unwrap().signing_id(), 4);
        assert_eq!(config.prefix, "bot:");
        assert_eq!(config.metrics_listen.to_string(), "0.0.0.0:9100");
        assert!(
            !config.serves_snapshots(),
            "off loopback: only with a secret"
        );
        let config = load(
            &["--metrics-listen", "0.0.0.0:9100"],
            &[
                BASE[0],
                BASE[1],
                BASE[2],
                ("RDA_PROXY_SNAPSHOT_SECRET_FILE", "snapshot.txt"),
            ],
        )
        .unwrap();
        assert!(config.serves_snapshots());
        assert_eq!(
            config.snapshot_secret.unwrap().expose_secret(),
            "snapshot-secret"
        );
        let debug = format!("{:?}", load(&["--redis-file", "redis.txt"], &BASE[..1]));
        assert!(!debug.contains("hunter2"), "{debug}");
    }

    #[test]
    fn the_cache_projection_is_off_unless_turned_on() {
        assert_eq!(load(&[], BASE).unwrap().projection, None);
        let config = load(&["--project-cache", "on", "--project-members", "500"], BASE).unwrap();
        assert_eq!(
            config.projection,
            Some(Projection {
                members: 500,
                voice_states: false,
                ttl: Duration::from_secs(86_400)
            })
        );
        let config = load(
            &["--project-cache", "on", "--project-voice-states", "on"],
            BASE,
        )
        .unwrap();
        assert!(config.projection.unwrap().voice_states);
        assert!(
            load(
                &["--project-cache", "on", "--project-voice-states", "1"],
                BASE
            )
            .is_err()
        );
        assert!(
            load(&["--project-voice-states", "on"], BASE).is_err(),
            "needs the projection"
        );
        let env = [BASE[0], BASE[1], BASE[2], ("RDA_PROXY_PROJECTION_TTL", "5")];
        let config = load(&["--project-cache=on"], &env).unwrap();
        assert_eq!(
            config.projection.unwrap().ttl,
            Duration::from_secs(60),
            "at least a minute"
        );
        assert!(load(&["--project-cache", "yes"], BASE).is_err());
        assert!(
            load(&["--project-members", "5"], BASE).is_err(),
            "needs the projection"
        );
        assert!(load(&["--project-cache", "off", "--projection-ttl", "60"], BASE).is_err());
    }

    #[test]
    fn the_broker_is_redis_unless_a_nats_url_is_given() {
        assert_eq!(load(&[], BASE).unwrap().broker, BrokerChoice::Redis);
        assert_eq!(
            load(&["--broker", "redis"], BASE).unwrap().broker,
            BrokerChoice::Redis
        );
        let config = load(
            &[
                "--broker-file",
                "nats.txt",
                "--nats-stream",
                "BOT",
                "--nats-creds-file",
                "bot.creds",
            ],
            BASE,
        )
        .unwrap();
        assert_eq!(
            config.broker,
            BrokerChoice::Nats {
                url: "nats://worker:hunter3@10.0.0.6:4222".to_owned(),
                credentials: Some("bot.creds".to_owned()),
                tls: None,
                stream: "BOT".to_owned(),
                subject: "rda".to_owned(),
            }
        );
        assert!(!format!("{config:?}").contains("hunter3"));
        let config = load(
            &[
                "--broker-file",
                "kafka.txt",
                "--kafka-sasl",
                "scram-sha-256",
            ],
            BASE,
        )
        .unwrap();
        assert_eq!(
            config.broker,
            BrokerChoice::Kafka {
                brokers: vec!["k0:9092".to_owned(), "k1:9092".to_owned()],
                sasl: Some((
                    KafkaSasl::ScramSha256,
                    "bot".to_owned(),
                    "hunter4".to_owned()
                )),
                tls: None,
                prefix: "rda".to_owned(),
            }
        );
        assert!(!format!("{config:?}").contains("hunter4"));
        let config = load(
            &["--broker", "kafka://k0:9092", "--kafka-prefix", "bot.prod"],
            BASE,
        )
        .unwrap();
        assert!(matches!(
            config.broker,
            BrokerChoice::Kafka { sasl: None, ref prefix, .. } if prefix == "bot.prod"
        ));
        let env = [
            BASE[0],
            BASE[1],
            BASE[2],
            ("RDA_PROXY_BROKER", "tls://nats:4222"),
        ];
        assert!(matches!(
            load(&[], &env).unwrap().broker,
            BrokerChoice::Nats { .. }
        ));
        let invalid = |args: &[&str]| match load(args, BASE) {
            Err(ConfigError::Invalid(message)) => message,
            other => panic!("expected an invalid setting, got {other:?}"),
        };
        assert!(invalid(&["--broker", "amqp://x"]).contains("kafka://"));
        assert!(invalid(&["--broker", "kafka://x"]).contains("host:port"));
        assert!(invalid(&["--broker", "kafka://k:9092", "--kafka-sasl", "md5"]).contains("scram"));
        assert!(invalid(&["--broker", "kafka://bot@k:9092"]).contains("user:password"));
        assert!(invalid(&["--kafka-prefix", "bot"]).contains("Kafka broker"));
        assert!(invalid(&["--kafka-ca-file", "ca.pem"]).contains("Kafka broker"));
        let plain = ["--broker", "kafka://k:9092", "--kafka-ca-file", "ca.pem"];
        assert!(invalid(&plain).contains("kafka+tls://"));
        fn kafka<'a>(more: &[&'a str]) -> Vec<&'a str> {
            [&["--broker", "kafka+tls://u:hunter5@k:9093"], more].concat()
        }
        let config = load(&kafka(&[]), BASE).unwrap();
        let BrokerChoice::Kafka { tls, brokers, .. } = &config.broker else {
            panic!("not Kafka: {config:?}");
        };
        assert_eq!(brokers, &["k:9093"]);
        assert_eq!(
            tls,
            &Some(TlsFiles {
                ca: None,
                identity: None
            })
        );
        let files = [
            "--kafka-ca-file",
            "ca.pem",
            "--kafka-cert-file",
            "client.pem",
            "--kafka-key-file",
            "client-key.pem",
        ];
        let config = load(&kafka(&files), BASE).unwrap();
        let shown = format!("{config:?}");
        assert!(
            shown.contains("own_ca: true, client_certificate: true"),
            "{shown}"
        );
        assert!(
            !shown.contains("hunter5") && !shown.contains("BEGIN"),
            "{shown}"
        );
        assert!(invalid(&kafka(&files[2..4])).contains("needs its pair"));
        assert!(invalid(&kafka(&["--kafka-ca-file", "client-key.pem"])).contains("no certificate"));
        assert!(invalid(&["--broker", "kafka://k:9092", "--nats-stream", "A"]).contains("NATS"));
        assert!(invalid(&["--nats-stream", "BOT"]).contains("NATS broker"));
        assert!(invalid(&["--nats-ca-file", "ca.pem"]).contains("NATS broker"));
        assert!(invalid(&["--redis-ca-file", "ca.pem"]).contains("rediss://"));
        let half = ["--broker", "nats://x", "--nats-cert-file", "client.pem"];
        assert!(invalid(&half).contains("both `--nats-cert-file` and `--nats-key-file`"));
        assert!(
            invalid(&["--broker", "nats://x", "--nats-stream", "a.b"]).contains("--nats-stream")
        );
        assert!(
            invalid(&["--broker", "nats://x", "--broker-file", "nats.txt"]).contains("not both")
        );
    }

    #[test]
    fn mistakes_are_refused() {
        let invalid = |args: &[&str], env: &[(&str, &str)]| match load(args, env) {
            Err(ConfigError::Invalid(message)) => message,
            other => panic!("expected an invalid setting, got {other:?}"),
        };
        assert!(invalid(&[], &BASE[..2]).contains("--intents"));
        // 1 << 40 is no intent.
        let unknown = invalid(&["--intents", "1099511628289"], &BASE[..2]);
        assert!(unknown.contains("(1099511627776)"), "{unknown}");
        assert!(invalid(&[], &[BASE[0], BASE[2]]).contains("needs Redis"));
        assert!(invalid(&["--shards", "4..4/8"], BASE).contains("START < END"));
        assert!(invalid(&["--shards", "0..9/8"], BASE).contains("START < END"));
        assert!(invalid(&["--gateway-url", "ws://127.0.0.1:1"], BASE).contains("--shards"));
        assert!(invalid(&["--mac-key-file", "short.txt"], BASE).contains("at least 32"));
        assert!(invalid(&["--shards-per-proxy", "16/64"], BASE).contains("--ordinal"));
        assert!(invalid(&["--ordinal", "1"], BASE).contains("--shards-per-proxy"));
        assert!(
            invalid(&["--shards-per-proxy", "16/64", "--ordinal", "4"], BASE)
                .contains("gets no shard")
        );
        assert!(
            invalid(&["--shards", "0..1/1", "--shards-per-proxy", "1/1"], BASE)
                .contains("not both")
        );
        assert!(
            invalid(&["--shards-per-proxy", "0/64", "--ordinal", "0"], BASE).contains("PER/TOTAL")
        );
        assert!(invalid(&["--redis-prefix", "{x}"], BASE).contains("prefix"));
        assert!(invalid(&["--metrics-listen", "9091"], BASE).contains("IP address"));
        let mut typo = BASE.to_vec();
        typo.push(("RDA_PROXY_PARTITION", "8"));
        assert!(invalid(&[], &typo).contains("RDA_PROXY_PARTITION"));
        assert!(matches!(
            load(&["--listen", "x"], BASE),
            Err(ConfigError::Usage(_))
        ));
    }

    #[test]
    fn session_start_options() {
        let config = load(&[], BASE).unwrap();
        assert!(!config.allow_mass_identify);
        assert_eq!(config.session_start_reserve, None);
        let mut env = BASE.to_vec();
        env.push(("RDA_PROXY_ALLOW_MASS_IDENTIFY", "on"));
        let config = load(&["--session-start-reserve", "40"], &env).unwrap();
        assert!(config.allow_mass_identify);
        assert_eq!(config.session_start_reserve, Some(40));
        let config = load(&["--allow-mass-identify", "off"], &env).unwrap();
        assert!(
            !config.allow_mass_identify,
            "the flag wins over the variable"
        );

        let invalid = |args: &[&str]| match load(args, BASE) {
            Err(ConfigError::Invalid(message)) => message,
            other => panic!("expected an invalid setting, got {other:?}"),
        };
        assert!(invalid(&["--allow-mass-identify", "yes"]).contains("`on` or `off`"));
        assert!(invalid(&["--session-start-reserve", "-1"]).contains("whole number"));
        assert!(invalid(&["--session-start-reserve", "5000000000"]).contains("too large"));
        let pinned = [
            "--gateway-url",
            "wss://gateway.example",
            "--shards",
            "0..1/1",
            "--allow-mass-identify",
            "on",
        ];
        assert!(invalid(&pinned).contains("GET /gateway/bot"));
    }
}

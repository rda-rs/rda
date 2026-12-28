//! The settings of `rda-proxy rest`: command-line options over `RDA_PROXY_*`
//! environment variables over defaults, plus the secrets read from files.
//!
//! Everything is checked before the proxy starts: an unknown option or
//! `RDA_PROXY_*` variable, a value that does not parse, an unreadable
//! secret file or a listen address the proxy may not use without a secret
//! is an error, never a silent default.

use std::fmt;
use std::net::SocketAddr;
use std::time::Duration;

use rda_http::client::DEFAULT_BASE_URL;
use rda_http::proxy::ProxySecret;
use rda_http::ratelimit::{DEFAULT_GLOBAL_PER_SECOND, INVALID_REQUEST_LIMIT};
use rda_model::secret::{TOKEN_VARIABLES, Token};

use crate::cluster::Unavailable;
use crate::tls::{ClientCa, REDIS_FLAGS, ServerTls, TlsFiles, redis_tls_files};

/// The most bot tokens one proxy forwards for: far more than one IP
/// address serves well, but a wrong file must not start a limiter for every
/// line. Every request is compared with all of them.
pub(crate) const MAX_TOKENS: usize = 1000;

/// The options of `rda-proxy rest`: flag, environment variable, help text.
pub(crate) const OPTIONS: &[(&str, &str, &str)] = &[
    (
        "--listen",
        "RDA_PROXY_LISTEN",
        "Address for proxied requests [default: 127.0.0.1:8080]",
    ),
    (
        "--metrics-listen",
        "RDA_PROXY_METRICS_LISTEN",
        "Address for /healthz, /readyz and /metrics [default: 127.0.0.1:9090]",
    ),
    (
        "--secret-file",
        "RDA_PROXY_SECRET_FILE",
        "File with the proxy secret clients must send (off loopback this or --tls-client-ca-file is required)",
    ),
    (
        "--tls-cert-file",
        "RDA_PROXY_TLS_CERT_FILE",
        "PEM certificate chain to serve the --listen port over TLS with (with --tls-key-file)",
    ),
    (
        "--tls-key-file",
        "RDA_PROXY_TLS_KEY_FILE",
        "PEM private key of --tls-cert-file",
    ),
    (
        "--tls-client-ca-file",
        "RDA_PROXY_TLS_CLIENT_CA_FILE",
        "PEM CA certificates: clients must present a certificate one of them issued (mutual TLS)",
    ),
    (
        "--tokens-file",
        "RDA_PROXY_TOKENS_FILE",
        "File with the bot tokens to forward for, one per line; read again when it changes [default: RDA_TOKEN, RDA_TOKEN_FILE or DISCORD_TOKEN]",
    ),
    (
        "--global-limit",
        "RDA_PROXY_GLOBAL_LIMIT",
        "Requests per second per bot [default: 50]",
    ),
    (
        "--invalid-request-limit",
        "RDA_PROXY_INVALID_REQUEST_LIMIT",
        "Invalid requests per 10 minutes for this IP, at most 10000 [default: 10000]",
    ),
    (
        "--max-body-mib",
        "RDA_PROXY_MAX_BODY_MIB",
        "Largest request body in MiB [default: 100]",
    ),
    (
        "--shutdown-grace",
        "RDA_PROXY_SHUTDOWN_GRACE",
        "How long in-flight requests get on shutdown, such as 30s or 1m [default: 30s]",
    ),
    (
        "--upstream",
        "RDA_PROXY_UPSTREAM",
        "Discord API base URL [default: https://discord.com/api/v10]",
    ),
    (
        "--redis",
        "RDA_PROXY_REDIS_URL",
        "Redis URL for the invalid request count shared with other processes on this IP",
    ),
    (
        "--redis-file",
        "RDA_PROXY_REDIS_URL_FILE",
        "File with the Redis URL, when it holds a password (instead of --redis)",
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
        "--redis-counter",
        "RDA_PROXY_REDIS_COUNTER",
        "Name of the shared counter; one per egress IP address [default: default]",
    ),
    (
        "--redis-prefix",
        "RDA_PROXY_REDIS_PREFIX",
        "Prefix of the shared keys; every proxy of one bot uses the same [default: rda:]",
    ),
    (
        "--cluster-size",
        "RDA_PROXY_CLUSTER_SIZE",
        "Number of proxies sharing the bots' buckets and global limits in Redis (needs --redis); unset: limits stay in this process",
    ),
    (
        "--redis-unavailable",
        "RDA_PROXY_REDIS_UNAVAILABLE",
        "While a cluster cannot reach Redis: `local` (a 1/cluster-size share of the global limit) or `refuse` (503) [default: local]",
    ),
    crate::telemetry::OTLP_OPTION,
];

/// How long a shutdown may take unless `--shutdown-grace` says otherwise.
pub(crate) const DEFAULT_SHUTDOWN_GRACE: Duration = Duration::from_secs(30);

/// The most proxies a cluster is configured for; the fallback share of the
/// global limit would round to almost nothing beyond it.
pub(crate) const MAX_CLUSTER_SIZE: u32 = 50;

/// The file named by `--tokens-file`.
#[derive(Clone, Debug)]
pub(crate) struct TokensFile {
    pub(crate) path: String,
    /// The option or variable that named it, for messages.
    source: String,
}

impl TokensFile {
    /// The tokens in `text`, the file's content.
    pub(crate) fn parse(&self, text: &str) -> Result<Vec<Token>, ConfigError> {
        tokens(text, &self.source)
    }

    #[cfg(test)]
    pub(crate) fn new(path: String) -> Self {
        Self {
            path,
            source: "--tokens-file".to_owned(),
        }
    }
}

/// Where the invalid request count is shared with other processes.
pub(crate) struct SharedCounter {
    /// The Redis URL; it may hold a password, so it is never shown.
    pub(crate) url: String,
    /// The counter's name: one per egress IP address.
    pub(crate) name: String,
    /// The prefix of the shared keys.
    pub(crate) prefix: String,
    /// Own certificates for a `rediss://` server.
    pub(crate) tls: TlsFiles,
}

impl fmt::Debug for SharedCounter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedCounter")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// The settings of a REST proxy.
#[derive(Debug)]
pub(crate) struct RestConfig {
    /// Where proxied requests are accepted.
    pub(crate) listen: SocketAddr,
    /// Where the health and metrics endpoints are served.
    pub(crate) metrics_listen: SocketAddr,
    /// The secret clients must send, if any.
    pub(crate) secret: Option<ProxySecret>,
    /// TLS on the data port, if configured.
    pub(crate) tls: Option<ServerTls>,
    /// The bot tokens forwarded for.
    pub(crate) tokens: Vec<Token>,
    /// Where the tokens came from, to read them again when they change;
    /// `None` for a single token of the environment.
    pub(crate) tokens_file: Option<TokensFile>,
    /// Requests per second per bot.
    pub(crate) global_limit: u32,
    /// Invalid requests per ten minutes the brakes allow.
    pub(crate) invalid_request_limit: u32,
    /// The largest request body accepted, in bytes.
    pub(crate) max_body: usize,
    /// How long in-flight requests may take after a shutdown signal.
    pub(crate) shutdown_grace: Duration,
    /// Discord's API base URL, without a trailing slash.
    pub(crate) upstream: String,
    /// The shared invalid request counter, if one is configured.
    pub(crate) shared: Option<SharedCounter>,
    /// Set when the buckets and global limits are shared with other proxies
    /// (in the Redis of [`shared`](Self::shared)): what to do while Redis
    /// cannot be reached.
    pub(crate) cluster: Option<Unavailable>,
    /// Span and metric export, if configured.
    pub(crate) otlp: Option<crate::telemetry::Otlp>,
}

/// Why the settings were refused. The message names options, variables
/// and files, never a secret.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ConfigError {
    /// The command line is wrong (exit code 2).
    Usage(String),
    /// A setting is wrong or a secret cannot be read (exit code 78).
    Invalid(String),
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) | Self::Invalid(message) => f.write_str(message),
        }
    }
}

/// Where settings come from, so tests need no real environment or files.
pub(crate) struct Sources<'a> {
    /// The value of an environment variable.
    pub(crate) env: &'a dyn Fn(&str) -> Option<String>,
    /// The names of all environment variables (to find unknown ones).
    pub(crate) env_names: Vec<String>,
    /// Reads a file.
    pub(crate) read: &'a dyn Fn(&str) -> std::io::Result<String>,
}

impl RestConfig {
    /// Reads the settings from `args` (after `rest`) and `sources`.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Usage`] for an unknown option or one without a
    /// value; [`ConfigError::Invalid`] for everything else that is wrong.
    pub(crate) fn load(args: &[String], sources: &Sources<'_>) -> Result<Self, ConfigError> {
        let given = given(args, OPTIONS)?;
        check_environment(sources)?;
        // The command line wins over the environment.
        let value = |flag: &str| -> Option<(String, String)> {
            if let Some((_, value)) = given.iter().rev().find(|(name, _)| *name == flag) {
                return Some((flag.to_owned(), value.clone()));
            }
            let (_, var, _) = OPTIONS.iter().find(|(name, _, _)| *name == flag)?;
            (sources.env)(var)
                .filter(|value| !value.trim().is_empty())
                .map(|value| ((*var).to_owned(), value))
        };
        let parse = |flag: &str| -> Result<Option<u64>, ConfigError> {
            value(flag)
                .map(|(source, text)| {
                    text.trim().parse::<u64>().map_err(|_| {
                        ConfigError::Invalid(format!("`{source}` must be a whole number"))
                    })
                })
                .transpose()
        };
        let address = |flag: &str, default: &str| -> Result<SocketAddr, ConfigError> {
            let (source, text) = value(flag).unwrap_or((flag.to_owned(), default.to_owned()));
            text.trim().parse().map_err(|_| {
                ConfigError::Invalid(format!(
                    "`{source}` must be an IP address and port, such as 127.0.0.1:8080"
                ))
            })
        };
        let listen = address("--listen", "127.0.0.1:8080")?;
        let metrics_listen = address("--metrics-listen", "127.0.0.1:9090")?;
        let read = |source: &str, path: &str| {
            (sources.read)(path.trim()).map_err(|error| {
                ConfigError::Invalid(format!("cannot read the file named by `{source}`: {error}"))
            })
        };
        let secret = match value("--secret-file") {
            Some((source, path)) => {
                Some(ProxySecret::new(read(&source, &path)?).map_err(|error| {
                    ConfigError::Invalid(format!("the file named by `{source}`: {error}"))
                })?)
            }
            None => None,
        };
        let tls = crate::tls::load(&value, &read, ClientCa::Required)?;
        let (tokens, tokens_file) = match value("--tokens-file") {
            Some((source, path)) => {
                let file = TokensFile {
                    path: path.trim().to_owned(),
                    source,
                };
                (file.parse(&read(&file.source, &file.path)?)?, Some(file))
            }
            None => (vec![token_from_env(sources)?], None),
        };
        let upstream = value("--upstream")
            .map_or_else(|| DEFAULT_BASE_URL.to_owned(), |(_, url)| url)
            .trim()
            .trim_end_matches('/')
            .to_owned();
        if !(upstream.starts_with("https://") || upstream.starts_with("http://127.0.0.1")) {
            return Err(ConfigError::Invalid(
                "the upstream must be an https:// URL (plain http only to 127.0.0.1, for tests)"
                    .to_owned(),
            ));
        }
        let shared = shared_counter(&value, &read)?;
        let global_limit = in_range(parse("--global-limit")?, DEFAULT_GLOBAL_PER_SECOND.into())?;
        let cluster = cluster(
            &value,
            parse("--cluster-size")?,
            global_limit,
            shared.is_some(),
        )?;
        let config = Self {
            listen,
            metrics_listen,
            secret,
            tls,
            tokens,
            tokens_file,
            global_limit,
            invalid_request_limit: in_range(
                parse("--invalid-request-limit")?,
                INVALID_REQUEST_LIMIT.into(),
            )?
            .min(INVALID_REQUEST_LIMIT),
            max_body: usize::try_from(in_range(parse("--max-body-mib")?, 100)?)
                .unwrap_or(usize::MAX)
                .saturating_mul(1024 * 1024),
            shutdown_grace: duration(value("--shutdown-grace"), DEFAULT_SHUTDOWN_GRACE)?,
            upstream,
            shared,
            cluster,
            otlp: crate::telemetry::load(&value, sources.env, "rda-proxy-rest")?,
        };
        config.check_exposure()?;
        Ok(config)
    }

    /// Refuses to serve proxied requests off loopback without a secret or
    /// client certificates: anyone who reached the port could otherwise
    /// use the bot's limits.
    fn check_exposure(&self) -> Result<(), ConfigError> {
        let client_certificates = self.tls.as_ref().is_some_and(|tls| tls.client_ca);
        if self.secret.is_none() && !client_certificates && !self.listen.ip().is_loopback() {
            return Err(ConfigError::Invalid(format!(
                "the proxy listens on {} without a proxy secret or client certificates; set \
                 `--secret-file` (or RDA_PROXY_SECRET_FILE), require client certificates with \
                 `--tls-client-ca-file`, or listen on a loopback address",
                self.listen
            )));
        }
        Ok(())
    }
}

/// Whether `url` has a scheme the Redis store connects to: one server
/// (`redis://`, `rediss://`) or a Redis Cluster (`redis+cluster://`,
/// `rediss+cluster://`, with nodes separated by commas).
pub(crate) fn is_redis_url(url: &str) -> bool {
    [
        "redis://",
        "rediss://",
        "redis+cluster://",
        "rediss+cluster://",
    ]
    .iter()
    .any(|scheme| {
        url.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    })
}

/// The shared counter from `--redis` or `--redis-file` and
/// `--redis-counter`, if a Redis URL is given.
fn shared_counter(
    value: &dyn Fn(&str) -> Option<(String, String)>,
    read: &dyn Fn(&str, &str) -> Result<String, ConfigError>,
) -> Result<Option<SharedCounter>, ConfigError> {
    let url = match (value("--redis"), value("--redis-file")) {
        (Some(_), Some(_)) => {
            return Err(ConfigError::Invalid(
                "give the Redis URL once: `--redis` or `--redis-file`, not both".to_owned(),
            ));
        }
        (Some((_, url)), None) => url,
        (None, Some((source, path))) => read(&source, &path)?,
        (None, None) => {
            let needs_url = ["--redis-counter", "--redis-prefix"];
            let needs_url = needs_url.iter().chain(&REDIS_FLAGS);
            if let Some((source, _)) = needs_url.into_iter().find_map(|flag| value(flag)) {
                return Err(ConfigError::Invalid(format!(
                    "`{source}` needs a Redis URL; set `--redis` or `--redis-file`"
                )));
            }
            return Ok(None);
        }
    };
    let url = url.trim().to_owned();
    // The URL is not quoted: it may hold a password.
    if !crate::config::is_redis_url(&url) {
        return Err(ConfigError::Invalid(
            "the Redis URL must start with redis://, rediss://, redis+cluster:// or \
                 rediss+cluster://"
                .to_owned(),
        ));
    }
    let name = value("--redis-counter").map_or_else(|| "default".to_owned(), |(_, name)| name);
    let name = name.trim().to_owned();
    if name.is_empty() || name.contains(['{', '}']) {
        return Err(ConfigError::Invalid(
            "`--redis-counter` must not be empty or contain `{` or `}`".to_owned(),
        ));
    }
    let prefix = value("--redis-prefix").map_or_else(|| "rda:".to_owned(), |(_, prefix)| prefix);
    let prefix = prefix.trim().to_owned();
    if prefix.contains(['{', '}']) {
        return Err(ConfigError::Invalid(
            "`--redis-prefix` must not contain `{` or `}`".to_owned(),
        ));
    }
    let tls = redis_tls_files(&url, value, read)?;
    Ok(Some(SharedCounter {
        url,
        name,
        prefix,
        tls,
    }))
}

/// The cluster settings from `--cluster-size` and `--redis-unavailable`.
fn cluster(
    value: &dyn Fn(&str) -> Option<(String, String)>,
    size: Option<u64>,
    global_limit: u32,
    has_redis: bool,
) -> Result<Option<Unavailable>, ConfigError> {
    let policy = value("--redis-unavailable");
    let Some(size) = size else {
        if let Some((source, _)) = policy {
            return Err(ConfigError::Invalid(format!(
                "`{source}` only applies to a cluster; set `--cluster-size`"
            )));
        }
        return Ok(None);
    };
    if !has_redis {
        return Err(ConfigError::Invalid(
            "`--cluster-size` shares the limits in Redis; set `--redis` or `--redis-file`"
                .to_owned(),
        ));
    }
    let size = in_range(Some(size), 1)?;
    if size > MAX_CLUSTER_SIZE {
        return Err(ConfigError::Invalid(format!(
            "`--cluster-size` is {size}; at most {MAX_CLUSTER_SIZE} proxies share one bot's limits"
        )));
    }
    match policy.as_ref().map(|(source, text)| (source, text.trim())) {
        None | Some((_, "local")) => Ok(Some(Unavailable::Local {
            per_second: (global_limit / size).max(1),
        })),
        Some((_, "refuse")) => Ok(Some(Unavailable::Refuse)),
        Some((source, _)) => Err(ConfigError::Invalid(format!(
            "`{source}` must be `local` or `refuse`"
        ))),
    }
}

/// The options on the command line `args`, each checked against
/// `options`, as `(flag, value)`; `--flag value` and `--flag=value` both
/// work.
pub(crate) fn given(
    args: &[String],
    options: &[(&'static str, &str, &str)],
) -> Result<Vec<(&'static str, String)>, ConfigError> {
    let mut given = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        let Some((flag, _, _)) = options.iter().find(|(flag, _, _)| *flag == name) else {
            return Err(ConfigError::Usage(format!("unknown argument `{name}`")));
        };
        let value = match inline {
            Some(value) => value,
            None => args
                .next()
                .cloned()
                .ok_or_else(|| ConfigError::Usage(format!("`{flag}` needs a value")))?,
        };
        given.push((*flag, value));
    }
    Ok(given)
}

/// Refuses an `RDA_PROXY_*` variable that no subcommand knows: most likely
/// a typo that would otherwise be ignored silently. The variables
/// Kubernetes adds for a Service named `rda-proxy..` are let through.
pub(crate) fn check_environment(sources: &Sources<'_>) -> Result<(), ConfigError> {
    let known = |name: &String| {
        OPTIONS
            .iter()
            .chain(crate::gateway::config::OPTIONS)
            .any(|(_, var, _)| var == name)
    };
    match sources.env_names.iter().find(|name| {
        name.starts_with("RDA_PROXY_")
            && !known(name)
            && !rda_base::is_service_link(name, sources.env_names.iter().map(String::as_str))
    }) {
        Some(unknown) => Err(ConfigError::Invalid(format!(
            "unknown environment variable `{unknown}`; check its spelling"
        ))),
        None => Ok(()),
    }
}

/// A positive number fitting `u32`, or `default` when not given.
pub(crate) fn in_range(value: Option<u64>, default: u64) -> Result<u32, ConfigError> {
    match value {
        None => Ok(u32::try_from(default).unwrap_or(u32::MAX)),
        Some(0) => Err(ConfigError::Invalid(
            "numeric settings must be at least 1".to_owned(),
        )),
        Some(value) => u32::try_from(value)
            .map_err(|_| ConfigError::Invalid(format!("{value} is too large for a setting"))),
    }
}

/// The duration of an option that `setting` found, or `default`.
pub(crate) fn duration(
    setting: Option<(String, String)>,
    default: Duration,
) -> Result<Duration, ConfigError> {
    let Some((source, text)) = setting else {
        return Ok(default);
    };
    parse_duration(&text).ok_or_else(|| {
        ConfigError::Invalid(format!(
            "`{source}` must be a duration such as 500ms, 30s, 5m, 12h or 7d (a number alone \
             means seconds)"
        ))
    })
}

/// Reads `500ms`, `30s`, `1.5h`, `7d`; a number alone means seconds.
pub(crate) fn parse_duration(text: &str) -> Option<Duration> {
    let text = text.trim();
    let unit = text.find(|c: char| !c.is_ascii_digit() && c != '.');
    let (number, unit) = text.split_at(unit.unwrap_or(text.len()));
    let seconds = match unit.trim() {
        "ms" => 0.001,
        "" | "s" => 1.0,
        "m" => 60.0,
        "h" => 3600.0,
        "d" => 86_400.0,
        _ => return None,
    };
    let millis = (number.parse::<f64>().ok()? * seconds * 1000.0).round();
    // More would not be a mistake worth waiting for: some 30,000 years.
    if millis > 1e15 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Some(Duration::from_millis(millis as u64))
}

/// Parses a tokens file: one token per line; blank lines and lines
/// starting with `#` are skipped.
fn tokens(text: &str, source: &str) -> Result<Vec<Token>, ConfigError> {
    let mut tokens = Vec::new();
    for (number, line) in (1..).zip(text.lines()) {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let token = Token::new(line).map_err(|error| {
            ConfigError::Invalid(format!(
                "line {number} of the file named by `{source}`: {error}"
            ))
        })?;
        if !tokens.contains(&token) {
            tokens.push(token);
        }
    }
    if tokens.is_empty() {
        return Err(ConfigError::Invalid(format!(
            "the file named by `{source}` contains no bot token"
        )));
    }
    if tokens.len() > MAX_TOKENS {
        return Err(ConfigError::Invalid(format!(
            "the file named by `{source}` has {} tokens; one proxy forwards for at most {MAX_TOKENS}",
            tokens.len()
        )));
    }
    Ok(tokens)
}

/// The single bot token from `RDA_TOKEN`, `RDA_TOKEN_FILE` or
/// `DISCORD_TOKEN`.
pub(crate) fn token_from_env(sources: &Sources<'_>) -> Result<Token, ConfigError> {
    for name in TOKEN_VARIABLES {
        let Some(value) = (sources.env)(name).filter(|value| !value.trim().is_empty()) else {
            continue;
        };
        let text = if name.ends_with("_FILE") {
            (sources.read)(value.trim()).map_err(|error| {
                ConfigError::Invalid(format!("cannot read the file named by `{name}`: {error}"))
            })?
        } else {
            value
        };
        return Token::new(text)
            .map_err(|error| ConfigError::Invalid(format!("`{name}`: {error}")));
    }
    Err(ConfigError::Invalid(
        "no bot token: set `--tokens-file`, RDA_PROXY_TOKENS_FILE, RDA_TOKEN, RDA_TOKEN_FILE \
         or DISCORD_TOKEN"
            .to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn load(args: &[&str], env: &[(&str, &str)]) -> Result<RestConfig, ConfigError> {
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        let lookup = |name: &str| {
            env.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone())
        };
        let read = |path: &str| match path {
            "secret.txt" => Ok("proxy-secret\n".to_owned()),
            "tokens.txt" => Ok("# bots\nbot-one.a\n\nBot bot-two.b\nbot-one.a\n".to_owned()),
            "redis.txt" => Ok("redis://:hunter2@10.0.0.5:6379/2\n".to_owned()),
            pem if pem.ends_with(".pem") => std::fs::read_to_string(format!(
                "{}/../rda-rt/tests/fixtures/tls/{pem}",
                env!("CARGO_MANIFEST_DIR")
            )),
            _ => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "not found",
            )),
        };
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        RestConfig::load(
            &args,
            &Sources {
                env: &lookup,
                env_names: env.iter().map(|(k, _)| k.clone()).collect(),
                read: &read,
            },
        )
    }

    #[test]
    fn redis_urls_name_one_server_or_a_cluster() {
        assert!(super::is_redis_url("redis://127.0.0.1:6379/0"));
        assert!(super::is_redis_url("rediss://redis.internal:6380"));
        assert!(super::is_redis_url(
            "redis+cluster://10.0.0.1:7000,10.0.0.2:7000"
        ));
        assert!(super::is_redis_url("REDISS+CLUSTER://10.0.0.1:7000"));
        assert!(!super::is_redis_url("http://127.0.0.1:6379"));
        assert!(!super::is_redis_url("redis"));
    }

    #[test]
    fn defaults_listen_on_loopback_with_the_token_from_the_environment() {
        let config = load(&[], &[("RDA_TOKEN", "abc.def")]).unwrap();
        assert_eq!(config.listen.to_string(), "127.0.0.1:8080");
        assert_eq!(config.metrics_listen.to_string(), "127.0.0.1:9090");
        assert_eq!(config.tokens, vec![Token::new("abc.def").unwrap()]);
        assert_eq!(config.global_limit, 50);
        assert_eq!(config.invalid_request_limit, 10_000);
        assert_eq!(config.max_body, 100 * 1024 * 1024);
        assert_eq!(config.upstream, "https://discord.com/api/v10");
        assert!(config.secret.is_none());
    }

    #[test]
    fn the_variables_kubernetes_adds_for_a_service_are_accepted() {
        // What a pod gets for a Service named `rda-proxy`.
        let service = [
            ("RDA_TOKEN", "abc.def"),
            ("RDA_PROXY_SERVICE_HOST", "10.0.0.7"),
            ("RDA_PROXY_SERVICE_PORT", "80"),
            ("RDA_PROXY_PORT", "tcp://10.0.0.7:80"),
            ("RDA_PROXY_PORT_80_TCP", "tcp://10.0.0.7:80"),
            ("RDA_PROXY_PORT_80_TCP_ADDR", "10.0.0.7"),
        ];
        load(&[], &service).unwrap();
        let error = load(&[], &[("RDA_PROXY_PORT", "8080")]).unwrap_err();
        assert!(error.to_string().contains("RDA_PROXY_PORT"), "{error}");
    }

    #[test]
    fn options_override_the_environment_and_files_hold_the_secrets() {
        let config = load(
            &[
                "--listen=0.0.0.0:80",
                "--tokens-file",
                "tokens.txt",
                "--global-limit",
                "1200",
            ],
            &[
                ("RDA_PROXY_LISTEN", "127.0.0.1:1"),
                ("RDA_PROXY_SECRET_FILE", "secret.txt"),
            ],
        )
        .unwrap();
        assert_eq!(config.listen.to_string(), "0.0.0.0:80");
        assert_eq!(config.secret.unwrap().expose_secret(), "proxy-secret");
        assert_eq!(config.tokens.len(), 2, "duplicates are dropped");
        assert_eq!(config.global_limit, 1200);
    }

    #[test]
    fn non_loopback_listening_needs_a_secret() {
        let error = load(&["--listen", "0.0.0.0:8080"], &[("RDA_TOKEN", "abc.def")]).unwrap_err();
        assert!(matches!(&error, ConfigError::Invalid(m) if m.contains("--secret-file")));
    }

    #[test]
    fn client_certificates_also_allow_non_loopback_listening() {
        let token = [("RDA_TOKEN", "abc.def")];
        let server = [
            "--listen",
            "0.0.0.0:8443",
            "--tls-cert-file",
            "server.pem",
            "--tls-key-file",
            "server-key.pem",
        ];
        // TLS alone authenticates nobody.
        assert!(load(&server, &token).is_err());
        let mutual = [&server[..], &["--tls-client-ca-file", "ca.pem"]].concat();
        let config = load(&mutual, &token).unwrap();
        assert!(config.secret.is_none());
        assert!(config.tls.unwrap().client_ca);
    }

    #[test]
    fn mistakes_are_refused_without_showing_secrets() {
        let base = [("RDA_TOKEN", "abc.def")];
        assert!(matches!(
            load(&["--lsten", "x"], &base),
            Err(ConfigError::Usage(_))
        ));
        assert!(matches!(
            load(&["--listen"], &base),
            Err(ConfigError::Usage(_))
        ));
        assert!(matches!(
            load(&[], &[("RDA_TOKEN", "abc.def"), ("RDA_PROXY_LISTN", "x")]),
            Err(ConfigError::Invalid(m)) if m.contains("RDA_PROXY_LISTN")
        ));
        assert!(load(&["--global-limit", "0"], &base).is_err());
        assert!(load(&["--upstream", "http://discord.com/api/v10"], &base).is_err());
        assert!(load(&["--secret-file", "missing.txt"], &base).is_err());
        let error = load(&[], &[("RDA_TOKEN", "has space")]).unwrap_err();
        assert!(!error.to_string().contains("has space"), "{error}");
        assert!(load(&[], &[]).is_err(), "a token is required");
    }

    #[test]
    fn durations_have_units() {
        let grace = |text: &str| {
            load(&["--shutdown-grace", text], &[("RDA_TOKEN", "abc.def")])
                .map(|config| config.shutdown_grace)
        };
        let secs = Duration::from_secs;
        assert_eq!(grace("45").unwrap(), secs(45), "a number alone is seconds");
        assert_eq!(grace("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(grace(" 90s ").unwrap(), secs(90));
        assert_eq!(grace("1.5m").unwrap(), secs(90));
        assert_eq!(grace("2h").unwrap(), secs(7200));
        assert_eq!(grace("1d").unwrap(), secs(86_400));
        assert_eq!(grace("0").unwrap(), secs(0));
        for wrong in ["", "s", "-1s", "1 week", "1.2.3s", "1e3", "99999999999d"] {
            let error = grace(wrong).unwrap_err().to_string();
            assert!(error.contains("--shutdown-grace"), "{wrong}: {error}");
        }
    }

    #[test]
    fn redis_takes_its_own_certificates() {
        let base = [("RDA_TOKEN", "abc.def")];
        let files = [
            "--redis-ca-file",
            "ca.pem",
            "--redis-cert-file",
            "client.pem",
            "--redis-key-file",
            "client-key.pem",
        ];
        let with = |url: &str| load(&[&["--redis", url], &files[..]].concat(), &base);
        let tls = with("rediss://h").unwrap().shared.unwrap().tls;
        assert!(tls.ca.is_some() && tls.identity.is_some());
        tls.read().unwrap();
        assert!(with("REDISS+cluster://h:7000").is_ok());
        // A plain connection would ignore them.
        let error = with("redis://h").unwrap_err().to_string();
        assert!(error.contains("--redis-ca-file"), "{error}");
        let error = load(&files, &base).unwrap_err().to_string();
        assert!(error.contains("needs a Redis URL"), "{error}");
        let error = load(
            &["--redis", "rediss://h", "--redis-key-file", "ca.pem"],
            &base,
        );
        assert!(error.unwrap_err().to_string().contains("needs its pair"));
    }

    #[test]
    fn a_redis_url_shares_the_invalid_request_count() {
        let base = ("RDA_TOKEN", "abc.def");
        assert!(load(&[], &[base]).unwrap().shared.is_none());
        let shared = load(&["--redis", "redis://127.0.0.1:6379/0"], &[base])
            .unwrap()
            .shared
            .unwrap();
        assert_eq!(shared.url, "redis://127.0.0.1:6379/0");
        assert_eq!(shared.name, "default");
        assert_eq!(shared.prefix, "rda:");
        let shared = load(
            &["--redis-counter", "egress-1"],
            &[base, ("RDA_PROXY_REDIS_URL_FILE", "redis.txt")],
        )
        .unwrap()
        .shared
        .unwrap();
        assert_eq!(shared.url, "redis://:hunter2@10.0.0.5:6379/2");
        assert_eq!(shared.name, "egress-1");
        let shared = load(
            &["--redis", "redis://h", "--redis-prefix", "bot-1:"],
            &[base],
        )
        .unwrap()
        .shared
        .unwrap();
        assert_eq!(shared.prefix, "bot-1:");
        assert!(!format!("{shared:?}").contains("hunter2"));
    }

    #[test]
    fn a_cluster_size_shares_the_limits_with_a_fallback_share() {
        let base = ("RDA_TOKEN", "abc.def");
        let redis = ["--redis", "redis://127.0.0.1:6379/0"];
        assert_eq!(load(&redis, &[base]).unwrap().cluster, None);
        let config = load(&[&redis[..], &["--cluster-size", "3"]].concat(), &[base]).unwrap();
        assert_eq!(
            config.cluster,
            Some(Unavailable::Local { per_second: 16 }),
            "50 / 3, rounded down"
        );
        let config = load(
            &redis,
            &[
                base,
                ("RDA_PROXY_CLUSTER_SIZE", "2"),
                ("RDA_PROXY_REDIS_UNAVAILABLE", "refuse"),
            ],
        )
        .unwrap();
        assert_eq!(config.cluster, Some(Unavailable::Refuse));
        // Without Redis, with a wrong policy, or a policy without a cluster.
        assert!(load(&["--cluster-size", "2"], &[base]).is_err());
        let wrong = [
            &redis[..],
            &["--cluster-size", "2", "--redis-unavailable", "x"],
        ]
        .concat();
        assert!(load(&wrong, &[base]).is_err());
        assert!(
            load(
                &[&redis[..], &["--redis-unavailable", "refuse"]].concat(),
                &[base]
            )
            .is_err()
        );
        assert!(load(&[&redis[..], &["--cluster-size", "51"]].concat(), &[base]).is_err());
        assert!(load(&[&redis[..], &["--cluster-size", "0"]].concat(), &[base]).is_err());
    }

    #[test]
    fn wrong_redis_settings_are_refused_without_showing_the_url() {
        let base = ("RDA_TOKEN", "abc.def");
        let error = load(&["--redis", "http://:hunter2@host"], &[base]).unwrap_err();
        assert!(!error.to_string().contains("hunter2"), "{error}");
        assert!(load(&["--redis-counter", "x"], &[base]).is_err());
        assert!(
            load(&["--redis-prefix", "x:"], &[base]).is_err(),
            "needs a URL"
        );
        assert!(load(&["--redis", "redis://h", "--redis-prefix", "a{"], &[base]).is_err());
        assert!(
            load(
                &["--redis", "redis://h", "--redis-counter", "a{b}"],
                &[base]
            )
            .is_err()
        );
        assert!(
            load(
                &["--redis", "redis://h", "--redis-file", "redis.txt"],
                &[base]
            )
            .is_err()
        );
    }
}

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

/// The most bot tokens one proxy forwards for. The token list is fixed at
/// start-up and never grows with traffic.
pub(crate) const MAX_TOKENS: usize = 64;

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
        "File with the proxy secret clients must send (required off loopback)",
    ),
    (
        "--tokens-file",
        "RDA_PROXY_TOKENS_FILE",
        "File with the bot tokens to forward for, one per line [default: RDA_TOKEN, RDA_TOKEN_FILE or DISCORD_TOKEN]",
    ),
    (
        "--global-limit",
        "RDA_PROXY_GLOBAL_LIMIT",
        "Requests per second per bot [default: 50]",
    ),
    (
        "--invalid-request-limit",
        "RDA_PROXY_INVALID_REQUEST_LIMIT",
        "Invalid requests per 10 minutes for this IP [default: 10000]",
    ),
    (
        "--max-body-mib",
        "RDA_PROXY_MAX_BODY_MIB",
        "Largest request body in MiB [default: 100]",
    ),
    (
        "--shutdown-grace",
        "RDA_PROXY_SHUTDOWN_GRACE",
        "Seconds in-flight requests get on shutdown [default: 30]",
    ),
    (
        "--upstream",
        "RDA_PROXY_UPSTREAM",
        "Discord API base URL [default: https://discord.com/api/v10]",
    ),
];

/// The settings of a REST proxy.
#[derive(Debug)]
pub(crate) struct RestConfig {
    /// Where proxied requests are accepted.
    pub(crate) listen: SocketAddr,
    /// Where the health and metrics endpoints are served.
    pub(crate) metrics_listen: SocketAddr,
    /// The secret clients must send, if any.
    pub(crate) secret: Option<ProxySecret>,
    /// The bot tokens forwarded for.
    pub(crate) tokens: Vec<Token>,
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
        let mut given: Vec<(&str, String)> = Vec::new();
        let mut args = args.iter();
        while let Some(arg) = args.next() {
            let (name, inline) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value.to_owned())),
                None => (arg.as_str(), None),
            };
            let Some((flag, _, _)) = OPTIONS.iter().find(|(flag, _, _)| *flag == name) else {
                return Err(ConfigError::Usage(format!("unknown argument `{name}`")));
            };
            let value = match inline {
                Some(value) => value,
                None => args
                    .next()
                    .cloned()
                    .ok_or_else(|| ConfigError::Usage(format!("`{flag}` needs a value")))?,
            };
            given.push((flag, value));
        }
        if let Some(unknown) = sources.env_names.iter().find(|name| {
            name.starts_with("RDA_PROXY_") && !OPTIONS.iter().any(|(_, var, _)| var == name)
        }) {
            return Err(ConfigError::Invalid(format!(
                "unknown environment variable `{unknown}`; check its spelling"
            )));
        }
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
        let tokens = match value("--tokens-file") {
            Some((source, path)) => tokens(&read(&source, &path)?, &source)?,
            None => vec![token_from_env(sources)?],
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
        let config = Self {
            listen,
            metrics_listen,
            secret,
            tokens,
            global_limit: in_range(parse("--global-limit")?, DEFAULT_GLOBAL_PER_SECOND.into())?,
            invalid_request_limit: in_range(
                parse("--invalid-request-limit")?,
                INVALID_REQUEST_LIMIT.into(),
            )?
            .min(INVALID_REQUEST_LIMIT),
            max_body: usize::try_from(in_range(parse("--max-body-mib")?, 100)?)
                .unwrap_or(usize::MAX)
                .saturating_mul(1024 * 1024),
            shutdown_grace: Duration::from_secs(parse("--shutdown-grace")?.unwrap_or(30)),
            upstream,
        };
        config.check_exposure()?;
        Ok(config)
    }

    /// Refuses to serve proxied requests off loopback without a secret:
    /// anyone who reached the port could otherwise use the bot's limits.
    fn check_exposure(&self) -> Result<(), ConfigError> {
        if self.secret.is_none() && !self.listen.ip().is_loopback() {
            return Err(ConfigError::Invalid(format!(
                "the proxy listens on {} without a proxy secret; set `--secret-file` \
                 (or RDA_PROXY_SECRET_FILE) or listen on a loopback address",
                self.listen
            )));
        }
        Ok(())
    }
}

/// A positive number fitting `u32`, or `default` when not given.
fn in_range(value: Option<u64>, default: u64) -> Result<u32, ConfigError> {
    match value {
        None => Ok(u32::try_from(default).unwrap_or(u32::MAX)),
        Some(0) => Err(ConfigError::Invalid(
            "numeric settings must be at least 1".to_owned(),
        )),
        Some(value) => u32::try_from(value)
            .map_err(|_| ConfigError::Invalid(format!("{value} is too large for a setting"))),
    }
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
fn token_from_env(sources: &Sources<'_>) -> Result<Token, ConfigError> {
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
}

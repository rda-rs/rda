//! [`Config`]: RDA's own settings and the bot's sections, merged from
//! `rda.toml`, `RDA_*` environment variables and command-line arguments.

use std::fmt;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;

use rda_model::id::GuildId;
use rda_model::secret::Token;

/// The file [`Config::load`] reads when nothing names another one. It is
/// looked for in the current directory and may be missing.
pub const DEFAULT_FILE: &str = "rda.toml";

/// `RDA_*` variables that RDA's tools read or set and [`Config::load`]
/// accepts without using them. The CLI starts the bot with some of them
/// (`rda dev`, `rda commands`, `rda jobs` and others), and passes on what
/// the project's `.env` holds for itself.
const TOOL_VARIABLES: [&str; 10] = [
    "RDA_APPLICATION_ID",
    "RDA_EXPORT_COMMANDS",
    "RDA_FATAL_REQUEST",
    "RDA_FATAL_RESPONSE",
    "RDA_JOBS_REQUEST",
    "RDA_JOBS_RESPONSE",
    "RDA_RESHARD_REQUEST",
    "RDA_RESHARD_RESPONSE",
    "RDA_STOP_ON_STDIN_EOF",
    "RDA_UPDATE_COMMANDS_LOCK",
];

/// One of RDA's own settings that may come from every layer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Key {
    TokenFile,
    DevGuild,
    Shards,
    LogFilter,
    LogFormat,
    Mode,
}

impl Key {
    pub(super) const ALL: [Self; 6] = [
        Self::TokenFile,
        Self::DevGuild,
        Self::Shards,
        Self::LogFilter,
        Self::LogFormat,
        Self::Mode,
    ];

    /// The key in `rda.toml`.
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::TokenFile => "token_file",
            Self::DevGuild => "dev_guild",
            Self::Shards => "shards",
            Self::LogFilter => "log_filter",
            Self::LogFormat => "log_format",
            Self::Mode => "mode",
        }
    }

    /// The environment variable.
    fn variable(self) -> &'static str {
        match self {
            Self::TokenFile => "RDA_TOKEN_FILE",
            Self::DevGuild => "RDA_DEV_GUILD",
            Self::Shards => "RDA_SHARDS",
            // The variable every `tracing` filter already reads.
            Self::LogFilter => "RUST_LOG",
            Self::LogFormat => "RDA_LOG_FORMAT",
            Self::Mode => "RDA_MODE",
        }
    }

    /// The command-line argument.
    fn argument(self) -> &'static str {
        match self {
            Self::TokenFile => "--token-file",
            Self::DevGuild => "--dev-guild",
            Self::Shards => "--shards",
            Self::LogFilter => "--log-filter",
            Self::LogFormat => "--log-format",
            Self::Mode => "--mode",
        }
    }
}

/// Where a value came from, for error messages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Origin {
    /// A file, at a 1-based line and column when known.
    File(PathBuf, Option<(usize, usize)>),
    /// An environment variable.
    Variable(String),
    /// A command-line argument.
    Argument(String),
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(path, Some((line, column))) => {
                write!(f, "{}:{line}:{column}", path.display())
            }
            Self::File(path, None) => write!(f, "{}", path.display()),
            Self::Variable(name) => write!(f, "environment variable {name}"),
            Self::Argument(name) => write!(f, "argument {name}"),
        }
    }
}

/// A raw value of one of RDA's settings and where it came from.
#[derive(Clone, Debug)]
pub(super) struct Raw {
    pub(super) value: String,
    pub(super) origin: Origin,
}

/// Why a configuration could not be loaded or read: an unknown key, an
/// invalid value, a file that cannot be read or parsed, or a section that
/// does not fit its type.
///
/// The message says where the problem is (`rda.toml:3:13`, an environment
/// variable or an argument), which key, and what to do. It never contains
/// a secret such as the token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigError {
    origin: Option<Origin>,
    key: Option<String>,
    message: String,
}

impl ConfigError {
    pub(super) fn new(origin: Option<Origin>, key: Option<&str>, message: String) -> Self {
        Self {
            origin,
            key: key.map(str::to_owned),
            message,
        }
    }

    /// The key the problem is about: a key of `rda.toml` such as
    /// `dev_guild` or `music.volume`, if there is one.
    pub fn key(&self) -> Option<&str> {
        self.key.as_deref()
    }

    /// The file the problem is in, if it is in one.
    pub fn path(&self) -> Option<&Path> {
        match &self.origin {
            Some(Origin::File(path, _)) => Some(path),
            _ => None,
        }
    }

    /// The 1-based line in [`path`](Self::path), when known.
    pub fn line(&self) -> Option<usize> {
        match &self.origin {
            Some(Origin::File(_, Some((line, _)))) => Some(*line),
            _ => None,
        }
    }

    /// The 1-based column (in characters) in [`path`](Self::path), when
    /// known.
    pub fn column(&self) -> Option<usize> {
        match &self.origin {
            Some(Origin::File(_, Some((_, column)))) => Some(*column),
            _ => None,
        }
    }

    /// The environment variable (such as `RDA_DEV_GUILD`) or command-line
    /// argument (such as `--shards`) the problem is in, if it is in one.
    pub fn variable(&self) -> Option<&str> {
        match &self.origin {
            Some(Origin::Variable(name) | Origin::Argument(name)) => Some(name),
            _ => None,
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(origin) = &self.origin {
            write!(f, "{origin}: ")?;
        }
        if let Some(key) = &self.key {
            write!(f, "`{key}`: ")?;
        }
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

/// A range of shards out of a total, written `start..end/total`: the
/// shards `start` up to but not including `end`, of `total` shards (as
/// `RDA_SHARDS=0..16/16` or `shards = "0..16/16"` in `rda.toml`).
///
/// A full range (`0..total/total`) runs every shard in one process with a
/// fixed shard count instead of the one Discord recommends. A partial
/// range runs part of the bot's shards, so several processes together run
/// all of them ([`ClientBuilder::shards`](crate::client::ClientBuilder::shards));
/// they then share one identify queue, usually through
/// a Redis store.
///
/// A range should start at a multiple of the bot's `max_concurrency` (and
/// end at one, or at the total), so that each process owns whole identify
/// buckets: Discord lets one shard per bucket identify every five
/// seconds, and the shard's bucket is `shard % max_concurrency`. The
/// client checks this when it starts and refuses an unaligned range.
///
/// # Examples
///
/// ```
/// use rda::config::ShardRange;
///
/// let range: ShardRange = "0..4/4".parse().unwrap();
/// assert_eq!((range.start(), range.end(), range.total()), (0, 4, 4));
/// assert!(range.is_full());
/// assert!("4..2/8".parse::<ShardRange>().is_err());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShardRange {
    start: u32,
    end: u32,
    total: u32,
}

impl ShardRange {
    /// Every shard of `total`, or `None` when `total` is zero.
    pub fn full(total: u32) -> Option<Self> {
        (total > 0).then_some(Self {
            start: 0,
            end: total,
            total,
        })
    }

    /// The first shard.
    pub fn start(self) -> u32 {
        self.start
    }

    /// The shard after the last one.
    pub fn end(self) -> u32 {
        self.end
    }

    /// The total shard count of the bot.
    pub fn total(self) -> u32 {
        self.total
    }

    /// Whether the range holds every shard.
    pub fn is_full(self) -> bool {
        self.start == 0 && self.end == self.total
    }

    /// The shards `start` up to but not including `end`, of `total`.
    ///
    /// # Errors
    ///
    /// A [`ConfigError`] unless `start < end <= total`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::config::ShardRange;
    ///
    /// let range = ShardRange::new(16, 32, 64).unwrap();
    /// assert_eq!(range.to_string(), "16..32/64");
    /// assert!(ShardRange::new(8, 8, 64).is_err());
    /// ```
    pub fn new(start: u32, end: u32, total: u32) -> Result<Self, ConfigError> {
        if start >= end || end > total {
            return Err(ConfigError::new(
                None,
                Some(Key::Shards.name()),
                format!("a shard range needs start < end <= total, found {start}..{end}/{total}"),
            ));
        }
        Ok(Self { start, end, total })
    }

    /// The range of process number `ordinal` (counting from 0) when each
    /// process runs `per_process` shards of `total`: shards
    /// `ordinal × per_process` up to the next process's first, the last
    /// process taking what remains. For a Kubernetes StatefulSet the
    /// ordinal is the number at the end of the pod name.
    ///
    /// Choose `per_process` as a multiple of the bot's `max_concurrency`,
    /// so every process owns whole identify buckets.
    ///
    /// # Errors
    ///
    /// A [`ConfigError`] when `per_process` is zero or the process would
    /// get no shard (`ordinal × per_process >= total`).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::config::ShardRange;
    ///
    /// assert_eq!(ShardRange::from_ordinal(1, 16, 40).unwrap().to_string(), "16..32/40");
    /// assert_eq!(ShardRange::from_ordinal(2, 16, 40).unwrap().to_string(), "32..40/40");
    /// assert!(ShardRange::from_ordinal(3, 16, 40).is_err());
    /// ```
    pub fn from_ordinal(ordinal: u32, per_process: u32, total: u32) -> Result<Self, ConfigError> {
        let start = ordinal
            .checked_mul(per_process)
            .filter(|start| *start < total);
        match start {
            Some(start) if per_process > 0 => {
                Self::new(start, start.saturating_add(per_process).min(total), total)
            }
            _ => Err(ConfigError::new(
                None,
                Some(Key::Shards.name()),
                format!(
                    "process {ordinal} with {per_process} shards each gets no shard of {total}; \
                     run fewer processes or more shards per process"
                ),
            )),
        }
    }

    /// The range in the environment variable `RDA_SHARDS`
    /// (`start..end/total`, such as `RDA_SHARDS=0..16/64`), or `None`
    /// when it is not set. [`Config::load`] reads the same variable.
    ///
    /// # Errors
    ///
    /// A [`ConfigError`] naming the variable when its value is not a
    /// valid range.
    pub fn from_env() -> Result<Option<Self>, ConfigError> {
        let variable = Key::Shards.variable();
        match std::env::var(variable) {
            Ok(text) if !text.trim().is_empty() => {
                text.parse().map(Some).map_err(|error| ConfigError {
                    origin: Some(Origin::Variable(variable.to_owned())),
                    ..error
                })
            }
            _ => Ok(None),
        }
    }

    /// The shard numbers of the range.
    pub fn shards(self) -> std::ops::Range<u32> {
        self.start..self.end
    }

    /// Whether shard `shard` is in the range.
    pub fn contains(self, shard: u32) -> bool {
        self.shards().contains(&shard)
    }

    /// How many shards the range holds (never zero).
    pub fn len(self) -> u32 {
        self.end - self.start
    }

    /// Always `false`: a range holds at least one shard. (For the
    /// `len`/`is_empty` pair the standard library uses.)
    pub fn is_empty(self) -> bool {
        false
    }

    /// Whether the range owns whole identify buckets for a bot with
    /// `max_concurrency` buckets: it starts at a multiple of
    /// `max_concurrency` and ends at one or at the total. Always true for
    /// a full range and for `max_concurrency` 1 (or 0, treated as 1).
    ///
    /// ```
    /// use rda::config::ShardRange;
    ///
    /// let range = ShardRange::new(16, 32, 64).unwrap();
    /// assert!(range.is_aligned(16));
    /// assert!(!range.is_aligned(32));
    /// ```
    pub fn is_aligned(self, max_concurrency: u32) -> bool {
        let buckets = max_concurrency.max(1);
        self.start.is_multiple_of(buckets)
            && (self.end.is_multiple_of(buckets) || self.end == self.total)
    }
}

impl fmt::Display for ShardRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}/{}", self.start, self.end, self.total)
    }
}

/// Parses `start..end/total`.
impl FromStr for ShardRange {
    type Err = ConfigError;

    fn from_str(text: &str) -> Result<Self, ConfigError> {
        let invalid = || {
            ConfigError::new(
                None,
                Some(Key::Shards.name()),
                format!(
                    "expected `start..end/total` with start < end <= total, such as \
                     `0..16/16`, found {text:?}"
                ),
            )
        };
        let (range, total) = text.trim().split_once('/').ok_or_else(invalid)?;
        let (start, end) = range.split_once("..").ok_or_else(invalid)?;
        let number = |text: &str| text.trim().parse::<u32>().map_err(|_| invalid());
        let (start, end, total) = (number(start)?, number(end)?, number(total)?);
        Self::new(start, end, total).map_err(|_| invalid())
    }
}

/// Whether a bot sends the REST calls that change something on Discord.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Mode {
    /// Everything is sent: the normal mode.
    Live,
    /// Reads are sent, changes are not (see
    /// [`ClientBuilder::dry_run`](crate::client::ClientBuilder::dry_run)).
    DryRun,
}

impl Mode {
    /// The mode's name in configuration: `live` or `dry-run`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::DryRun => "dry-run",
        }
    }
}

/// RDA's own settings, after validation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Settings {
    pub(super) dev_guild: Option<GuildId>,
    pub(super) shards: Option<ShardRange>,
    pub(super) log_filter: Option<String>,
    pub(super) log_format: Option<&'static str>,
    pub(super) mode: Option<Mode>,
}

impl Settings {
    /// The names of the settings that differ from `other`.
    pub(super) fn changed(&self, other: &Self) -> Vec<&'static str> {
        let mut changed = Vec::new();
        if self.dev_guild != other.dev_guild {
            changed.push(Key::DevGuild.name());
        }
        if self.shards != other.shards {
            changed.push(Key::Shards.name());
        }
        if self.log_filter != other.log_filter {
            changed.push(Key::LogFilter.name());
        }
        if self.log_format != other.log_format {
            changed.push(Key::LogFormat.name());
        }
        if self.mode != other.mode {
            changed.push(Key::Mode.name());
        }
        changed
    }
}

/// Where the environment comes from.
type EnvSource = Arc<dyn Fn() -> Vec<(String, String)> + Send + Sync>;

/// Which file a loader reads.
#[derive(Clone, Debug)]
enum FileChoice {
    /// `rda.toml` in the current directory, if it exists.
    Default,
    /// This file, which must exist.
    Path(PathBuf),
    /// No file.
    None,
}

/// Sets up where [`Config`] reads from; start with [`Config::loader`].
///
/// The defaults are those of [`Config::load`]: `rda.toml` in the current
/// directory if it exists, the process environment and the process
/// arguments. Tests replace the environment and the arguments so they do
/// not depend on the machine:
///
/// ```
/// use rda::config::Config;
///
/// let config = Config::loader()
///     .without_file()
///     .env([("RDA_DEV_GUILD", "81384788765712384")])
///     .args(["--shards", "0..2/2"])
///     .load()
///     .unwrap();
/// assert_eq!(config.dev_guild().map(|guild| guild.get()), Some(81384788765712384));
/// assert_eq!(config.shards().map(|shards| shards.total()), Some(2));
/// ```
#[derive(Clone)]
#[must_use]
pub struct ConfigLoader {
    file: FileChoice,
    env: Option<EnvSource>,
    args: Option<Arc<[String]>>,
}

impl fmt::Debug for ConfigLoader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigLoader")
            .field("file", &self.file)
            .field("env", &self.env.as_ref().map_or("process", |_| "custom"))
            .field("args", &self.args)
            .finish()
    }
}

impl Default for ConfigLoader {
    fn default() -> Self {
        Self {
            file: FileChoice::Default,
            env: None,
            args: None,
        }
    }
}

impl ConfigLoader {
    /// Reads `path` instead of `rda.toml`; the file must exist. `RDA_CONFIG`
    /// and `--config` still win over it. Without the `config-file` feature
    /// loading fails, as the file cannot be read.
    pub fn file(mut self, path: impl Into<PathBuf>) -> Self {
        self.file = FileChoice::Path(path.into());
        self
    }

    /// Reads no file, unless `RDA_CONFIG` or `--config` names one.
    pub fn without_file(mut self) -> Self {
        self.file = FileChoice::None;
        self
    }

    /// Uses these variables instead of the process environment. Every
    /// load (and [`reload`](Config::reload)) sees the same ones; use
    /// [`env_source`](Self::env_source) for values that change.
    pub fn env<K, V>(self, vars: impl IntoIterator<Item = (K, V)>) -> Self
    where
        K: Into<String>,
        V: Into<String>,
    {
        let vars: Vec<(String, String)> = vars
            .into_iter()
            .map(|(name, value)| (name.into(), value.into()))
            .collect();
        self.env_source(move || vars.clone())
    }

    /// Reads the environment by calling `source` on every load, instead of
    /// reading the process environment.
    pub fn env_source(
        mut self,
        source: impl Fn() -> Vec<(String, String)> + Send + Sync + 'static,
    ) -> Self {
        self.env = Some(Arc::new(source));
        self
    }

    /// Uses these command-line arguments (without the program name)
    /// instead of the process arguments.
    pub fn args<A: Into<String>>(mut self, args: impl IntoIterator<Item = A>) -> Self {
        self.args = Some(args.into_iter().map(Into::into).collect());
        self
    }

    /// Reads and merges the layers.
    ///
    /// # Errors
    ///
    /// As for [`Config::load`].
    pub fn load(&self) -> Result<Config, ConfigError> {
        let env = match &self.env {
            Some(source) => source(),
            None => std::env::vars_os()
                .filter_map(|(name, value)| {
                    Some((name.into_string().ok()?, value.into_string().ok()?))
                })
                .collect(),
        };
        check_variables(&env)?;
        let variable = |name: &str| {
            env.iter()
                .find(|(key, value)| key == name && !value.trim().is_empty())
                .map(|(_, value)| value.clone())
        };
        let process_args;
        let args: &[String] = match &self.args {
            Some(args) => args,
            None => {
                process_args = std::env::args().skip(1).collect::<Vec<_>>();
                &process_args
            }
        };
        let arguments = parse_args(args)?;

        let (path, required) = match (arguments.config, variable("RDA_CONFIG"), &self.file) {
            (Some(path), _, _) | (None, Some(path), _) => (Some(PathBuf::from(path)), true),
            (None, None, FileChoice::Path(path)) => (Some(path.clone()), true),
            (None, None, FileChoice::Default) => (Some(PathBuf::from(DEFAULT_FILE)), false),
            (None, None, FileChoice::None) => (None, false),
        };
        let text = match path {
            Some(path) => read_file(&path, required)?.map(|text| (path, text)),
            None => None,
        };
        #[cfg(feature = "config-file")]
        let (file, from_file) = match text {
            Some((path, text)) => {
                let (document, values) = super::file::Document::parse(path, text)?;
                (Some(document), values)
            }
            None => (None, Vec::new()),
        };
        #[cfg(not(feature = "config-file"))]
        let from_file: Vec<(Key, Raw)> = match text {
            Some((path, _)) => {
                return Err(ConfigError::new(
                    Some(Origin::File(path, None)),
                    None,
                    "reading a configuration file needs the `config-file` feature of rda; \
                     enable it in Cargo.toml or remove the file"
                        .to_owned(),
                ));
            }
            None => Vec::new(),
        };

        // Later layers win: the file, then the environment, then arguments.
        let pick = |key: Key| -> Option<Raw> {
            arguments
                .values
                .iter()
                .rev()
                .find(|(found, _)| *found == key)
                .map(|(_, raw)| raw.clone())
                .or_else(|| {
                    variable(key.variable()).map(|value| Raw {
                        value,
                        origin: Origin::Variable(key.variable().to_owned()),
                    })
                })
                .or_else(|| {
                    from_file
                        .iter()
                        .find(|(found, _)| *found == key)
                        .map(|(_, raw)| raw.clone())
                })
        };
        let settings = Settings {
            dev_guild: pick(Key::DevGuild)
                .map(|raw| {
                    raw.value.trim().parse::<GuildId>().map_err(|_| {
                        invalid(
                            raw.origin,
                            Key::DevGuild,
                            format!(
                                "expected a guild ID (a positive number), found {:?}",
                                raw.value
                            ),
                        )
                    })
                })
                .transpose()?,
            shards: pick(Key::Shards)
                .map(|raw| {
                    raw.value
                        .parse::<ShardRange>()
                        .map_err(|error| ConfigError {
                            origin: Some(raw.origin),
                            ..error
                        })
                })
                .transpose()?,
            log_filter: pick(Key::LogFilter).map(|raw| raw.value.trim().to_owned()),
            log_format: pick(Key::LogFormat)
                .map(|raw| match raw.value.trim().to_ascii_lowercase().as_str() {
                    "text" => Ok("text"),
                    "pretty" => Ok("pretty"),
                    "json" => Ok("json"),
                    _ => Err(invalid(
                        raw.origin,
                        Key::LogFormat,
                        format!("expected `text`, `pretty` or `json`, found {:?}", raw.value),
                    )),
                })
                .transpose()?,
            mode: pick(Key::Mode)
                .map(|raw| match raw.value.trim().to_ascii_lowercase().as_str() {
                    "live" => Ok(Mode::Live),
                    "dry-run" => Ok(Mode::DryRun),
                    _ => Err(invalid(
                        raw.origin,
                        Key::Mode,
                        format!("expected `live` or `dry-run`, found {:?}", raw.value),
                    )),
                })
                .transpose()?,
        };

        // The token: `--token-file`, then the variables in the order
        // `Token::from_env` reads them, then `token_file` in the file.
        let mut candidates: Vec<Raw> = arguments
            .values
            .iter()
            .rev()
            .filter(|(key, _)| *key == Key::TokenFile)
            .map(|(_, raw)| raw.clone())
            .take(1)
            .collect();
        for name in rda_model::secret::TOKEN_VARIABLES {
            if let Some(value) = variable(name) {
                candidates.push(Raw {
                    value,
                    origin: Origin::Variable(name.to_owned()),
                });
            }
        }
        candidates.extend(
            from_file
                .iter()
                .filter(|(key, _)| *key == Key::TokenFile)
                .map(|(_, raw)| raw.clone()),
        );
        let token = candidates.into_iter().next().map(read_token).transpose()?;

        Ok(Config {
            inner: Arc::new(Data {
                loader: self.clone(),
                settings,
                token,
                #[cfg(feature = "config-file")]
                file,
            }),
        })
    }
}

/// The dev guild in `RDA_DEV_GUILD`, read through `lookup`, or `None` when
/// the variable is unset or blank. [`Config::load`] reads the same
/// variable and refuses the same values.
pub(crate) fn dev_guild_from_lookup(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<GuildId>, ConfigError> {
    let variable = Key::DevGuild.variable();
    let Some(value) = lookup(variable).filter(|value| !value.trim().is_empty()) else {
        return Ok(None);
    };
    value.trim().parse::<GuildId>().map(Some).map_err(|_| {
        invalid(
            Origin::Variable(variable.to_owned()),
            Key::DevGuild,
            format!("expected a guild ID (a positive number), found {value:?}"),
        )
    })
}

/// An invalid value error.
fn invalid(origin: Origin, key: Key, message: String) -> ConfigError {
    ConfigError::new(Some(origin), Some(key.name()), message)
}

/// Refuses an `RDA_*` variable that RDA does not know: a typo would
/// otherwise be ignored without a word. The variables Kubernetes adds for
/// a Service named `rda-..` are let through.
fn check_variables(env: &[(String, String)]) -> Result<(), ConfigError> {
    let known: Vec<&str> = Key::ALL
        .iter()
        .map(|key| key.variable())
        .chain(rda_model::secret::TOKEN_VARIABLES)
        .chain(["RDA_CONFIG"])
        .filter(|name| name.starts_with("RDA_"))
        .collect();
    for (name, _) in env {
        if !name.starts_with("RDA_")
            || known.contains(&name.as_str())
            || TOOL_VARIABLES.contains(&name.as_str())
            || rda_base::is_service_link(name, env.iter().map(|(name, _)| name.as_str()))
        {
            continue;
        }
        let hint = match closest(name, &known) {
            Some(close) => format!("did you mean {close}? "),
            None => String::new(),
        };
        return Err(ConfigError::new(
            Some(Origin::Variable(name.clone())),
            None,
            format!(
                "unknown RDA setting; {hint}RDA reads {}. Remove or rename the variable",
                known.join(", ")
            ),
        ));
    }
    Ok(())
}

/// The known name closest to `name`, if one is close enough to be a typo.
pub(super) fn closest<'a>(name: &str, known: &[&'a str]) -> Option<&'a str> {
    known
        .iter()
        .map(|candidate| (distance(name, candidate), *candidate))
        .filter(|(distance, candidate)| *distance <= 2.max(candidate.len() / 4))
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, candidate)| candidate)
}

/// The edit distance between two strings, by characters.
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut previous: Vec<usize> = (0..=b.len()).collect();
    for (i, left) in a.chars().enumerate() {
        let mut current = vec![i + 1];
        for (j, right) in b.iter().enumerate() {
            let substitution = previous[j] + usize::from(left != *right);
            current.push(substitution.min(previous[j + 1] + 1).min(current[j] + 1));
        }
        previous = current;
    }
    previous[b.len()]
}

/// The settings found among the command-line arguments.
#[derive(Default)]
struct Arguments {
    config: Option<String>,
    values: Vec<(Key, Raw)>,
}

/// Picks RDA's arguments (`--key value` or `--key=value`) out of `args`;
/// the others belong to the program and are left alone. `--` ends them.
fn parse_args(args: &[String]) -> Result<Arguments, ConfigError> {
    let mut found = Arguments::default();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == "--" {
            break;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (arg.as_str(), None),
        };
        if name == "--token" {
            return Err(ConfigError::new(
                Some(Origin::Argument(name.to_owned())),
                None,
                "a token on the command line is visible to every user of the machine; \
                 set RDA_TOKEN or pass a file with --token-file"
                    .to_owned(),
            ));
        }
        let key = Key::ALL.into_iter().find(|key| key.argument() == name);
        if key.is_none() && name != "--config" {
            continue;
        }
        let value = match inline {
            Some(value) => value,
            None => match rest.next() {
                Some(value) if !value.starts_with("--") => value.clone(),
                _ => {
                    return Err(ConfigError::new(
                        Some(Origin::Argument(name.to_owned())),
                        None,
                        format!("needs a value: `{name} <value>` or `{name}=<value>`"),
                    ));
                }
            },
        };
        match key {
            Some(key) => found.values.push((
                key,
                Raw {
                    value,
                    origin: Origin::Argument(name.to_owned()),
                },
            )),
            None => found.config = Some(value),
        }
    }
    Ok(found)
}

/// Reads the configuration file; `None` when an optional one is missing.
fn read_file(path: &Path, required: bool) -> Result<Option<String>, ConfigError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if !required && error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(ConfigError::new(
            Some(Origin::File(path.to_owned(), None)),
            None,
            format!("cannot read the configuration file: {error}"),
        )),
    }
}

/// Reads a secret from the file at `path`, trimmed.
pub(super) fn read_secret(path: &Path, origin: &Origin, key: &str) -> Result<String, ConfigError> {
    std::fs::read_to_string(path)
        .map(|text| text.trim().to_owned())
        .map_err(|error| {
            ConfigError::new(
                Some(origin.clone()),
                Some(key),
                format!("cannot read the secret file {}: {error}", path.display()),
            )
        })
}

/// Makes the token from its source, reading a `*_FILE` one from its file.
/// File paths from `rda.toml` were already made relative to it.
fn read_token(raw: Raw) -> Result<Token, ConfigError> {
    let is_file = match &raw.origin {
        Origin::Variable(name) => name.ends_with("_FILE"),
        Origin::Argument(_) | Origin::File(..) => true,
    };
    let text = if is_file {
        read_secret(
            Path::new(raw.value.trim()),
            &raw.origin,
            Key::TokenFile.name(),
        )?
    } else {
        raw.value
    };
    // The token itself is never part of the message.
    Token::new(text).map_err(|error| ConfigError::new(Some(raw.origin), None, error.to_string()))
}

/// The bot's configuration: RDA's own settings and the bot's sections,
/// merged from three layers, each overriding the one before:
///
/// 1. `rda.toml` (with the `config-file` feature): RDA's settings at the
///    top level, the bot's own settings in tables such as `[music]`,
/// 2. environment variables (`RDA_TOKEN`, `RDA_DEV_GUILD`, …),
/// 3. command-line arguments (`--dev-guild 123`, `--shards=0..4/4`, …).
///
/// | Setting | `rda.toml` | Environment | Argument |
/// |---|---|---|---|
/// | [token](Self::token) | `token_file` | `RDA_TOKEN`, `RDA_TOKEN_FILE`, `DISCORD_TOKEN` | `--token-file` |
/// | [dev guild](Self::dev_guild) | `dev_guild` | `RDA_DEV_GUILD` | `--dev-guild` |
/// | [shards](Self::shards) | `shards` | `RDA_SHARDS` | `--shards` |
/// | [log filter](Self::log_filter) | `log_filter` | `RUST_LOG` | `--log-filter` |
/// | [log format](Self::log_format) | `log_format` | `RDA_LOG_FORMAT` | `--log-format` |
/// | [mode](Self::mode) | `mode` | `RDA_MODE` | `--mode` |
/// | the file itself | | `RDA_CONFIG` | `--config` |
///
/// Configuration that is wrong or ambiguous stops the bot before it
/// connects: an `RDA_*` variable RDA does not know (a typo such as
/// `RDA_DEV_GIULD`), an unknown top-level key in `rda.toml`, or an
/// invalid value. The error says where (file, line and column; variable;
/// argument) and what to do.
///
/// **Secrets** are never read from plain keys of `rda.toml` or from the
/// command line, where they are easily leaked. They follow the `*_FILE`
/// rule: `RDA_TOKEN_FILE`, `token_file` or `--token-file` name a file
/// holding the token (a container or Kubernetes secret); a key such as
/// `password_file` in a section is replaced by `password` with the
/// contents of the file it names (see [`section`]).
///
/// Give the configuration to the client with
/// [`ClientBuilder::config`](crate::client::ClientBuilder::config); the
/// client then re-reads it on [`Reload`](crate::event::Reload) and hands
/// changed sections to [`ConfigWatch`](super::ConfigWatch) holders.
///
/// # Examples
///
/// ```no_run
/// use rda::config::Config;
/// use rda::prelude::*;
///
/// # async fn run() -> rda::Result {
/// let config = Config::load()?;
/// Client::builder(config.token()?)
///     .config(config)
///     .run()
///     .await
/// # }
/// ```
///
#[cfg_attr(feature = "config-file", doc = "[`section`]: Self::section")]
#[cfg_attr(not(feature = "config-file"), doc = "[`section`]: crate#feature-flags")]
#[derive(Clone)]
pub struct Config {
    inner: Arc<Data>,
}

struct Data {
    loader: ConfigLoader,
    settings: Settings,
    token: Option<Token>,
    #[cfg(feature = "config-file")]
    file: Option<super::file::Document>,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("file", &self.file_path())
            .field("token", &self.inner.token)
            .field("settings", &self.inner.settings)
            .finish_non_exhaustive()
    }
}

impl Config {
    /// Reads `rda.toml` from the current directory (if it exists, and with
    /// the `config-file` feature), the process environment and the process
    /// arguments, and merges them. `RDA_CONFIG` or `--config` name another
    /// file, which must then exist.
    ///
    /// # Errors
    ///
    /// A [`ConfigError`] for an unknown `RDA_*` variable, an unknown
    /// top-level key or a syntax error in the file, an invalid value (a
    /// dev guild that is not an ID, an unknown log format, a malformed
    /// shard range), an RDA argument without a value, `--token` on the
    /// command line, a file that is named but cannot be read, a token file
    /// that cannot be read or an invalid token, and a file present without
    /// the `config-file` feature.
    pub fn load() -> Result<Self, ConfigError> {
        ConfigLoader::default().load()
    }

    /// A loader, to choose the file or to replace the environment and
    /// arguments (for tests); see [`ConfigLoader`].
    pub fn loader() -> ConfigLoader {
        ConfigLoader::default()
    }

    /// Reads all layers again, from the same sources as this
    /// configuration. The client calls it on
    /// [`Reload`](crate::event::Reload).
    ///
    /// # Errors
    ///
    /// As for [`Config::load`].
    pub fn reload(&self) -> Result<Self, ConfigError> {
        self.inner.loader.load()
    }

    /// The bot token, from `--token-file`, `RDA_TOKEN`, `RDA_TOKEN_FILE`,
    /// `DISCORD_TOKEN` or `token_file` in `rda.toml`, the first one set in
    /// that order. A token file was read when the configuration loaded.
    ///
    /// # Errors
    ///
    /// A [`ConfigError`] when no token is configured; its message lists
    /// where to put one.
    pub fn token(&self) -> Result<Token, ConfigError> {
        self.inner.token.clone().ok_or_else(|| {
            ConfigError::new(
                None,
                None,
                "no bot token found: set RDA_TOKEN (or RDA_TOKEN_FILE or DISCORD_TOKEN), \
                 `token_file` in rda.toml or --token-file, using the token from the Bot page \
                 of the Discord Developer Portal"
                    .to_owned(),
            )
        })
    }

    /// The guild commands are synced to in debug builds; see
    /// [`ClientBuilder::dev_guild`](crate::client::ClientBuilder::dev_guild).
    pub fn dev_guild(&self) -> Option<GuildId> {
        self.inner.settings.dev_guild
    }

    /// The shards to run.
    pub fn shards(&self) -> Option<ShardRange> {
        self.inner.settings.shards
    }

    /// The log filter, in `RUST_LOG` syntax such as `info,rda=debug`;
    /// used by `Telemetry::from_config` (feature `telemetry`).
    pub fn log_filter(&self) -> Option<&str> {
        self.inner.settings.log_filter.as_deref()
    }

    /// The log format: `text`, `pretty` or `json` (always lowercase);
    /// used by `Telemetry::from_config` (feature `telemetry`).
    pub fn log_format(&self) -> Option<&str> {
        self.inner.settings.log_format
    }

    /// The run mode, `live` or `dry-run`, if set: whether the bot sends
    /// changing REST calls (see
    /// [`ClientBuilder::dry_run`](crate::client::ClientBuilder::dry_run)).
    /// `None` when no layer sets it; the client then runs live unless
    /// its code asks for a dry run.
    pub fn mode(&self) -> Option<Mode> {
        self.inner.settings.mode
    }

    /// The configuration file that was read, if any.
    pub fn file_path(&self) -> Option<&Path> {
        #[cfg(feature = "config-file")]
        return self.inner.file.as_ref().map(super::file::Document::path);
        #[cfg(not(feature = "config-file"))]
        None
    }

    /// RDA's own settings, to compare across a reload.
    pub(super) fn settings(&self) -> &Settings {
        &self.inner.settings
    }

    /// The token as loaded, to compare across a reload.
    pub(super) fn raw_token(&self) -> Option<&Token> {
        self.inner.token.as_ref()
    }

    /// This configuration with `settings` and `token` instead of its own:
    /// what a running client keeps across a reload.
    pub(super) fn with_fixed(&self, settings: Settings, token: Option<Token>) -> Self {
        Self {
            inner: Arc::new(Data {
                loader: self.inner.loader.clone(),
                settings,
                token,
                #[cfg(feature = "config-file")]
                file: self.inner.file.clone(),
            }),
        }
    }

    /// The parsed file, for sections.
    #[cfg(feature = "config-file")]
    pub(super) fn document(&self) -> Option<&super::file::Document> {
        self.inner.file.as_ref()
    }
}

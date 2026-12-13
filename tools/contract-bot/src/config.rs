//! Configuration: secrets and IDs from the environment, the mode and paths
//! from the command line.

use std::path::PathBuf;
use std::time::Duration;

use rda_model::id::{ChannelId, GuildId};
use rda_model::secret::Token;

/// The bot token of the contract bot's own application.
pub const TOKEN_VAR: &str = "RDA_CONTRACT_TOKEN";
/// The test guild's ID.
pub const GUILD_VAR: &str = "RDA_CONTRACT_GUILD";
/// The ID of a text channel in the test guild the bot may write to.
pub const CHANNEL_VAR: &str = "RDA_CONTRACT_CHANNEL";

/// The default time between canary walks.
pub const DEFAULT_INTERVAL: Duration = Duration::from_secs(15 * 60);

/// The usage text printed for `--help` and after a usage error.
pub const USAGE: &str = "\
usage: contract-bot <run-once | canary> --out <dir> [options]

modes:
  run-once            walk the checks once, write the report, exit
  canary              stay connected and walk the checks every interval

options:
  --out <dir>         directory for report.json and report.md (required)
  --interval <min>    minutes between canary walks (default 15)
  --duration <min>    stop the canary after this many minutes (default: run
                      until Ctrl-C)

environment:
  RDA_CONTRACT_TOKEN    bot token of a separate test application
  RDA_CONTRACT_GUILD    ID of the test guild
  RDA_CONTRACT_CHANNEL  ID of a text channel in the test guild

The process exits with 0 when every check passed and nothing drifted, 1 on a
failure or drift, and 2 on a usage or configuration error.";

/// How the bot runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// One walk, then exit.
    RunOnce,
    /// Walks every `interval`, for `duration` or until stopped.
    Canary {
        /// Time between walks.
        interval: Duration,
        /// When to stop; `None` runs until Ctrl-C.
        duration: Option<Duration>,
    },
}

impl Mode {
    /// The mode's name as written on the command line.
    pub fn name(&self) -> &'static str {
        match self {
            Self::RunOnce => "run-once",
            Self::Canary { .. } => "canary",
        }
    }
}

/// The parsed command line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Args {
    /// The mode.
    pub mode: Mode,
    /// Where the report goes.
    pub out: PathBuf,
}

/// What the command line asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Print the usage text.
    Help,
    /// Run.
    Run(Args),
}

/// Parses the arguments after the program name.
///
/// # Errors
///
/// A message naming the problem when an argument is unknown, missing or
/// malformed.
pub fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut args = args.into_iter();
    let mut mode = None;
    let mut out = None;
    let mut interval = None;
    let mut duration = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" | "help" => return Ok(Command::Help),
            "run-once" | "canary" if mode.is_none() => mode = Some(arg),
            "--out" => out = Some(PathBuf::from(value(&mut args, "--out")?)),
            "--interval" => interval = Some(minutes(&value(&mut args, "--interval")?)?),
            "--duration" => duration = Some(minutes(&value(&mut args, "--duration")?)?),
            other => return Err(format!("unexpected argument `{other}`")),
        }
    }
    let out = out.ok_or("`--out <dir>` is required")?;
    let mode = match mode.as_deref() {
        Some("run-once") => {
            if interval.is_some() || duration.is_some() {
                return Err("`--interval` and `--duration` apply to `canary` only".to_owned());
            }
            Mode::RunOnce
        }
        Some(_) => Mode::Canary {
            interval: interval.unwrap_or(DEFAULT_INTERVAL),
            duration,
        },
        None => return Err("choose a mode: `run-once` or `canary`".to_owned()),
    };
    Ok(Command::Run(Args { mode, out }))
}

fn value(args: &mut impl Iterator<Item = String>, flag: &str) -> Result<String, String> {
    args.next()
        .filter(|value| !value.starts_with("--"))
        .ok_or_else(|| format!("`{flag}` needs a value"))
}

fn minutes(text: &str) -> Result<Duration, String> {
    match text.parse::<u64>() {
        Ok(minutes) if minutes > 0 => Ok(Duration::from_secs(minutes * 60)),
        _ => Err(format!("`{text}` is not a positive number of minutes")),
    }
}

/// The test setup from the environment.
pub struct Setup {
    /// The bot token.
    pub token: Token,
    /// The test guild.
    pub guild: GuildId,
    /// The test channel, in the test guild.
    pub channel: ChannelId,
}

impl std::fmt::Debug for Setup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The token's own Debug is redacted too; this keeps it out entirely.
        f.debug_struct("Setup")
            .field("guild", &self.guild)
            .field("channel", &self.channel)
            .finish_non_exhaustive()
    }
}

impl Setup {
    /// Reads the setup with `lookup` (the process environment in the
    /// binary).
    ///
    /// # Errors
    ///
    /// A message naming every variable that is missing or invalid. The
    /// token's value is never part of it.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let mut problems = Vec::new();
        let token = match lookup(TOKEN_VAR).filter(|value| !value.trim().is_empty()) {
            None => {
                problems.push(format!("{TOKEN_VAR} is not set"));
                None
            }
            Some(value) => match Token::new(value) {
                Ok(token) => Some(token),
                Err(_) => {
                    problems.push(format!("{TOKEN_VAR} does not look like a bot token"));
                    None
                }
            },
        };
        let guild = id(&lookup, GUILD_VAR, &mut problems).and_then(GuildId::new);
        let channel = id(&lookup, CHANNEL_VAR, &mut problems).and_then(ChannelId::new);
        match (token, guild, channel) {
            (Some(token), Some(guild), Some(channel)) if problems.is_empty() => Ok(Self {
                token,
                guild,
                channel,
            }),
            _ => Err(format!(
                "the contract bot needs its test setup: {}. It refuses to run without a \
                 separate test application and guild; see tools/contract-bot/README.md.",
                problems.join("; ")
            )),
        }
    }
}

fn id(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &str,
    problems: &mut Vec<String>,
) -> Option<u64> {
    match lookup(name) {
        None => {
            problems.push(format!("{name} is not set"));
            None
        }
        Some(value) => match value.trim().parse::<u64>() {
            Ok(id) if id > 0 => Some(id),
            _ => {
                problems.push(format!("{name} is not a Discord ID"));
                None
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Result<Command, String> {
        parse_args(text.split_whitespace().map(str::to_owned))
    }

    #[test]
    fn modes_parse() {
        assert_eq!(
            args("run-once --out reports").unwrap(),
            Command::Run(Args {
                mode: Mode::RunOnce,
                out: PathBuf::from("reports"),
            })
        );
        assert_eq!(
            args("canary --out r --interval 5 --duration 1440").unwrap(),
            Command::Run(Args {
                mode: Mode::Canary {
                    interval: Duration::from_secs(300),
                    duration: Some(Duration::from_secs(86_400)),
                },
                out: PathBuf::from("r"),
            })
        );
        assert_eq!(args("--help").unwrap(), Command::Help);
    }

    #[test]
    fn bad_arguments_are_explained() {
        assert!(args("run-once").unwrap_err().contains("--out"));
        assert!(args("--out r").unwrap_err().contains("mode"));
        assert!(args("canary --out r --interval 0").is_err());
        assert!(args("run-once --out r --interval 5").is_err());
        assert!(args("canary --out").is_err());
        assert!(args("dance --out r").is_err());
    }

    #[test]
    fn the_setup_needs_every_variable() {
        let error = Setup::from_lookup(|_| None).unwrap_err();
        for name in [TOKEN_VAR, GUILD_VAR, CHANNEL_VAR] {
            assert!(error.contains(name), "{error}");
        }
    }

    #[test]
    fn the_token_never_appears_in_errors_or_debug() {
        let secret = "MTIz.secret-part.xyz";
        let lookup = |name: &str| match name {
            TOKEN_VAR => Some(secret.to_owned()),
            GUILD_VAR => Some("123".to_owned()),
            _ => Some("not a number".to_owned()),
        };
        let error = Setup::from_lookup(lookup).unwrap_err();
        assert!(error.contains(CHANNEL_VAR) && !error.contains(secret));

        let lookup = |name: &str| match name {
            TOKEN_VAR => Some(secret.to_owned()),
            _ => Some("123".to_owned()),
        };
        let setup = Setup::from_lookup(lookup).unwrap();
        assert!(!format!("{setup:?}").contains(secret));
        assert_eq!(setup.guild.get(), 123);
    }

    #[test]
    fn an_invalid_token_is_reported_without_its_value() {
        let lookup = |name: &str| match name {
            TOKEN_VAR => Some("has whitespace inside".to_owned()),
            _ => Some("1".to_owned()),
        };
        let error = Setup::from_lookup(lookup).unwrap_err();
        assert!(error.contains("does not look like a bot token"));
        assert!(!error.contains("whitespace inside"));
    }
}

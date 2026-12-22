//! The settings the commands share: the bot token, the development guild
//! and the application ID, from the environment or a `.env` file.
//!
//! The variables are the bot's own (`RDA_TOKEN`, `RDA_TOKEN_FILE` or
//! `DISCORD_TOKEN`, then `RDA_DEV_GUILD`), so the tool and the bot always
//! agree. A `.env` file in the project folder fills in what the
//! environment does not set: a variable set in the environment wins, as
//! with the usual dotenv tools; without a `.env`, `.dev.vars` is read, the
//! same kind of file in Cloudflare Workers projects. `rda dev` also hands the file's variables
//! to the bot it starts.

use std::path::Path;

use rda_model::id::{ApplicationId, GuildId};
use rda_model::secret::{TOKEN_VARIABLES, Token};

/// The variable holding the development guild, as the bot reads it.
pub(crate) const DEV_GUILD: &str = "RDA_DEV_GUILD";

/// The variable holding the application ID, which saves asking Discord
/// for it (and lets `rda invite` work without a token).
pub(crate) const APPLICATION_ID: &str = "RDA_APPLICATION_ID";

/// Looks a variable up in the process environment (or a test's map).
type Lookup = Box<dyn Fn(&str) -> Option<String>>;

/// The environment, with the variables of a `.env` file underneath.
pub(crate) struct Settings {
    /// The variables of the `.env` file, in file order.
    file: Vec<(String, String)>,
    /// Looks a variable up in the process environment.
    process: Lookup,
}

impl Settings {
    /// The process environment over the `.env` file in `dir`, or over
    /// `.dev.vars`, where a Cloudflare Workers project keeps its token for
    /// `wrangler dev`, if there is no `.env`.
    ///
    /// # Errors
    ///
    /// A message when the file exists but cannot be read or has a line
    /// that is not `NAME=value`.
    pub(crate) fn load(dir: &Path) -> Result<Self, String> {
        let mut path = dir.join(".env");
        if !path.exists() {
            path = dir.join(".dev.vars");
        }
        let file = match std::fs::read_to_string(&path) {
            Ok(text) => {
                parse_dotenv(&text).map_err(|error| format!("{}: {error}", path.display()))?
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        Ok(Self::new(file, |name| std::env::var(name).ok()))
    }

    /// Settings from given `.env` variables and environment lookup.
    pub(crate) fn new(
        file: Vec<(String, String)>,
        process: impl Fn(&str) -> Option<String> + 'static,
    ) -> Self {
        Self {
            file,
            process: Box::new(process),
        }
    }

    /// The variables of the `.env` file, to pass on to the bot.
    pub(crate) fn file_vars(&self) -> &[(String, String)] {
        &self.file
    }

    /// The value of `name`: the environment's, else the `.env` file's.
    /// Empty values count as unset.
    pub(crate) fn get(&self, name: &str) -> Option<String> {
        (self.process)(name)
            .or_else(|| {
                self.file
                    .iter()
                    .rev()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.clone())
            })
            .filter(|value| !value.trim().is_empty())
    }

    /// The bot token, read like the bot's `Token::from_env`: `RDA_TOKEN`,
    /// the file named by `RDA_TOKEN_FILE`, then `DISCORD_TOKEN`.
    ///
    /// # Errors
    ///
    /// A message when none is set, the file cannot be read or the token is
    /// malformed. It names the variable, never the value.
    pub(crate) fn token(&self) -> Result<Token, String> {
        for name in TOKEN_VARIABLES {
            let Some(value) = self.get(name) else {
                continue;
            };
            let text = if name.ends_with("_FILE") {
                std::fs::read_to_string(value.trim()).map_err(|error| {
                    format!("cannot read the token file named by {name}: {error}")
                })?
            } else {
                value
            };
            return Token::new(text).map_err(|error| format!("{name}: {error}"));
        }
        Err(format!(
            "no bot token found: set {} in the environment or in a .env file (.dev.vars in \
             a Workers project)",
            TOKEN_VARIABLES.join(" or ")
        ))
    }

    /// The development guild from `RDA_DEV_GUILD`, if set.
    ///
    /// # Errors
    ///
    /// A message when the value is not a guild ID.
    pub(crate) fn dev_guild(&self) -> Result<Option<GuildId>, String> {
        self.get(DEV_GUILD)
            .map(|value| parse_id(DEV_GUILD, &value).map(GuildId::new))
            .transpose()
            .map(Option::flatten)
    }

    /// The application ID from `RDA_APPLICATION_ID`, if set.
    ///
    /// # Errors
    ///
    /// A message when the value is not an ID.
    pub(crate) fn application_id(&self) -> Result<Option<ApplicationId>, String> {
        self.get(APPLICATION_ID)
            .map(|value| parse_id(APPLICATION_ID, &value).map(ApplicationId::new))
            .transpose()
            .map(Option::flatten)
    }
}

/// Parses a non-zero snowflake given by `source` (a variable or option).
///
/// # Errors
///
/// A message naming `source` when `value` is not a positive number.
pub(crate) fn parse_id(source: &str, value: &str) -> Result<u64, String> {
    match value.trim().parse::<u64>() {
        Ok(id) if id > 0 => Ok(id),
        _ => Err(format!(
            "{source}: `{}` is not a Discord ID (a number such as 81384788765712384; \
             copy it with Developer Mode on)",
            value.trim()
        )),
    }
}

/// Parses the text of a `.env` file: `NAME=value` lines, with blank lines
/// and `#` comments ignored, an optional `export ` prefix, and values
/// optionally in single quotes (taken as they are) or double quotes
/// (with `\n`, `\"` and `\\` escapes). Unquoted values end at ` #`.
///
/// # Errors
///
/// A message with the line number of a line that is not an assignment or
/// has an unterminated quote.
pub(crate) fn parse_dotenv(text: &str) -> Result<Vec<(String, String)>, String> {
    let mut vars = Vec::new();
    // Some Windows editors start a UTF-8 file with a byte order mark.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let Some((name, value)) = line.split_once('=') else {
            return Err(format!("line {number}: expected NAME=value"));
        };
        let name = name.trim();
        let valid_name = !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid_name {
            return Err(format!("line {number}: `{name}` is not a variable name"));
        }
        let spaced = value.starts_with(char::is_whitespace);
        let value = value.trim();
        let value = if let Some(rest) = value.strip_prefix('\'') {
            quoted(rest, '\'', number)?.to_owned()
        } else if let Some(rest) = value.strip_prefix('"') {
            unescape(quoted(rest, '"', number)?)
        } else if spaced && value.starts_with('#') {
            // `NAME= # note`: an empty value with a comment.
            String::new()
        } else {
            match value.find(" #") {
                Some(comment) => value[..comment].trim_end().to_owned(),
                None => value.to_owned(),
            }
        };
        vars.push((name.to_owned(), value));
    }
    Ok(vars)
}

/// The part of `rest` before the closing `quote`, which only a comment may
/// follow. In double quotes a backslash escapes the next character.
fn quoted(rest: &str, quote: char, number: usize) -> Result<&str, String> {
    let mut escaped = false;
    let end = rest
        .char_indices()
        .find(|&(_, c)| {
            let closes = c == quote && !escaped;
            escaped = quote == '"' && c == '\\' && !escaped;
            closes
        })
        .map(|(at, _)| at)
        .ok_or_else(|| format!("line {number}: missing the closing {quote}"))?;
    let after = rest[end + quote.len_utf8()..].trim_start();
    if !after.is_empty() && !after.starts_with('#') {
        return Err(format!(
            "line {number}: unexpected text after the closing {quote}"
        ));
    }
    Ok(&rest[..end])
}

/// Resolves the escapes of a double-quoted value.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(file: &[(&str, &str)], process: &'static [(&str, &str)]) -> Settings {
        let file = file
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        Settings::new(file, move |name| {
            process
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn dotenv_comments_and_byte_order_marks() {
        let text = "\u{feff}A=\"x y\" # note\nB= # note\nC='it' # note\nD=#5865f2\nE=\"a\\\"b\"";
        let vars = parse_dotenv(text).unwrap();
        let vars: Vec<(&str, &str)> = vars
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            vars,
            [
                ("A", "x y"),
                ("B", ""),
                ("C", "it"),
                ("D", "#5865f2"),
                ("E", "a\"b"),
            ]
        );
        assert_eq!(
            parse_dotenv("A=\"x\" y").unwrap_err(),
            "line 1: unexpected text after the closing \""
        );
    }

    #[test]
    fn dotenv_lines() {
        let text = "\
# The token
DISCORD_TOKEN=abc.def
export RDA_DEV_GUILD = 81384788765712384  # the test server

EMPTY=
SINGLE='a # b \\n'
DOUBLE=\"line\\nnext \\\"quoted\\\"\"
";
        let vars = parse_dotenv(text).unwrap();
        let pairs: Vec<(&str, &str)> = vars
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("DISCORD_TOKEN", "abc.def"),
                ("RDA_DEV_GUILD", "81384788765712384"),
                ("EMPTY", ""),
                ("SINGLE", "a # b \\n"),
                ("DOUBLE", "line\nnext \"quoted\""),
            ]
        );
        assert_eq!(
            parse_dotenv("A=1\nnot an assignment\n").unwrap_err(),
            "line 2: expected NAME=value"
        );
        assert_eq!(
            parse_dotenv("1A=x").unwrap_err(),
            "line 1: `1A` is not a variable name"
        );
        assert_eq!(
            parse_dotenv("A='open").unwrap_err(),
            "line 1: missing the closing '"
        );
        assert_eq!(
            parse_dotenv("A=\"open\\\"").unwrap_err(),
            "line 1: missing the closing \""
        );
    }

    #[test]
    fn the_environment_wins_over_the_file() {
        let settings = settings(
            &[("RDA_DEV_GUILD", "5"), ("DISCORD_TOKEN", "file.token")],
            &[("RDA_DEV_GUILD", "7")],
        );
        assert_eq!(settings.dev_guild().unwrap(), GuildId::new(7));
        assert_eq!(settings.token().unwrap().expose_secret(), "file.token");
        assert_eq!(settings.file_vars().len(), 2);
    }

    #[test]
    fn tokens_follow_the_bots_order_and_errors_hide_values() {
        let layered = settings(
            &[("DISCORD_TOKEN", "second.token")],
            &[("RDA_TOKEN", "first.token")],
        );
        assert_eq!(layered.token().unwrap().expose_secret(), "first.token");

        let missing = settings(&[("DISCORD_TOKEN", "  ")], &[])
            .token()
            .unwrap_err();
        assert!(
            missing.contains("RDA_TOKEN or RDA_TOKEN_FILE or DISCORD_TOKEN"),
            "{missing}"
        );
        let invalid = settings(&[("DISCORD_TOKEN", "se cret")], &[])
            .token()
            .unwrap_err();
        assert!(invalid.starts_with("DISCORD_TOKEN: ") && !invalid.contains("se cret"));
        let file = settings(&[("RDA_TOKEN_FILE", "no/such/file")], &[])
            .token()
            .unwrap_err();
        assert!(file.starts_with("cannot read the token file named by RDA_TOKEN_FILE"));
    }

    #[test]
    fn a_workers_project_keeps_its_variables_in_dev_vars() {
        let dir = std::env::temp_dir().join(format!("rda-dev-vars-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".dev.vars"), "NAME=worker\n").unwrap();
        let worker = Settings::load(&dir).unwrap();
        std::fs::write(dir.join(".env"), "NAME=bot\n").unwrap();
        let bot = Settings::load(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            worker.file_vars(),
            [("NAME".to_owned(), "worker".to_owned())]
        );
        assert_eq!(bot.file_vars(), [("NAME".to_owned(), "bot".to_owned())]);
    }

    #[test]
    fn ids_are_checked() {
        let error = settings(&[("RDA_DEV_GUILD", "my-server")], &[])
            .dev_guild()
            .unwrap_err();
        assert!(error.starts_with("RDA_DEV_GUILD: `my-server` is not a Discord ID"));
        assert!(
            settings(&[("RDA_DEV_GUILD", "0")], &[])
                .dev_guild()
                .is_err()
        );
        assert_eq!(
            settings(&[("RDA_APPLICATION_ID", "42")], &[])
                .application_id()
                .unwrap(),
            ApplicationId::new(42)
        );
        assert_eq!(settings(&[], &[]).application_id().unwrap(), None);
    }
}

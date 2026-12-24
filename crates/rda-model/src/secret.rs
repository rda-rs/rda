//! Secrets: values that must never appear in logs, such as the bot token.
//!
//! A leaked bot token gives full control of the bot. These types make the common
//! leak paths impossible or explicit:
//!
//! - `Debug` prints `***` instead of the value, so a secret inside a logged struct
//!   or an error message stays hidden.
//! - There is no `Display` and no `Serialize`; reading the value requires an
//!   explicit, greppable call to `expose_secret`.
//! - Equality is checked in constant time, so comparing a received secret with the
//!   expected one does not reveal how many leading bytes matched.
//! - The memory is overwritten with zeros when the value is dropped. This is best
//!   effort: copies made elsewhere, for example in TLS buffers, are out of reach.

use std::fmt;

use subtle::ConstantTimeEq;
use zeroize::Zeroize;

/// A secret value with a redacted `Debug`, constant-time equality and zeroing on
/// drop. See the [module documentation](self) for the guarantees.
///
/// # Examples
///
/// ```
/// use rda_model::secret::Secret;
///
/// let secret = Secret::new(String::from("hunter2"));
/// assert_eq!(format!("{secret:?}"), "Secret(***)");
/// assert_eq!(secret.expose_secret(), "hunter2");
/// ```
pub struct Secret<T: Zeroize>(T);

impl<T: Zeroize> Secret<T> {
    /// Wraps a value.
    pub const fn new(value: T) -> Self {
        Self(value)
    }

    /// Gives access to the value. Use it only where the secret is actually needed
    /// (building an authorization header, verifying a signature), never for logging.
    pub const fn expose_secret(&self) -> &T {
        &self.0
    }
}

impl Secret<String> {
    /// Reads a secret of your own, such as the address of a database or the
    /// key of another service: from the environment variable `name`, or
    /// from the file that the variable `{name}_FILE` names, which is how
    /// Docker and Kubernetes hand secrets to a program. Spaces and line
    /// breaks around the value are removed.
    ///
    /// The bot's own token has [`Token::from_env`].
    ///
    /// # Errors
    ///
    /// A [`SecretFromEnvError`] when neither or both of the two are set, or
    /// the file cannot be read or is empty. Its message says what to set
    /// and never contains the value.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda_model::secret::Secret;
    ///
    /// # fn main() -> Result<(), Box<dyn std::error::Error>> {
    /// // `DATABASE_URL`, or the file named by `DATABASE_URL_FILE`.
    /// let url = Secret::from_env("DATABASE_URL")?;
    /// connect(url.expose_secret());
    /// # Ok(()) }
    /// # fn connect(_: &str) {}
    /// ```
    pub fn from_env(name: &str) -> Result<Self, SecretFromEnvError> {
        Self::optional_from_env(name)?.ok_or_else(|| SecretFromEnvError::new(name, "is not set"))
    }

    /// Like [`from_env`](Self::from_env), but `None` when neither variable
    /// is set: for a feature that is off without its key.
    ///
    /// # Errors
    ///
    /// As for [`from_env`](Self::from_env), except for the missing value.
    pub fn optional_from_env(name: &str) -> Result<Option<Self>, SecretFromEnvError> {
        Self::from_lookup(name, |name| std::env::var(name).ok())
    }

    fn from_lookup(
        name: &str,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, SecretFromEnvError> {
        // Wrapped at once, so every copy is wiped.
        let read = |name: &str| {
            let value = Secret::new(lookup(name)?);
            let text = value.0.trim();
            (!text.is_empty()).then(|| Self::new(text.to_owned()))
        };
        let file = read(&format!("{name}_FILE"));
        match (read(name), file) {
            (Some(_), Some(_)) => Err(SecretFromEnvError::new(name, "is set twice")),
            (None, None) => Ok(None),
            (Some(value), None) => Ok(Some(value)),
            (None, Some(path)) => {
                let text = std::fs::read_to_string(&path.0)
                    .map(Secret::new)
                    .map_err(|error| {
                        let problem = format!("cannot be read from the file {}: {error}", path.0);
                        SecretFromEnvError::new(name, problem)
                    })?;
                let text = text.0.trim();
                if text.is_empty() {
                    let problem = format!("is empty in the file {}", path.0);
                    return Err(SecretFromEnvError::new(name, problem));
                }
                Ok(Some(Self::new(text.to_owned())))
            }
        }
    }
}

/// The error returned by [`Secret::from_env`]. Its text names the variable
/// and never contains the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretFromEnvError {
    name: String,
    problem: String,
}

impl SecretFromEnvError {
    fn new(name: &str, problem: impl Into<String>) -> Self {
        Self {
            name: name.to_owned(),
            problem: problem.into(),
        }
    }
}

impl fmt::Display for SecretFromEnvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, problem } = self;
        write!(
            f,
            "{name} {problem}; set either {name}, or {name}_FILE to the path of a file that \
             holds the value"
        )
    }
}

impl std::error::Error for SecretFromEnvError {}

impl<T: Zeroize> Drop for Secret<T> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl<T: Zeroize + Clone> Clone for Secret<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T: Zeroize> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// Compares in constant time for values of equal length; the length itself is not
/// hidden.
impl<T: Zeroize + AsRef<[u8]>> PartialEq for Secret<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_ref().ct_eq(other.0.as_ref()).into()
    }
}

impl<T: Zeroize + AsRef<[u8]>> Eq for Secret<T> {}

/// Secrets can be read from Discord's payloads (an interaction token, for
/// example), but there is deliberately no `Serialize`.
impl<'de, T: Zeroize + serde_core::Deserialize<'de>> serde_core::Deserialize<'de> for Secret<T> {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self)
    }
}

/// A bot token, as shown on the Bot page of an application in the Discord
/// Developer Portal.
///
/// RDA only works with bot tokens (and, separately, OAuth2 bearer tokens);
/// user-account tokens are not supported.
///
/// `Token` is a [`Secret`]: `Debug` prints `Token(***)`, and the value is only
/// reachable through [`expose_secret`](Self::expose_secret).
///
/// # Examples
///
/// ```
/// use rda_model::secret::Token;
///
/// // Surrounding whitespace and a pasted `Bot ` prefix are removed.
/// let token = Token::new("  Bot MTIzNDU2.Gabcde.xyz \n").unwrap();
/// assert_eq!(token.expose_secret(), "MTIzNDU2.Gabcde.xyz");
/// assert_eq!(format!("{token:?}"), "Token(***)");
/// ```
#[derive(Clone, PartialEq, Eq)]
pub struct Token(Secret<String>);

impl Token {
    /// Validates and wraps a bot token.
    ///
    /// Leading and trailing whitespace is removed, as is a leading `Bot `
    /// (any letter case), which people often paste together with the token; RDA
    /// adds the prefix itself when it builds the authorization header. The input
    /// string is zeroed after use.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidToken`] when nothing is left after trimming, or when the
    /// token contains whitespace, control characters or non-ASCII characters
    /// (a sign that something other than the token was copied).
    pub fn new(token: impl Into<String>) -> Result<Self, InvalidToken> {
        let mut raw = token.into();
        let result = Self::validate(&raw).map(|token| Self(Secret::new(token.to_owned())));
        raw.zeroize();
        result
    }

    fn validate(raw: &str) -> Result<&str, InvalidToken> {
        // Strip the prefix before trimming the end, so that a lone "Bot " counts as
        // empty rather than as the token "Bot".
        let mut token = raw.trim_start();
        if let Some(prefix) = token.get(..4)
            && prefix.eq_ignore_ascii_case("bot ")
        {
            token = &token[4..];
        }
        let token = token.trim();
        if token.is_empty() {
            return Err(InvalidToken {
                reason: Reason::Empty,
            });
        }
        if !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(InvalidToken {
                reason: Reason::Characters,
            });
        }
        Ok(token)
    }

    /// The token text, without the `Bot ` prefix. Use it only to authenticate
    /// with Discord, never for logging.
    pub fn expose_secret(&self) -> &str {
        self.0.expose_secret()
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(***)")
    }
}

/// The error returned by [`Token::new`] for text that cannot be a bot token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvalidToken {
    reason: Reason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reason {
    Empty,
    Characters,
}

impl fmt::Display for InvalidToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The token itself is never part of the message.
        match self.reason {
            Reason::Empty => f.write_str(
                "the bot token is empty; copy it from the Bot page of your application \
                 in the Discord Developer Portal",
            ),
            Reason::Characters => f.write_str(
                "the bot token contains spaces or characters a token cannot have; check that \
                 only the token was copied from the Bot page of the Discord Developer Portal",
            ),
        }
    }
}

impl std::error::Error for InvalidToken {}

/// The variables [`Token::from_env`] reads, in order. A `_FILE` variable
/// names a file holding the token (for container secrets).
pub const TOKEN_VARIABLES: [&str; 3] = ["RDA_TOKEN", "RDA_TOKEN_FILE", "DISCORD_TOKEN"];

impl Token {
    /// Reads the token from the environment: `RDA_TOKEN`, then the file
    /// named by `RDA_TOKEN_FILE`, then `DISCORD_TOKEN`; the first one set
    /// wins. The value is trimmed and validated as in [`Token::new`].
    ///
    /// # Errors
    ///
    /// A [`TokenFromEnvError`] when none is set, the file cannot be read,
    /// or the value is not a valid token. Its message names the variable,
    /// never the value.
    pub fn from_env() -> Result<Self, TokenFromEnvError> {
        Self::from_lookup(
            &TOKEN_VARIABLES,
            |name| std::env::var(name).ok(),
            |path| std::fs::read_to_string(path),
        )
    }

    /// Reads the token from the environment variable `name` (or, if `name`
    /// ends in `_FILE`, from the file it names).
    ///
    /// # Errors
    ///
    /// As for [`from_env`](Self::from_env).
    pub fn from_env_var(name: &str) -> Result<Self, TokenFromEnvError> {
        Self::from_lookup(
            &[name],
            |name| std::env::var(name).ok(),
            |path| std::fs::read_to_string(path),
        )
    }

    fn from_lookup(
        names: &[&str],
        lookup: impl Fn(&str) -> Option<String>,
        read: impl Fn(&str) -> std::io::Result<String>,
    ) -> Result<Self, TokenFromEnvError> {
        for name in names {
            let Some(value) = lookup(name).filter(|value| !value.trim().is_empty()) else {
                continue;
            };
            let variable = (*name).to_owned();
            let text = if name.ends_with("_FILE") {
                // The variable holds a path, not the token.
                read(value.trim()).map_err(|error| TokenFromEnvError {
                    problem: Problem::File(variable.clone(), error.to_string()),
                })?
            } else {
                value
            };
            // Moved in, so `new` wipes the only copy of the token text.
            return Self::new(text).map_err(|error| TokenFromEnvError {
                problem: Problem::Invalid(variable, error),
            });
        }
        Err(TokenFromEnvError {
            problem: Problem::Missing(names.iter().map(|name| (*name).to_owned()).collect()),
        })
    }
}

/// The error returned by [`Token::from_env`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenFromEnvError {
    problem: Problem,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Problem {
    Missing(Vec<String>),
    File(String, String),
    Invalid(String, InvalidToken),
}

impl fmt::Display for TokenFromEnvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.problem {
            Problem::Missing(names) => write!(
                f,
                "no bot token found: set {} (for example in your shell or service \
                 configuration) to the token from the Bot page of the Discord Developer Portal",
                names.join(" or ")
            ),
            Problem::File(name, error) => {
                write!(f, "cannot read the token file named by {name}: {error}")
            }
            Problem::Invalid(name, error) => write!(f, "{name}: {error}"),
        }
    }
}

impl std::error::Error for TokenFromEnvError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_comes_from_its_variable_or_a_file() {
        let read = |variables: &[(&str, &str)]| {
            Secret::from_lookup("KEY", |name| {
                let found = variables.iter().find(|(variable, _)| *variable == name);
                found.map(|(_, value)| (*value).to_owned())
            })
        };
        assert_eq!(read(&[]).unwrap(), None);
        assert_eq!(read(&[("KEY", " ")]).unwrap(), None, "empty is not set");
        let secret = read(&[("KEY", " abc\n")]).unwrap().unwrap();
        assert_eq!(secret.expose_secret(), "abc");
        let twice = read(&[("KEY", "abc"), ("KEY_FILE", "x")]).unwrap_err();
        let twice = twice.to_string();
        assert!(
            twice.contains("KEY_FILE") && !twice.contains("abc"),
            "{twice}"
        );
        let missing = read(&[("KEY_FILE", "no/such/file")])
            .unwrap_err()
            .to_string();
        assert!(
            missing.starts_with("KEY cannot be read from the file no/such/file"),
            "{missing}"
        );
        // Any text file does; the value is all of it.
        let own = concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml");
        let file = read(&[("KEY_FILE", own)]).unwrap().unwrap();
        assert!(file.expose_secret().starts_with("[package]"));
    }

    #[test]
    fn accepts_and_normalizes() {
        assert_eq!(Token::new("abc.def").unwrap().expose_secret(), "abc.def");
        assert_eq!(Token::new("bOt   abc").unwrap().expose_secret(), "abc");
        assert_eq!(Token::new("\tabc\r\n").unwrap().expose_secret(), "abc");
        let lookup = |name: &str| match name {
            "RDA_TOKEN_FILE" => Some("/run/secrets/token".to_owned()),
            "DISCORD_TOKEN" => Some("ignored.token".to_owned()),
            _ => None,
        };
        let token =
            Token::from_lookup(&TOKEN_VARIABLES, lookup, |_| Ok("file.token\n".into())).unwrap();
        assert_eq!(
            token.expose_secret(),
            "file.token",
            "the first set variable wins"
        );
        let missing = Token::from_lookup(&TOKEN_VARIABLES, |_| None, |_| Ok(String::new()));
        assert!(
            missing
                .unwrap_err()
                .to_string()
                .contains("RDA_TOKEN or RDA_TOKEN_FILE")
        );
        let invalid = Token::from_lookup(
            &["RDA_TOKEN"],
            |_| Some("a b".into()),
            |_| Ok(String::new()),
        );
        let message = invalid.unwrap_err().to_string();
        assert!(
            message.starts_with("RDA_TOKEN: ") && !message.contains("a b"),
            "{message}"
        );
        // A token that merely starts with "Bot" but has no space keeps it.
        assert_eq!(Token::new("Botabc").unwrap().expose_secret(), "Botabc");
    }

    #[test]
    fn rejects_bad_tokens_without_echoing_them() {
        for input in ["", "   ", "Bot ", "abc def", "abc\u{0}", "abcé"] {
            let error = Token::new(input).unwrap_err();
            assert!(!error.to_string().contains("abc"), "{error}");
        }
        assert!(
            Token::new("Bot ")
                .unwrap_err()
                .to_string()
                .contains("empty")
        );
    }

    #[test]
    fn never_prints_the_value() {
        let token = Token::new("super-secret").unwrap();
        assert_eq!(format!("{token:?}"), "Token(***)");
        assert_eq!(format!("{:?}", Some(&token)), "Some(Token(***))");
        assert_eq!(format!("{:#?}", Secret::new(vec![1u8])), "Secret(***)");
    }

    #[test]
    fn equality_compares_contents() {
        assert_eq!(Token::new("a").unwrap(), Token::new("Bot a").unwrap());
        assert_ne!(Token::new("a").unwrap(), Token::new("b").unwrap());
        assert_ne!(
            Secret::new(String::from("a")),
            Secret::new(String::from("ab"))
        );
    }

    #[test]
    fn deserializes_but_cannot_serialize() {
        let secret: Secret<String> = serde_json::from_str("\"interaction-token\"").unwrap();
        assert_eq!(secret.expose_secret(), "interaction-token");
    }
}

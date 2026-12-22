//! The `rda.toml` layer: RDA's settings at the top level and the bot's
//! sections in tables.

use std::borrow::Cow;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rda_model::json::DeserializeOwned;
use toml::Spanned;
use toml::de::{DeTable, DeValue, ValueDeserializer};

use super::load::{Config, ConfigError, Key, Origin, Raw, closest, read_secret};

/// The suffix of keys whose value names a file holding the value.
const FILE_SUFFIX: &str = "_file";

/// A configuration file, kept as text: its sections are parsed when they
/// are read.
#[derive(Clone, Debug)]
pub(super) struct Document {
    path: PathBuf,
    text: Arc<str>,
}

impl Document {
    /// Parses `text`, read from `path`, and picks out RDA's settings.
    pub(super) fn parse(
        path: PathBuf,
        text: String,
    ) -> Result<(Self, Vec<(Key, Raw)>), ConfigError> {
        let document = Self {
            path,
            text: text.into(),
        };
        let root = document.root()?;
        let mut values = Vec::new();
        for (key, value) in root.get_ref() {
            let name: &str = key.get_ref();
            let origin = document.origin(key.span());
            let found = Key::ALL.into_iter().find(|known| known.name() == name);
            if found.is_none() && matches!(value.get_ref(), DeValue::Table(_) | DeValue::Array(_)) {
                // A section of the bot; read with `Config::section`.
                continue;
            }
            let Some(found) = found else {
                return Err(ConfigError::new(
                    Some(origin),
                    Some(name),
                    unknown_key_message(name),
                ));
            };
            let text = match value.get_ref() {
                DeValue::String(text) => text.to_string(),
                DeValue::Integer(number) if found == Key::DevGuild && number.radix() == 10 => {
                    number.as_str().replace('_', "")
                }
                other => {
                    return Err(ConfigError::new(
                        Some(document.origin(value.span())),
                        Some(name),
                        format!("expected a string, found {}", other.type_str()),
                    ));
                }
            };
            // A file named in the file is relative to it.
            let text = if found == Key::TokenFile {
                document.resolve(&text).to_string_lossy().into_owned()
            } else {
                text
            };
            values.push((
                found,
                Raw {
                    value: text,
                    origin: document.origin(value.span()),
                },
            ));
        }
        Ok((document, values))
    }

    /// The file's path.
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// The parsed top-level table.
    fn root(&self) -> Result<Spanned<DeTable<'_>>, ConfigError> {
        DeTable::parse(&self.text).map_err(|error| self.error(&error, None))
    }

    /// Where the byte range `span` starts, as an origin.
    fn origin(&self, span: Range<usize>) -> Origin {
        let before = &self.text[..span.start.min(self.text.len())];
        let line = before.matches('\n').count() + 1;
        let column = before
            .rsplit('\n')
            .next()
            .map_or(0, |line| line.chars().count())
            + 1;
        Origin::File(self.path.clone(), Some((line, column)))
    }

    /// A TOML error as a [`ConfigError`] about `key`.
    fn error(&self, error: &toml::de::Error, key: Option<&str>) -> ConfigError {
        let origin = match error.span() {
            Some(span) => self.origin(span),
            None => Origin::File(self.path.clone(), None),
        };
        ConfigError::new(Some(origin), key, error.message().trim().to_owned())
    }

    /// `path` from the file, relative to the file's directory.
    fn resolve(&self, path: &str) -> PathBuf {
        let path = Path::new(path.trim());
        match self.path.parent() {
            Some(directory) if path.is_relative() => directory.join(path),
            _ => path.to_owned(),
        }
    }

    /// Whether the file has a top-level table or array called `name`.
    fn has_section(&self, name: &str) -> bool {
        self.root().is_ok_and(|root| {
            root.get_ref().get(name).is_some_and(|value| {
                matches!(value.get_ref(), DeValue::Table(_) | DeValue::Array(_))
            })
        })
    }

    /// Deserializes the section `name`; a missing one is an empty table.
    fn section<T: DeserializeOwned>(&self, name: &str) -> Result<T, ConfigError> {
        let mut root = self.root()?.into_inner();
        let mut value = root
            .remove(name)
            .unwrap_or_else(|| Spanned::new(0..0, DeValue::Table(DeTable::new())));
        self.read_files(&mut value, name)?;
        T::deserialize(ValueDeserializer::from(value)).map_err(|error| {
            match error.span().filter(|span| !span.is_empty()) {
                Some(_) => self.error(&error, Some(name)),
                // No position: the section is missing.
                None => ConfigError::new(
                    Some(Origin::File(self.path.clone(), None)),
                    Some(name),
                    format!("in section [{name}]: {}", error.message().trim()),
                ),
            }
        })
    }

    /// Applies the `*_FILE` rule in `value`: each `key_file = "path"` in a
    /// table becomes `key` with the contents of the file, trimmed.
    fn read_files(&self, value: &mut Spanned<DeValue<'_>>, path: &str) -> Result<(), ConfigError> {
        let DeValue::Table(table) = value.get_mut() else {
            return Ok(());
        };
        let names: Vec<String> = table
            .iter()
            .map(|(key, _)| key.get_ref().to_string())
            .collect();
        for name in names {
            let full = format!("{path}.{name}");
            if let Some(target) = name
                .strip_suffix(FILE_SUFFIX)
                .filter(|target| !target.is_empty())
            {
                let Some((key, file)) = table.remove_entry(name.as_str()) else {
                    continue;
                };
                let origin = self.origin(file.span());
                let DeValue::String(file_path) = file.get_ref() else {
                    return Err(ConfigError::new(
                        Some(origin),
                        Some(&full),
                        "expected the path of a file holding the value".to_owned(),
                    ));
                };
                if table.contains_key(target) {
                    return Err(ConfigError::new(
                        Some(origin),
                        Some(&full),
                        format!("both `{target}` and `{name}` are set; keep one of them"),
                    ));
                }
                let secret = read_secret(&self.resolve(file_path), &origin, &full)?;
                table.insert(
                    Spanned::new(key.span(), Cow::Owned(target.to_owned())),
                    Spanned::new(file.span(), DeValue::String(Cow::Owned(secret))),
                );
            } else if let Some(inner) = table.get_mut(name.as_str()) {
                self.read_files(inner, &full)?;
            }
        }
        Ok(())
    }
}

/// The message for an unknown top-level key.
fn unknown_key_message(name: &str) -> String {
    let known: Vec<&str> = Key::ALL.iter().map(|key| key.name()).collect();
    let hint = match name {
        "token" => {
            return "a token in the file is easily leaked; set RDA_TOKEN or name a file \
                    holding it with `token_file`"
                .to_owned();
        }
        _ => match closest(name, &known) {
            Some(close) => format!("did you mean `{close}`? "),
            None => String::new(),
        },
    };
    format!(
        "unknown key; {hint}RDA's settings are {}; put the bot's own settings in a \
         table such as [{name}] and read it with `Config::section`",
        known.join(", ")
    )
}

impl Config {
    /// Reads the bot's own section `name` (a table such as `[music]` in
    /// `rda.toml`) as `T`.
    ///
    /// A section that is not in the file reads as an empty table, so a
    /// type whose fields all have `#[serde(default)]` gets its defaults.
    /// Unknown keys are ignored unless `T` uses
    /// `#[serde(deny_unknown_fields)]`.
    ///
    /// **Secrets** follow the `*_FILE` rule: a key `password_file =
    /// "/run/secrets/db"` is replaced by `password` with the trimmed
    /// contents of that file (a relative path is relative to `rda.toml`),
    /// in nested tables too, so the secret itself never sits in the file.
    /// Setting both `password` and `password_file` is an error. Read such
    /// values into [`Secret<String>`](rda_model::secret::Secret) to keep
    /// them out of logs.
    ///
    /// Sections come only from the file: environment variables and
    /// arguments set RDA's own settings.
    ///
    /// # Errors
    ///
    /// A [`ConfigError`] when the section does not fit `T` (with the line
    /// and column of the value, and the section as its
    /// [key](ConfigError::key)), a secret file cannot be read, or both a
    /// key and its `_file` form are set.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::config::Config;
    ///
    /// #[derive(serde::Deserialize)]
    /// struct Music {
    ///     #[serde(default)]
    ///     volume: u8,
    /// }
    ///
    /// let dir = std::env::temp_dir().join("rda-doc-config-section");
    /// std::fs::create_dir_all(&dir).unwrap();
    /// let path = dir.join("rda.toml");
    /// std::fs::write(&path, "[music]\nvolume = 80\n").unwrap();
    ///
    /// let config = Config::loader()
    ///     .file(&path)
    ///     .env([("PATH", "")])
    ///     .args(Vec::<String>::new())
    ///     .load()
    ///     .unwrap();
    /// let music: Music = config.section("music").unwrap();
    /// assert_eq!(music.volume, 80);
    /// ```
    pub fn section<T: DeserializeOwned>(&self, name: &str) -> Result<T, ConfigError> {
        match self.document() {
            Some(document) => document.section(name),
            None => T::deserialize(ValueDeserializer::from(Spanned::new(
                0..0,
                DeValue::Table(DeTable::new()),
            )))
            .map_err(|error| {
                ConfigError::new(
                    None,
                    Some(name),
                    format!(
                        "in section [{name}]: {}; no configuration file was read",
                        error.message().trim()
                    ),
                )
            }),
        }
    }

    /// Whether the file has a section (a table or array) called `name`.
    pub fn has_section(&self, name: &str) -> bool {
        self.document()
            .is_some_and(|document| document.has_section(name))
    }
}

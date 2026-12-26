//! The format of the log lines, which the configuration names and the
//! telemetry writes.

use std::fmt;
use std::str::FromStr;

/// How log lines are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum LogFormat {
    /// One readable line per event, with the span context and fields.
    #[default]
    Text,
    /// Several indented lines per event, easier to read while developing.
    Pretty,
    /// One JSON object per line, for log collectors.
    Json,
}

impl LogFormat {
    /// The format's name: `text`, `pretty` or `json`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Pretty => "pretty",
            Self::Json => "json",
        }
    }
}

impl fmt::Display for LogFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.pad(self.as_str())
    }
}

/// Reads the format's name in any case, with spaces around it.
impl FromStr for LogFormat {
    type Err = ParseLogFormatError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let name = text.trim();
        [Self::Text, Self::Pretty, Self::Json]
            .into_iter()
            .find(|format| name.eq_ignore_ascii_case(format.as_str()))
            .ok_or(ParseLogFormatError(()))
    }
}

/// A text is not the name of a [`LogFormat`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseLogFormatError(());

impl fmt::Display for ParseLogFormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a log format is `text`, `pretty` or `json`")
    }
}

impl std::error::Error for ParseLogFormatError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_read_back() {
        for format in [LogFormat::Text, LogFormat::Pretty, LogFormat::Json] {
            assert_eq!(format.to_string().parse(), Ok(format));
        }
        assert_eq!(" JSON ".parse(), Ok(LogFormat::Json));
        assert!("xml".parse::<LogFormat>().is_err());
        assert!("".parse::<LogFormat>().is_err());
    }
}

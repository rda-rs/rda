//! [`ArgError`], the error of every argument read.

use std::fmt;

/// The most characters of the offending input an [`ArgError`] keeps.
///
/// Longer input is cut and ends with `...`, so an error message built from a
/// 4000-byte argument stays short enough to send back to the user.
const MAX_INPUT_CHARS: usize = 64;

/// The error returned when the arguments of a text command cannot be read.
///
/// It says which argument failed ([`argument`](Self::argument)), why
/// ([`kind`](Self::kind)) and, where there is one, the text the user typed
/// ([`input`](Self::input)). Its [`Display`](fmt::Display) output is a
/// complete sentence meant for the person who typed the command, such as
/// ``argument 2: expected an integer, got `ten` ``.
///
/// The input is user text: send the message with mentions disabled (RDA's
/// default) and escape markdown if the reply is formatted.
///
/// # Examples
///
/// ```
/// use rda_model::utils::args::{ArgErrorKind, Args};
///
/// let mut args = Args::new("greet \"Ada Lovelace").unwrap();
/// args.string().unwrap();
/// let error = args.string().unwrap_err();
///
/// assert_eq!(error.argument(), Some(2));
/// assert!(matches!(error.kind(), ArgErrorKind::UnclosedQuote { open: '"', .. }));
/// assert!(error.to_string().starts_with("argument 2: the quote \" is never closed"));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgError {
    argument: Option<usize>,
    kind: ArgErrorKind,
    input: Option<String>,
}

impl ArgError {
    /// Creates an error for the argument numbered `argument` (counted from 1),
    /// or for the whole input when `argument` is `None`.
    ///
    /// `input` is the text that failed to parse, if any; it is shortened to
    /// 64 characters. Parsers normally get their errors from
    /// [`Args`](super::Args); this constructor is for code that validates
    /// arguments further after reading them.
    pub fn new(argument: Option<usize>, kind: ArgErrorKind, input: Option<&str>) -> Self {
        Self {
            argument,
            kind,
            input: input.map(shorten),
        }
    }

    /// The number of the argument that failed, counted from 1, or `None`
    /// when the whole input was refused ([`ArgErrorKind::InputTooLong`]).
    pub fn argument(&self) -> Option<usize> {
        self.argument
    }

    /// Why the argument could not be read.
    pub fn kind(&self) -> &ArgErrorKind {
        &self.kind
    }

    /// The text of the argument that failed (after quotes and escapes were
    /// removed), shortened to 64 characters, or `None` when there was no
    /// such text (a missing argument, an unclosed quote).
    pub fn input(&self) -> Option<&str> {
        self.input.as_deref()
    }
}

/// Keeps at most [`MAX_INPUT_CHARS`] characters of `input`.
fn shorten(input: &str) -> String {
    match input.char_indices().nth(MAX_INPUT_CHARS) {
        Some((end, _)) => format!("{}...", &input[..end]),
        None => input.to_owned(),
    }
}

impl fmt::Display for ArgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(argument) = self.argument {
            write!(f, "argument {argument}: ")?;
        }
        let input = self.input.as_deref().unwrap_or("");
        match &self.kind {
            ArgErrorKind::InputTooLong { len, max } => write!(
                f,
                "the command text is {len} bytes long, but at most {max} bytes are read; \
                 shorten it"
            ),
            ArgErrorKind::TooManyArguments { max } => write!(
                f,
                "too many arguments; at most {max} are read, so quote text that belongs together"
            ),
            ArgErrorKind::Missing { expected } => write!(f, "missing {expected}"),
            ArgErrorKind::Unexpected => write!(
                f,
                "unexpected extra text `{input}`; remove it, or quote text that contains spaces"
            ),
            ArgErrorKind::UnclosedQuote { open } => write!(
                f,
                "the quote {open} is never closed; add the closing quote, \
                 or put a backslash before it to use it as text"
            ),
            ArgErrorKind::Invalid { expected } => write!(f, "expected {expected}, got `{input}`"),
            ArgErrorKind::OutOfRange { expected } => {
                write!(f, "`{input}` is out of range for {expected}")
            }
        }
    }
}

impl std::error::Error for ArgError {}

/// Why an argument could not be read; see [`ArgError::kind`].
///
/// The `expected` texts are short English noun phrases such as
/// `"an integer"` or `"a user mention or ID"`, written to complete the
/// sentence "expected ...". A framework that translates its messages can
/// match on the variant instead of using the [`ArgError`] display text.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ArgErrorKind {
    /// The whole input is longer than [`MAX_INPUT_LEN`](super::MAX_INPUT_LEN)
    /// bytes; nothing was read.
    #[non_exhaustive]
    InputTooLong {
        /// The length of the input, in bytes.
        len: usize,
        /// The limit, in bytes.
        max: usize,
    },
    /// More than [`MAX_ARGUMENTS`](super::MAX_ARGUMENTS) arguments were read
    /// from one input.
    #[non_exhaustive]
    TooManyArguments {
        /// The limit.
        max: usize,
    },
    /// The input ended before this argument.
    #[non_exhaustive]
    Missing {
        /// What the argument should have been.
        expected: &'static str,
    },
    /// Text is left over after the last argument the command takes.
    Unexpected,
    /// A quoted argument has no closing quote.
    #[non_exhaustive]
    UnclosedQuote {
        /// The opening quote character.
        open: char,
    },
    /// The argument is not of the expected form.
    #[non_exhaustive]
    Invalid {
        /// What the argument should have been.
        expected: &'static str,
    },
    /// The argument has the expected form, but its value does not fit the
    /// type (such as `300` for a `u8`).
    #[non_exhaustive]
    OutOfRange {
        /// What the argument should have been.
        expected: &'static str,
    },
}

impl ArgErrorKind {
    /// The argument is not `expected`, such as `"an integer"`: what a
    /// [`FromArg`](super::FromArg) of your own returns for text it cannot
    /// read.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::utils::args::ArgErrorKind;
    ///
    /// fn read_yes_or_no(text: &str) -> Result<bool, ArgErrorKind> {
    ///     match text {
    ///         "yes" => Ok(true),
    ///         "no" => Ok(false),
    ///         _ => Err(ArgErrorKind::invalid("`yes` or `no`")),
    ///     }
    /// }
    /// assert!(read_yes_or_no("maybe").is_err());
    /// ```
    pub const fn invalid(expected: &'static str) -> Self {
        Self::Invalid { expected }
    }

    /// The argument has the form of `expected`, but its value is too small
    /// or too large.
    pub const fn out_of_range(expected: &'static str) -> Self {
        Self::OutOfRange { expected }
    }

    /// The input ended where `expected` should have been.
    pub const fn missing(expected: &'static str) -> Self {
        Self::Missing { expected }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_input_is_shortened() {
        let long = "x".repeat(100);
        let error = ArgError::new(
            Some(1),
            ArgErrorKind::Invalid {
                expected: "an integer",
            },
            Some(&long),
        );
        assert_eq!(error.input().unwrap(), format!("{}...", "x".repeat(64)));

        let exact = "\u{00fc}".repeat(64);
        let error = ArgError::new(Some(1), ArgErrorKind::Unexpected, Some(&exact));
        assert_eq!(error.input(), Some(exact.as_str()));
    }

    #[test]
    fn messages_name_the_argument() {
        let cases = [
            (
                ArgError::new(
                    None,
                    ArgErrorKind::InputTooLong {
                        len: 5000,
                        max: 4000,
                    },
                    None,
                ),
                "the command text is 5000 bytes long, but at most 4000 bytes are read; shorten it",
            ),
            (
                ArgError::new(Some(3), ArgErrorKind::Missing { expected: "a role" }, None),
                "argument 3: missing a role",
            ),
            (
                ArgError::new(Some(2), ArgErrorKind::UnclosedQuote { open: '"' }, None),
                "argument 2: the quote \" is never closed; add the closing quote, \
                 or put a backslash before it to use it as text",
            ),
            (
                ArgError::new(
                    Some(1),
                    ArgErrorKind::OutOfRange {
                        expected: "an integer",
                    },
                    Some("300"),
                ),
                "argument 1: `300` is out of range for an integer",
            ),
            (
                ArgError::new(Some(4), ArgErrorKind::Unexpected, Some("extra")),
                "argument 4: unexpected extra text `extra`; remove it, or quote text that contains spaces",
            ),
            (
                ArgError::new(Some(65), ArgErrorKind::TooManyArguments { max: 64 }, None),
                "argument 65: too many arguments; at most 64 are read, so quote text that belongs together",
            ),
        ];
        for (error, message) in cases {
            assert_eq!(error.to_string(), message);
        }
    }
}

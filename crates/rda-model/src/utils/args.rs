//! Reading the arguments of a text (prefix) command from a message.
//!
//! [`Args`] walks over the text after a command name and hands out one
//! argument at a time. Arguments are separated by whitespace, and:
//!
//! - **Quotes** group words: `"Ada Lovelace"` is one argument. ASCII
//!   quotes (`"`, `'`), typographic quotes (`“ ”`, `‘ ’`), low-high quotes
//!   (`„ “`), guillemets (`« »`, `» «`) and CJK quotes (`「 」`) all work. A
//!   closing quote counts only before whitespace or the end of the text, so
//!   `'it's here'` reads as `it's here`. A quote that is never closed is an
//!   error ([`ArgErrorKind::UnclosedQuote`]); a quote inside a word
//!   (`don't`) is plain text.
//! - **Backslashes** escape a quote, whitespace or another backslash
//!   (`\"`, `one\ word`, `\\`). Before any other character a backslash is
//!   kept, so `C:\Users` stays as typed.
//! - **Code spans** stay whole: `` `1 + 2` `` and fenced blocks are one
//!   argument each, with the backticks, and nothing inside them is
//!   unescaped. [`Args::code_block`] reads one as a [`CodeBlock`].
//! - **The rest** of the text is available raw with [`Args::rest`].
//!
//! Typed reads ([`Args::parse`], [`Args::optional`], [`Args::greedy`],
//! [`Args::rest_as`]) turn arguments into numbers, `bool`s, durations, IDs
//! from mentions and custom emojis through the [`FromArg`] trait.
//!
//! Before that, [`find_trigger`] finds the command in a message: one of
//! the bot's prefixes, or a mention of the bot, at the very start.
//!
//! Input is limited to [`MAX_INPUT_LEN`] bytes and [`MAX_ARGUMENTS`]
//! arguments, and reading is linear in the length of the input, so crafted
//! messages cannot make parsing slow.
//!
//! # Examples
//!
//! ```
//! use std::time::Duration;
//!
//! use rda_model::id::UserId;
//! use rda_model::utils::args::Args;
//!
//! let mut args = Args::new(r#"tag create "release notes" See the changelog."#)?;
//! assert_eq!(args.string()?, "tag");
//! assert_eq!(args.string()?, "create");
//! assert_eq!(args.string()?, "release notes");
//! assert_eq!(args.rest(), "See the changelog.");
//! args.finish()?;
//!
//! let mut args = Args::new("<@80351110224678912> 10m spamming links")?;
//! let user: UserId = args.parse()?;
//! let duration: Duration = args.parse()?;
//! let reason = args.rest();
//! assert_eq!(user.get(), 80351110224678912);
//! assert_eq!(duration, Duration::from_secs(600));
//! assert_eq!(reason, "spamming links");
//! # Ok::<(), rda_model::utils::args::ArgError>(())
//! ```

mod error;
mod invite;
mod lex;
mod link;
mod trigger;
mod value;

use std::borrow::Cow;
use std::ops::Range;

pub use error::{ArgError, ArgErrorKind};
pub use invite::{FindInviteCodes, InviteCode};
pub use link::MessageLink;
pub use trigger::{Trigger, find_trigger, strip_mention, strip_prefix};
pub use value::{AnyEmoji, CustomEmoji, FromArg};

/// The longest input [`Args::new`] accepts, in bytes.
///
/// Messages hold at most 2000 characters, and 4000 from users with Nitro.
/// A character takes up to four bytes (three for most Chinese, Japanese and
/// Korean ones), so every message fits. The limit counts bytes to bound the
/// work done per input: longer text, which no message can be, is refused
/// unread.
// discord: developers/resources/message.mdx, "Create Message" (content up to
// 2000 characters); discord-api-spec openapi.json, MessageCreateRequest:
// `content` has a `maxLength` of 4000.
pub const MAX_INPUT_LEN: usize = 16_000;

/// The most arguments read from one input; reading another one is an
/// [`ArgErrorKind::TooManyArguments`] error. [`Args::rest`] does not count.
pub const MAX_ARGUMENTS: usize = 64;

/// A cursor over the arguments of a text command.
///
/// Create it with [`Args::new`] from the text after the prefix and command
/// name, then read arguments in order. Each read either consumes the
/// argument or, on error, leaves the cursor where it was, so a failed
/// optional read can fall back to another type. Cloning an `Args` saves a
/// position to return to.
///
/// See the [module documentation](self) for the quoting rules.
///
/// # Examples
///
/// ```
/// use rda_model::utils::args::Args;
///
/// let mut args = Args::new("  one   \"two three\"  ")?;
/// assert_eq!(args.arguments_read(), 0);
/// assert_eq!(args.string()?, "one");
/// assert!(!args.is_empty());
/// assert_eq!(args.string()?, "two three");
/// assert!(args.is_empty());
/// assert!(args.string().is_err());
/// # Ok::<(), rda_model::utils::args::ArgError>(())
/// ```
#[derive(Clone, Debug)]
pub struct Args<'a> {
    input: &'a str,
    /// The byte where the next argument may start.
    offset: usize,
    /// How many arguments were read.
    read: usize,
}

impl<'a> Args<'a> {
    /// Creates a cursor at the start of `input`.
    ///
    /// # Errors
    ///
    /// [`ArgErrorKind::InputTooLong`] if `input` is longer than
    /// [`MAX_INPUT_LEN`] bytes.
    pub fn new(input: &'a str) -> Result<Self, ArgError> {
        if input.len() > MAX_INPUT_LEN {
            return Err(ArgError::new(
                None,
                ArgErrorKind::InputTooLong {
                    len: input.len(),
                    max: MAX_INPUT_LEN,
                },
                None,
            ));
        }
        Ok(Self {
            input,
            offset: 0,
            read: 0,
        })
    }

    /// The whole input this cursor was created from.
    pub fn input(&self) -> &'a str {
        self.input
    }

    /// How many arguments were read so far.
    pub fn arguments_read(&self) -> usize {
        self.read
    }

    /// Whether only whitespace is left.
    pub fn is_empty(&self) -> bool {
        self.remaining().is_empty()
    }

    /// The text that is left, without leading and trailing whitespace. Does
    /// not move the cursor.
    pub fn remaining(&self) -> &'a str {
        self.input[self.offset..].trim()
    }

    /// Takes all the text that is left, raw (quotes and backslashes are not
    /// processed) and without leading and trailing whitespace. Returns `""`
    /// when nothing is left.
    ///
    /// Use it for a final free-text argument, such as the reason of a ban or
    /// the content of a tag, where quoting would only get in the way.
    pub fn rest(&mut self) -> &'a str {
        let rest = self.remaining();
        self.offset = self.input.len();
        rest
    }

    /// Reads the next argument as an [`ArgToken`], or `None` when only
    /// whitespace is left.
    ///
    /// # Errors
    ///
    /// [`ArgErrorKind::UnclosedQuote`] for a quote without its closing
    /// quote, and [`ArgErrorKind::TooManyArguments`] if [`MAX_ARGUMENTS`]
    /// arguments were read already. The cursor does not move.
    pub fn token(&mut self) -> Result<Option<ArgToken<'a>>, ArgError> {
        let token = self.peek_token()?;
        if let Some(token) = &token {
            self.offset = token.span.end;
            self.read += 1;
        }
        Ok(token)
    }

    /// Reads the next argument like [`token`](Self::token), but returns
    /// `None` and leaves the text when it starts with a quote that is never
    /// closed. For an argument that may be left out: the text can still be
    /// read with [`rest`](Self::rest), which takes quotes as they are.
    ///
    /// # Errors
    ///
    /// [`ArgErrorKind::TooManyArguments`] if [`MAX_ARGUMENTS`] arguments were
    /// read already.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::utils::args::Args;
    ///
    /// let mut args = Args::new("'tis the season")?;
    /// assert!(args.token().is_err());
    /// assert!(args.token_if_closed()?.is_none());
    /// assert_eq!(args.rest(), "'tis the season");
    /// # Ok::<(), rda_model::utils::args::ArgError>(())
    /// ```
    pub fn token_if_closed(&mut self) -> Result<Option<ArgToken<'a>>, ArgError> {
        match self.token() {
            Err(error) if matches!(error.kind(), ArgErrorKind::UnclosedQuote { .. }) => Ok(None),
            read => read,
        }
    }

    /// The next argument, without moving the cursor.
    ///
    /// # Errors
    ///
    /// The same as [`token`](Self::token).
    pub fn peek_token(&self) -> Result<Option<ArgToken<'a>>, ArgError> {
        let lexed = lex::next(self.input, self.offset).map_err(|kind| self.error(kind, None))?;
        let Some(lexed) = lexed else {
            return Ok(None);
        };
        if self.read >= MAX_ARGUMENTS {
            return Err(self.error(ArgErrorKind::TooManyArguments { max: MAX_ARGUMENTS }, None));
        }
        Ok(Some(ArgToken {
            text: lexed.text,
            raw: &self.input[lexed.start..lexed.end],
            span: lexed.start..lexed.end,
            quoted: lexed.quoted,
        }))
    }

    /// Reads the next argument as text, with quotes and escapes removed.
    ///
    /// The text is borrowed from the input unless an escape had to be
    /// removed. An empty quoted argument (`""`) reads as `""`.
    ///
    /// # Errors
    ///
    /// [`ArgErrorKind::Missing`] when no argument is left, and the errors of
    /// [`token`](Self::token).
    pub fn string(&mut self) -> Result<Cow<'a, str>, ArgError> {
        self.required("a text argument").map(ArgToken::into_text)
    }

    /// Reads the next argument as a `T`.
    ///
    /// # Errors
    ///
    /// [`ArgErrorKind::Missing`] when no argument is left, the error of
    /// [`T::from_arg`](FromArg::from_arg) with the argument's text when it
    /// does not parse, and the errors of [`token`](Self::token). On error the
    /// cursor does not move.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::utils::args::{ArgErrorKind, Args};
    ///
    /// let mut args = Args::new("3 300")?;
    /// assert_eq!(args.parse::<u8>()?, 3);
    /// let error = args.parse::<u8>().unwrap_err();
    /// assert!(matches!(error.kind(), ArgErrorKind::OutOfRange { .. }));
    /// // The failed argument can still be read as another type.
    /// assert_eq!(args.parse::<u16>()?, 300);
    /// # Ok::<(), rda_model::utils::args::ArgError>(())
    /// ```
    pub fn parse<T: FromArg>(&mut self) -> Result<T, ArgError> {
        let saved = self.clone();
        let token = self.required(T::EXPECTED)?;
        T::from_arg(token.text()).map_err(|kind| {
            *self = saved;
            self.error(kind, Some(token.text()))
        })
    }

    /// Reads the next argument as a `T` if there is one and it parses;
    /// otherwise returns `None` and leaves the argument for the next read.
    ///
    /// # Errors
    ///
    /// [`ArgErrorKind::TooManyArguments`] if [`MAX_ARGUMENTS`] arguments were
    /// read already. A quote that is never closed is no error here: the text
    /// after it may belong to [`rest`](Self::rest), so it is left like any
    /// argument that does not parse.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::id::ChannelId;
    /// use rda_model::utils::args::Args;
    ///
    /// let mut args = Args::new("Hello everyone")?;
    /// assert_eq!(args.optional::<ChannelId>()?, None);
    /// assert_eq!(args.rest(), "Hello everyone");
    /// # Ok::<(), rda_model::utils::args::ArgError>(())
    /// ```
    pub fn optional<T: FromArg>(&mut self) -> Result<Option<T>, ArgError> {
        let saved = self.clone();
        let Some(token) = self.token_if_closed()? else {
            return Ok(None);
        };
        match T::from_arg(token.text()) {
            Ok(value) => Ok(Some(value)),
            Err(_) => {
                *self = saved;
                Ok(None)
            }
        }
    }

    /// Reads arguments as `T` for as long as they parse, and returns them
    /// (possibly none). The first argument that does not parse is left for
    /// the next read; every argument is parsed at most once.
    ///
    /// # Errors
    ///
    /// The same as [`optional`](Self::optional).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::id::UserId;
    /// use rda_model::utils::args::Args;
    ///
    /// let mut args = Args::new("<@80351110224678912> <@!41771983423143937> are moderators")?;
    /// let users: Vec<UserId> = args.greedy()?;
    /// assert_eq!(users.len(), 2);
    /// assert_eq!(args.rest(), "are moderators");
    /// # Ok::<(), rda_model::utils::args::ArgError>(())
    /// ```
    pub fn greedy<T: FromArg>(&mut self) -> Result<Vec<T>, ArgError> {
        let mut values = Vec::new();
        while let Some(value) = self.optional()? {
            values.push(value);
        }
        Ok(values)
    }

    /// Parses all the text that is left, raw and trimmed as returned by
    /// [`rest`](Self::rest), as one `T`.
    ///
    /// # Errors
    ///
    /// [`ArgErrorKind::Missing`] when nothing is left, and the error of
    /// [`T::from_arg`](FromArg::from_arg) when the text does not parse. On
    /// error the cursor does not move.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use rda_model::utils::args::Args;
    ///
    /// let mut args = Args::new("remind 1h 30m")?;
    /// args.string()?;
    /// assert_eq!(args.rest_as::<Duration>()?, Duration::from_secs(5400));
    /// # Ok::<(), rda_model::utils::args::ArgError>(())
    /// ```
    pub fn rest_as<T: FromArg>(&mut self) -> Result<T, ArgError> {
        let rest = self.remaining();
        if rest.is_empty() {
            return Err(self.error(
                ArgErrorKind::Missing {
                    expected: T::EXPECTED,
                },
                None,
            ));
        }
        let value = T::from_arg(rest).map_err(|kind| self.error(kind, Some(rest)))?;
        self.offset = self.input.len();
        Ok(value)
    }

    /// Reads the next argument as a code span or fenced code block.
    ///
    /// # Errors
    ///
    /// [`ArgErrorKind::Invalid`] if the argument is not a single code block
    /// (see [`CodeBlock::parse`]), [`ArgErrorKind::Missing`] when no argument
    /// is left, and the errors of [`token`](Self::token). On error the
    /// cursor does not move.
    pub fn code_block(&mut self) -> Result<CodeBlock<'a>, ArgError> {
        const EXPECTED: &str = "a code block";
        let saved = self.clone();
        let token = self.required(EXPECTED)?;
        match CodeBlock::parse(token.raw()).filter(|_| !token.is_quoted()) {
            Some(block) => Ok(block),
            None => {
                *self = saved;
                Err(self.error(
                    ArgErrorKind::Invalid { expected: EXPECTED },
                    Some(token.text()),
                ))
            }
        }
    }

    /// Reads the next argument as a `key=value` pair, or `None` when only
    /// whitespace is left. The key is the text before the first `=`; the
    /// value after it may be quoted like any argument (`title="Release
    /// notes"`), and is empty for `key=` followed by whitespace.
    ///
    /// # Errors
    ///
    /// [`ArgErrorKind::Invalid`] for an argument without `=` or with an
    /// empty key, and the errors of [`token`](Self::token) for the value.
    /// On error the cursor does not move.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::utils::args::Args;
    ///
    /// let mut args = Args::new(r#"color=red title="Release notes" note="#)?;
    /// let (key, value) = args.key_value()?.unwrap();
    /// assert_eq!((key, &*value), ("color", "red"));
    /// let (key, value) = args.key_value()?.unwrap();
    /// assert_eq!((key, &*value), ("title", "Release notes"));
    /// let (key, value) = args.key_value()?.unwrap();
    /// assert_eq!((key, &*value), ("note", ""));
    /// assert!(args.key_value()?.is_none());
    /// # Ok::<(), rda_model::utils::args::ArgError>(())
    /// ```
    pub fn key_value(&mut self) -> Result<Option<(&'a str, Cow<'a, str>)>, ArgError> {
        const EXPECTED: &str = "a key=value pair";
        let rest = &self.input[self.offset..];
        let start = self.offset + (rest.len() - rest.trim_start().len());
        let word_end = self.input[start..]
            .find(char::is_whitespace)
            .map_or(self.input.len(), |end| start + end);
        if start == word_end {
            return Ok(None);
        }
        if self.read >= MAX_ARGUMENTS {
            return Err(self.error(ArgErrorKind::TooManyArguments { max: MAX_ARGUMENTS }, None));
        }
        let word = &self.input[start..word_end];
        let Some(equals) = word.find('=').filter(|&equals| equals > 0) else {
            return Err(self.error(ArgErrorKind::Invalid { expected: EXPECTED }, Some(word)));
        };
        let key = &word[..equals];
        let value_start = start + equals + 1;
        let (value, end) = if value_start == word_end {
            (Cow::Borrowed(""), value_start)
        } else {
            match lex::next(self.input, value_start).map_err(|kind| self.error(kind, None))? {
                Some(lexed) => (lexed.text, lexed.end),
                None => (Cow::Borrowed(""), value_start),
            }
        };
        self.offset = end;
        self.read += 1;
        Ok(Some((key, value)))
    }

    /// Checks that nothing is left after the last argument.
    ///
    /// # Errors
    ///
    /// [`ArgErrorKind::Unexpected`] with the left-over text.
    pub fn finish(&self) -> Result<(), ArgError> {
        let rest = self.remaining();
        if rest.is_empty() {
            Ok(())
        } else {
            Err(self.error(ArgErrorKind::Unexpected, Some(rest)))
        }
    }

    /// Reads the next argument, which must exist.
    fn required(&mut self, expected: &'static str) -> Result<ArgToken<'a>, ArgError> {
        self.token()?
            .ok_or_else(|| self.error(ArgErrorKind::Missing { expected }, None))
    }

    /// An error about the next argument.
    fn error(&self, kind: ArgErrorKind, input: Option<&str>) -> ArgError {
        ArgError::new(Some(self.read + 1), kind, input)
    }
}

/// One argument read by [`Args::token`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArgToken<'a> {
    text: Cow<'a, str>,
    raw: &'a str,
    span: Range<usize>,
    quoted: bool,
}

impl<'a> ArgToken<'a> {
    /// The text, with quotes and escapes removed.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The text, with quotes and escapes removed, borrowed from the input
    /// when nothing was unescaped.
    pub fn into_text(self) -> Cow<'a, str> {
        self.text
    }

    /// The argument exactly as typed, quotes and backslashes included.
    pub fn raw(&self) -> &'a str {
        self.raw
    }

    /// Where the argument is in the input, in bytes.
    pub fn span(&self) -> Range<usize> {
        self.span.clone()
    }

    /// Whether the argument was quoted. A quoted argument is always text: a
    /// framework may, for example, skip mention parsing for it.
    pub fn is_quoted(&self) -> bool {
        self.quoted
    }
}

/// A code span (`` `code` ``) or fenced code block read from a message.
///
/// # Examples
///
/// ```
/// use rda_model::utils::args::CodeBlock;
///
/// let block = CodeBlock::parse("```rust\nfn main() {}\n```").unwrap();
/// assert_eq!(block.language(), Some("rust"));
/// assert_eq!(block.code(), "fn main() {}");
///
/// let inline = CodeBlock::parse("`1 + 2`").unwrap();
/// assert_eq!((inline.language(), inline.code()), (None, "1 + 2"));
///
/// assert!(CodeBlock::parse("plain").is_none());
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CodeBlock<'a> {
    code: &'a str,
    language: Option<&'a str>,
}

impl<'a> CodeBlock<'a> {
    /// Parses `text` if it is exactly one code span or fenced code block.
    ///
    /// The result matches what Discord's client renders:
    ///
    /// - In a fenced block, a first line made only of letters, digits and
    ///   `+ - . _ #` (such as `rust` or `c#`) is the language; any other
    ///   first line is part of the code.
    /// - Empty lines at the start and end of a fenced block are dropped
    ///   (lines holding only spaces are kept), as are the hair spaces
    ///   (U+200A) the client sometimes appends to the code.
    ///
    /// Returns `None` if `text` is not a single code block, or if the code
    /// is empty (Discord shows ` `` ` and ` `````` ` as plain text).
    pub fn parse(text: &'a str) -> Option<Self> {
        if !text.starts_with('`') || lex::code_span_end(text, 0) != Some(text.len()) {
            return None;
        }
        let (code, language) = if let Some(body) = text.strip_prefix("```") {
            let body = body.strip_suffix("```")?;
            let (language, code) = match body.split_once('\n') {
                Some((first, code)) if is_language(first) => (Some(first), code),
                _ => (None, body),
            };
            (code.trim_matches('\n'), language)
        } else {
            let ticks = if text.starts_with("``") { 2 } else { 1 };
            (text.get(ticks..text.len() - ticks)?, None)
        };
        let code = code.trim_end_matches('\u{200A}');
        (!code.is_empty()).then_some(Self { code, language })
    }

    /// The code inside the backticks.
    pub fn code(&self) -> &'a str {
        self.code
    }

    /// The language named on the first line of a fenced block, if any.
    pub fn language(&self) -> Option<&'a str> {
        self.language
    }
}

/// Whether `line` names a code block language.
fn is_language(line: &str) -> bool {
    !line.is_empty()
        && line
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.' | '_' | '#'))
}

#[cfg(test)]
mod tests;

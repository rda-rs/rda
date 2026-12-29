//! Parameter types for text with structure: a code block and `key=value`
//! pairs. Both read the same text from a prefix command and from a
//! slash command's string option.

use std::collections::BTreeMap;

use rda_model::raw::RawValue;
use rda_model::utils::args::{self, ArgErrorKind, Args, FromArg};

use rda_model::command::OptionKind;

use crate::interaction::command::{OptionError, SlashOption};

/// A code span (`` `code` ``) or fenced code block given as an option, for
/// commands that evaluate, format or store code.
///
/// In a prefix command the argument must be one code block, as Discord
/// renders it (see [`rda_model::utils::args::CodeBlock::parse`]): a fenced
/// block may name its language on the first line. Take it with
/// `#[option(rest)]` to allow a block with spaces and line breaks; as a
/// plain parameter it is one argument, and a block containing spaces is
/// one argument too, since the reader keeps code spans together.
///
/// In a slash command it is a STRING option. Typing backticks there is
/// awkward and the text has no line breaks, so the option takes a code
/// block or, failing that, the whole text as code without a language.
///
/// # Examples
///
/// ```no_run
/// use rda::interaction::prefix::CodeBlock;
/// use rda::prelude::*;
///
/// /// Counts the lines of some code
/// #[command(prefix)]
/// async fn lines(ctx: Ctx, #[option(rest)] code: CodeBlock) -> Result {
///     let language = code.language().unwrap_or("plain text");
///     let count = code.code().lines().count();
///     ctx.reply(format!("{count} lines of {language}")).await?;
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CodeBlock {
    code: String,
    language: Option<String>,
}

impl CodeBlock {
    /// The code inside the backticks.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The language named on the first line of a fenced block, if any.
    pub fn language(&self) -> Option<&str> {
        self.language.as_deref()
    }

    /// The code, owned.
    pub fn into_code(self) -> String {
        self.code
    }
}

impl From<args::CodeBlock<'_>> for CodeBlock {
    fn from(block: args::CodeBlock<'_>) -> Self {
        Self {
            code: block.code().to_owned(),
            language: block.language().map(str::to_owned),
        }
    }
}

impl FromArg for CodeBlock {
    const EXPECTED: &'static str = "a code block";
    const USAGE_HINT: Option<&'static str> = Some("code block");

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        args::CodeBlock::parse(text.trim())
            .map(Self::from)
            .ok_or(ArgErrorKind::invalid(Self::EXPECTED))
    }
}

/// A STRING option: a code block, or else the whole text as code.
impl SlashOption for CodeBlock {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        let text = String::from_value(value)?;
        let text = text.trim();
        if text.is_empty() {
            return Err(OptionError::invalid_text(
                crate::texts::OPTION_NO_CODE,
                "is empty; give some code.",
            ));
        }
        Ok(args::CodeBlock::parse(text).map_or_else(
            || Self {
                code: text.to_owned(),
                language: None,
            },
            Self::from,
        ))
    }
}

/// `key=value` pairs, such as `color=red title="Release notes"`, for
/// commands that set several named values at once.
///
/// Values may be quoted like any argument; keys are the text before the
/// first `=` and are kept as typed (compare them as you need). A key given
/// twice keeps its last value. Text without `=` is refused with what was
/// expected.
///
/// Take it with `#[option(rest)]` in a prefix command so it gets all the
/// pairs; as a plain parameter it reads one argument, such as one quoted
/// string of pairs. In a slash command it is a STRING option read the
/// same way.
///
/// # Examples
///
/// ```no_run
/// use rda::interaction::prefix::KeyValueArgs;
/// use rda::prelude::*;
///
/// /// Creates an embed
/// #[command(prefix)]
/// async fn embed(ctx: Ctx, #[option(rest)] fields: KeyValueArgs) -> Result {
///     // `!embed title="Release notes" color=blue`
///     let title = fields.get("title").unwrap_or("Untitled");
///     ctx.reply(format!("{title} ({} fields)", fields.len())).await?;
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyValueArgs {
    pairs: BTreeMap<String, String>,
}

impl KeyValueArgs {
    /// Parses `text` as `key=value` pairs separated by whitespace.
    ///
    /// # Errors
    ///
    /// [`ArgErrorKind::Invalid`] for an argument that is not a pair,
    /// [`ArgErrorKind::UnclosedQuote`] for a quoted value without its
    /// closing quote and the other errors of [`Args`].
    pub fn parse(text: &str) -> Result<Self, ArgErrorKind> {
        let mut args = Args::new(text).map_err(|error| error.kind().clone())?;
        let mut pairs = BTreeMap::new();
        while let Some((key, value)) = args.key_value().map_err(|error| error.kind().clone())? {
            pairs.insert(key.to_owned(), value.into_owned());
        }
        Ok(Self { pairs })
    }

    /// The value of `key`, if given.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.pairs.get(key).map(String::as_str)
    }

    /// Whether `key` was given.
    pub fn contains(&self, key: &str) -> bool {
        self.pairs.contains_key(key)
    }

    /// How many keys were given.
    pub fn len(&self) -> usize {
        self.pairs.len()
    }

    /// Whether no pair was given.
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty()
    }

    /// The pairs, ordered by key.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.pairs
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
    }

    /// The pairs as a map.
    pub fn into_map(self) -> BTreeMap<String, String> {
        self.pairs
    }
}

impl FromArg for KeyValueArgs {
    const EXPECTED: &'static str = "key=value pairs";
    const USAGE_HINT: Option<&'static str> = Some("key=value ...");

    fn from_arg(text: &str) -> Result<Self, ArgErrorKind> {
        Self::parse(text)
    }
}

/// A STRING option with `key=value` pairs.
impl SlashOption for KeyValueArgs {
    const KIND: OptionKind = OptionKind::String;

    fn from_value(value: Option<&RawValue>) -> Result<Self, OptionError> {
        let text = String::from_value(value)?;
        Self::parse(&text).map_err(|_| {
            OptionError::invalid_text(
                crate::texts::OPTION_NOT_PAIRS,
                "is not a list of key=value pairs such as `color=red title=\"Release notes\"`.",
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A JSON string value.
    fn text(value: &str) -> RawValue {
        let mut json = serde_json::to_vec(value).unwrap();
        <RawValue as rda_model::json::FromJson>::from_json(&mut json).unwrap()
    }

    #[test]
    fn code_blocks_need_backticks_in_text_but_not_in_options() {
        let block = CodeBlock::from_arg("```rust\nfn main() {}\n```").unwrap();
        assert_eq!(
            (block.code(), block.language()),
            ("fn main() {}", Some("rust"))
        );
        assert_eq!(block.into_code(), "fn main() {}");
        assert!(CodeBlock::from_arg("plain").is_err());
        let option = CodeBlock::from_value(Some(&text("1 + 2"))).unwrap();
        assert_eq!((option.code(), option.language()), ("1 + 2", None));
        let option = CodeBlock::from_value(Some(&text("`x`"))).unwrap();
        assert_eq!(option.code(), "x");
        assert!(CodeBlock::from_value(Some(&text("  "))).is_err());
    }

    #[test]
    fn pairs_keep_the_last_value_of_a_key() {
        let pairs = KeyValueArgs::parse("b=2 a=\"x y\" b=3").unwrap();
        let all: Vec<_> = pairs.iter().collect();
        assert_eq!(all, [("a", "x y"), ("b", "3")]);
        assert!(pairs.contains("a") && !pairs.contains("c"));
        assert_eq!(pairs.len(), 2);
        assert_eq!(pairs.into_map()["a"], "x y");
        assert!(KeyValueArgs::parse("").unwrap().is_empty());
        assert!(matches!(
            KeyValueArgs::parse("a=1 oops"),
            Err(ArgErrorKind::Invalid { .. })
        ));
        assert!(KeyValueArgs::from_value(Some(&text("a=\"open"))).is_err());
    }
}

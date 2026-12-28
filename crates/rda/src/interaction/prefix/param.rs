//! How `#[command(prefix)]` reads its parameters from the message text.
//! Not a public API: the macro's generated code calls these.

use rda_base::rt::{BoxFuture, MaybeSend};
use rda_model::utils::args::{ArgError, ArgErrorKind, ArgToken, Args, FromArg};

use super::usage::PrefixArg;
use crate::error::{Error, Result};
use crate::interaction::ctx::{Ctx, HybridExtract};
use crate::texts::{self, Value};

/// Marks parameters read as one argument ([`FromArg`]).
pub struct ArgMarker;
/// Marks optional parameters (`Option<T>` of a [`FromArg`] type).
pub struct OptionalMarker;
/// Marks groups of parameters ([`PrefixGroup`]).
pub struct GroupMarker;
/// Marks extractor parameters ([`HybridExtract`]).
pub struct ExtractMarker;
/// Marks parameters that name a Discord object (a user, a member, a
/// role or a channel, looked up by mention, ID or name, or a message, by
/// link or ID); `Option` of one too.
#[cfg(feature = "cache")]
pub struct ObjectMarker;

/// A parameter of a prefix command. The compiler picks the one impl that
/// applies, which the macro cannot do from tokens.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a parameter of a `prefix` command",
    label = "not readable from a message",
    note = "a `prefix` command reads its options from the message text: use a type implementing \
            `FromArg` that is also a slash option (String, integers, f64, bool, UserId, \
            ChannelId, RoleId, MessageLink) or `Option` of one; a `Choice` enum; `User`, `Member`, \
            `Role`, a channel type or `Message` (with the `cache` feature) or `Option` of \
            one; `Attachment` for a file of the message; or an extractor implementing \
            `HybridExtract`; a `#[derive(Args)]` group with `#[args(prefix)]`; modals and \
            interaction-only extractors need an interaction"
)]
pub trait PrefixParam<M>: Sized {
    /// How the parameter is typed, for the usage line of the help (see
    /// [`FromArg::USAGE_HINT`]).
    const USAGE_HINT: Option<&'static str> = None;

    /// What the help shows for the parameter `arg`: itself, with the hint,
    /// or the parameters of a group.
    fn usage(arg: PrefixArg) -> Vec<PrefixArg> {
        vec![arg.hint_if(Self::USAGE_HINT)]
    }

    /// Reads the parameter for one use.
    ///
    /// # Errors
    ///
    /// A user error for text that does not parse; the extractor's error.
    fn prefix_read<'a>(ctx: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>>;
}

impl<T: FromArg + MaybeSend + 'static> PrefixParam<ArgMarker> for T {
    const USAGE_HINT: Option<&'static str> = T::USAGE_HINT;

    fn prefix_read<'a>(_: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>> {
        let value = args.parse::<T>().map_err(arg_error);
        Box::pin(async move { value })
    }
}

impl<T: FromArg + MaybeSend + 'static> PrefixParam<OptionalMarker> for Option<T> {
    const USAGE_HINT: Option<&'static str> = T::USAGE_HINT;

    fn prefix_read<'a>(_: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>> {
        let value = args.optional::<T>().map_err(arg_error);
        Box::pin(async move { value })
    }
}

impl<T: HybridExtract + MaybeSend + 'static> PrefixParam<ExtractMarker> for T {
    fn prefix_read<'a>(ctx: &'a Ctx, _: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>> {
        Box::pin(T::extract(ctx))
    }
}

/// A `#[derive(Args)]` struct with `#[args(prefix)]`: its fields are read one
/// after the other, as if they were parameters of the command.
pub trait PrefixGroup: Sized {
    /// The fields, as the help shows them.
    fn group_usage() -> Vec<PrefixArg>;

    /// Reads the fields for one use.
    ///
    /// # Errors
    ///
    /// The first error of a field.
    fn group_read<'a>(ctx: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>>;
}

impl<T: PrefixGroup + MaybeSend + 'static> PrefixParam<GroupMarker> for T {
    fn usage(_: PrefixArg) -> Vec<PrefixArg> {
        T::group_usage()
    }

    fn prefix_read<'a>(ctx: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>> {
        T::group_read(ctx, args)
    }
}

/// A parameter that takes the rest of the text (`#[option(rest)]`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't take the rest of a prefix command's text",
    label = "not readable from text",
    note = "`#[option(rest)]` needs a type implementing `FromArg`, such as `String`, \
            `CleanContent` (with the `cache` feature), or `Option` of one"
)]
pub trait PrefixRest<M>: Sized {
    /// How the parameter is typed, for the usage line of the help (see
    /// [`FromArg::USAGE_HINT`]).
    const USAGE_HINT: Option<&'static str> = None;

    /// Reads all the text that is left.
    ///
    /// # Errors
    ///
    /// A user error when nothing is left (for a required parameter) or the
    /// text does not parse.
    fn prefix_rest(ctx: &Ctx, args: &mut Args<'_>) -> Result<Self>;
}

impl<T: FromArg> PrefixRest<ArgMarker> for T {
    const USAGE_HINT: Option<&'static str> = T::USAGE_HINT;

    fn prefix_rest(_: &Ctx, args: &mut Args<'_>) -> Result<Self> {
        args.rest_as::<T>().map_err(arg_error)
    }
}

impl<T: FromArg> PrefixRest<OptionalMarker> for Option<T> {
    const USAGE_HINT: Option<&'static str> = T::USAGE_HINT;

    fn prefix_rest(_: &Ctx, args: &mut Args<'_>) -> Result<Self> {
        if args.is_empty() {
            return Ok(None);
        }
        args.rest_as::<T>().map(Some).map_err(arg_error)
    }
}

/// A parameter that takes as many arguments as parse
/// (`#[option(greedy)]`): a `Vec` of a type a prefix command can read.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't take several arguments of a prefix command",
    label = "not a list of prefix parameters",
    note = "`#[option(greedy)]` needs a `Vec<T>` of a type a prefix command reads one argument \
            as, such as `Vec<UserId>` or `Vec<Member>`"
)]
pub trait PrefixGreedy<M>: Sized {
    /// How the parameter is typed, for the usage line of the help (see
    /// [`FromArg::USAGE_HINT`]).
    const USAGE_HINT: Option<&'static str> = None;

    /// Reads one value or more, stopping before the first argument that
    /// does not parse.
    ///
    /// # Errors
    ///
    /// A user error when not even one value parses; the reader's errors.
    fn prefix_greedy<'a>(ctx: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>>;
}

impl<T, M1, M2> PrefixGreedy<(M1, M2)> for Vec<T>
where
    T: PrefixParam<M1> + MaybeSend,
    Option<T>: PrefixParam<M2>,
{
    const USAGE_HINT: Option<&'static str> = <T as PrefixParam<M1>>::USAGE_HINT;

    fn prefix_greedy<'a>(ctx: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>> {
        Box::pin(async move {
            // The first value is required: its error says what was
            // expected. The others are read while they parse, each at
            // most once; `Args` caps how many arguments there can be.
            let mut values = vec![T::prefix_read(ctx, args).await?];
            while let Some(value) = Option::<T>::prefix_read(ctx, args).await? {
                values.push(value);
            }
            Ok(values)
        })
    }
}

/// Takes the `--name` flags out of `text`. `flags` lists each flag's name
/// and whether it takes a value (`--days 7` or `--days=7`; quotes group
/// words). Returns the text without the flags and, for each flag, `None`
/// if it was not there, or its value as typed (empty for one without).
///
/// Only unquoted arguments count, ignoring case; a quoted `"--name"` stays
/// text. `—name` counts too: phone keyboards turn `--` into an em dash.
///
/// The text around the flags is only looked through, since an option may
/// take it as typed: it can have any number of words, and a quote in it that
/// is never closed is a character like any other.
///
/// # Errors
///
/// A user error when the text is too long, and for a flag that has no value
/// or, with a value, one with an unclosed quote or comes twice.
pub fn prefix_flags(text: &str, flags: &[(&str, bool)]) -> Result<(String, Vec<Option<String>>)> {
    let mut found = vec![None; flags.len()];
    let mut kept = String::with_capacity(text.len());
    let mut copied = 0;
    // The text from `base` on is left. A reader for each argument, so that
    // their number has no limit.
    let mut base = 0;
    // The quotes that are never closed: no later one of the kind is either,
    // so the text is searched once for each kind.
    let mut unclosed: Vec<char> = Vec::new();
    loop {
        let left = text[base..].trim_start();
        let start = text.len() - left.len();
        let Some(first) = left.chars().next() else {
            break;
        };
        let read = if unclosed.contains(&first) {
            None
        } else {
            match Args::new(left).and_then(|mut args| args.token()) {
                Ok(token) => token,
                Err(error) => {
                    let ArgErrorKind::UnclosedQuote { open, .. } = error.kind() else {
                        return Err(arg_error(error));
                    };
                    unclosed.push(*open);
                    None
                }
            }
        };
        let Some(token) = read else {
            // The quote belongs to an ordinary word.
            base = start + left.find(char::is_whitespace).unwrap_or(left.len());
            continue;
        };
        let end = start + token.span().end;
        base = end;
        let Some((index, inline)) = find_flag(&token, flags) else {
            continue;
        };
        let (name, takes_value) = flags[index];
        kept.push_str(&text[copied..start]);
        copied = end;
        if !takes_value {
            found[index] = Some(String::new());
            continue;
        }
        if found[index].is_some() {
            return Err(flag_error(
                texts::FLAG_REPEATED,
                name,
                &format!("Use `--{name}` only once."),
            ));
        }
        // `--name=value` is one argument up to the first space, but the
        // value may be quoted: read it again from after the `=`.
        if let Some(inline) = inline {
            base = end - inline.len();
        }
        let value = match inline {
            Some("") => None,
            _ => Args::new(&text[base..])
                .and_then(|mut args| args.token())
                .map_err(|error| flag_value_error(name, arg_error(error)))?
                .filter(|value| inline.is_some() || find_flag(value, flags).is_none()),
        };
        let Some(value) = value else {
            return Err(flag_error(
                texts::FLAG_NEEDS_VALUE,
                name,
                &format!("`--{name}` needs a value after it, such as `--{name} value`."),
            ));
        };
        found[index] = Some(value.raw().to_owned());
        base += value.span().end;
        copied = base;
    }
    kept.push_str(&text[copied..]);
    Ok((kept, found))
}

/// Which of `flags` the argument `token` is, and the text after `=` if the
/// flag takes a value and has one there.
fn find_flag<'a>(token: &ArgToken<'a>, flags: &[(&str, bool)]) -> Option<(usize, Option<&'a str>)> {
    if token.is_quoted() {
        return None;
    }
    let raw = token.raw();
    let flag = raw
        .strip_prefix("--")
        .or_else(|| raw.strip_prefix('\u{2014}'))?;
    flags
        .iter()
        .enumerate()
        .find_map(|(index, (name, takes_value))| {
            if name.eq_ignore_ascii_case(flag) {
                return Some((index, None));
            }
            let (before, value) = flag.split_once('=')?;
            (*takes_value && name.eq_ignore_ascii_case(before)).then_some((index, Some(value)))
        })
}

/// Reads the value of the flag `name`, `None` if the flag was not there.
///
/// # Errors
///
/// A user error naming the flag for a value that does not parse.
pub async fn prefix_flag_value<T: PrefixParam<M>, M>(
    ctx: &Ctx,
    name: &str,
    value: Option<&str>,
) -> Result<Option<T>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let mut args = Args::new(value).map_err(arg_error)?;
    match T::prefix_read(ctx, &mut args).await {
        Ok(value) => Ok(Some(value)),
        Err(error) => Err(flag_value_error(name, error)),
    }
}

/// `error` about the value of the flag `name`, naming the flag. The reader
/// counts arguments, and the value is the only one it saw.
fn flag_value_error(name: &str, error: Error) -> Error {
    match error
        .user_message()
        .and_then(|text| text.strip_prefix("Argument 1"))
    {
        Some(rest) => flag_error(texts::FLAG_INVALID, name, &format!("`--{name}`{rest}")),
        None => error,
    }
}

/// The value of the flag `name`, which the command needs.
///
/// # Errors
///
/// A user error when the flag was not there.
pub fn prefix_required_flag<T>(name: &str, value: Option<T>) -> Result<T> {
    value.ok_or_else(|| {
        flag_error(
            texts::FLAG_NEEDS_VALUE,
            name,
            &format!("This command needs `--{name}` with a value, such as `--{name} value`."),
        )
    })
}

/// The slash read of an option only prefix uses fill (`greedy`): never
/// called, since such commands are `prefix_only`.
///
/// # Errors
///
/// Always an internal error.
pub fn prefix_only_option<T>(name: &str) -> Result<T> {
    Err(Error::internal(format!(
        "option `{name}` is read in prefix uses only"
    )))
}

/// The text after the command name, owned, for [`Args::new`].
///
/// # Errors
///
/// An internal error when `ctx` answers an interaction.
pub fn prefix_text(ctx: &Ctx) -> Result<String> {
    super::prefix_arguments(ctx)
        .map(str::to_owned)
        .ok_or_else(|| Error::internal("a prefix command was called for an interaction"))
}

/// A cursor over `text`.
///
/// # Errors
///
/// A user error when the text is too long.
pub fn prefix_args(text: &str) -> Result<Args<'_>> {
    Args::new(text).map_err(arg_error)
}

/// Fails when text is left after the last parameter.
///
/// # Errors
///
/// A user error naming the extra text.
pub fn prefix_finish(args: &Args<'_>) -> Result {
    args.finish().map_err(arg_error)
}

/// The user error for text that does not parse: the reader's English
/// explanation, which names the argument and what was expected.
pub(crate) fn arg_error(error: ArgError) -> Error {
    let text = error.to_string();
    let mut chars = text.chars();
    let text = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => text,
    };
    let english = format!("{text}.");
    let number = argument_number(error.argument().unwrap_or(0));
    let input = || Value::Text(error.input().unwrap_or_default().to_owned());
    match error.kind() {
        ArgErrorKind::Missing { expected, .. } => Error::user_text_with(
            texts::ARGUMENT_MISSING,
            &english,
            vec![
                ("number", number),
                ("expected", Value::Text((*expected).to_owned())),
            ],
        ),
        ArgErrorKind::Invalid { expected, .. } | ArgErrorKind::OutOfRange { expected, .. } => {
            Error::user_text_with(
                texts::ARGUMENT_INVALID,
                &english,
                vec![
                    ("number", number),
                    ("expected", Value::Text((*expected).to_owned())),
                    ("input", input()),
                ],
            )
        }
        ArgErrorKind::Unexpected => Error::user_text_with(
            texts::ARGUMENT_EXTRA,
            &english,
            vec![("number", number), ("input", input())],
        ),
        _ => Error::user_text(texts::ARGUMENTS_UNREADABLE, &english),
    }
}

/// The `$number` of an argument, counted from 1.
pub(super) fn argument_number(number: usize) -> Value {
    Value::Number(u64::try_from(number).unwrap_or(u64::MAX))
}

/// The user error `key` about the flag `name`.
fn flag_error(key: &'static str, name: &str, english: &str) -> Error {
    Error::user_text_with(key, english, vec![("flag", Value::Text(name.to_owned()))])
}

/// The user error `key` about the option `name`, whose `bound` is `limit`.
fn bound_error(
    key: &'static str,
    name: &str,
    (bound, limit): (&'static str, Value),
    english: &str,
) -> Error {
    Error::user_text_with(
        key,
        english,
        vec![("option", Value::Text(name.to_owned())), (bound, limit)],
    )
}

/// A value with bounds that `#[option(min, max, min_length,
/// max_length)]` can check: Discord checks them for slash commands, the
/// framework for prefix commands.
pub trait PrefixBound {
    /// The value as a number, for `min` and `max`.
    fn bound_number(&self) -> Option<f64> {
        None
    }

    /// The value's length in characters, for `min_length` and
    /// `max_length`.
    fn bound_length(&self) -> Option<usize> {
        None
    }
}

macro_rules! numbers {
    ($($ty:ty),*) => {$(
        impl PrefixBound for $ty {
            // Bounds are written as f64 too; integers up to 2^53 are exact.
            #[allow(clippy::cast_precision_loss, clippy::cast_lossless)]
            fn bound_number(&self) -> Option<f64> {
                Some(*self as f64)
            }
        }
    )*};
}

numbers!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f64);

impl PrefixBound for String {
    fn bound_length(&self) -> Option<usize> {
        Some(self.chars().count())
    }
}

impl<T: PrefixBound> PrefixBound for Option<T> {
    fn bound_number(&self) -> Option<f64> {
        self.as_ref()?.bound_number()
    }

    fn bound_length(&self) -> Option<usize> {
        self.as_ref()?.bound_length()
    }
}

/// Checks `value` of the parameter `name` against its bounds.
///
/// # Errors
///
/// A user error saying which bound the value breaks.
pub fn check_bounds<T: PrefixBound>(
    value: &T,
    name: &str,
    min: Option<f64>,
    max: Option<f64>,
    min_length: Option<usize>,
    max_length: Option<usize>,
) -> Result {
    if let Some(number) = value.bound_number() {
        if let Some(min) = min.filter(|min| number < *min) {
            return Err(bound_error(
                texts::VALUE_TOO_SMALL,
                name,
                ("min", Value::Text(min.to_string())),
                &format!("`{name}` must be at least {min}."),
            ));
        }
        if let Some(max) = max.filter(|max| number > *max) {
            return Err(bound_error(
                texts::VALUE_TOO_LARGE,
                name,
                ("max", Value::Text(max.to_string())),
                &format!("`{name}` must be at most {max}."),
            ));
        }
    }
    if let Some(length) = value.bound_length() {
        if let Some(min) = min_length.filter(|min| length < *min) {
            return Err(bound_error(
                texts::VALUE_TOO_SHORT,
                name,
                ("min", argument_number(min)),
                &format!("`{name}` must be at least {min} characters long."),
            ));
        }
        if let Some(max) = max_length.filter(|max| length > *max) {
            return Err(bound_error(
                texts::VALUE_TOO_LONG,
                name,
                ("max", argument_number(max)),
                &format!("`{name}` must be at most {max} characters long."),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_name_the_parameter() {
        assert!(check_bounds(&5_i64, "sides", Some(2.0), Some(100.0), None, None).is_ok());
        let low = check_bounds(&1_i64, "sides", Some(2.0), None, None, None).unwrap_err();
        assert_eq!(low.user_message(), Some("`sides` must be at least 2."));
        let long = check_bounds(&"Über".to_owned(), "name", None, None, None, Some(3));
        assert_eq!(
            long.unwrap_err().user_message(),
            Some("`name` must be at most 3 characters long.")
        );
        assert!(check_bounds(&6_usize, "count", None, Some(5.0), None, None).is_err());
        assert!(check_bounds(&None::<i64>, "sides", Some(2.0), None, None, None).is_ok());
    }

    #[test]
    fn argument_errors_read_as_sentences() {
        let mut args = Args::new("abc").unwrap();
        let error = arg_error(args.parse::<i64>().unwrap_err());
        assert!(error.is_user());
        let text = error.user_message().unwrap();
        assert!(text.starts_with("Argument 1: expected"), "{text}");
        assert!(text.ends_with('.'), "{text}");
    }
}

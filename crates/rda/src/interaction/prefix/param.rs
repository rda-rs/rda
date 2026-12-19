//! How `#[command(prefix)]` reads its parameters from the message text.
//! Not a public API: the macro's generated code calls these.

use rda_base::rt::{BoxFuture, MaybeSend};
use rda_model::utils::args::{ArgError, Args, FromArg};

use crate::error::{Error, Result};
use crate::interaction::ctx::{Ctx, HybridExtract};

/// Marks parameters read as one argument ([`FromArg`]).
pub struct ArgMarker;
/// Marks optional parameters (`Option<T>` of a [`FromArg`] type).
pub struct OptionalMarker;
/// Marks extractor parameters ([`HybridExtract`]).
pub struct ExtractMarker;
/// Marks parameters that name a Discord object (a user, a member or a
/// role), looked up by mention, ID or name; `Option` of one too.
#[cfg(feature = "cache")]
pub struct ObjectMarker;

/// A parameter of a prefix command. The compiler picks the one impl that
/// applies, which the macro cannot do from tokens.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a parameter of a `prefix` command",
    label = "not readable from a message",
    note = "a `prefix` command reads its options from the message text: use a type implementing \
            `FromArg` that is also a slash option (String, integers, f64, bool, UserId, \
            ChannelId, RoleId, MessageLink) or `Option` of one, `User`, `Member` or \
            `Role` (with the `cache` feature) or `Option` of one, or an extractor \
            implementing `HybridExtract`; channel objects, attachments, `#[derive(Args)]` \
            groups, modals and interaction-only extractors need an interaction"
)]
pub trait PrefixParam<M>: Sized {
    /// Reads the parameter for one use.
    ///
    /// # Errors
    ///
    /// A user error for text that does not parse; the extractor's error.
    fn prefix_read<'a>(ctx: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>>;
}

impl<T: FromArg + MaybeSend + 'static> PrefixParam<ArgMarker> for T {
    fn prefix_read<'a>(_: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>> {
        let value = args.parse::<T>().map_err(arg_error);
        Box::pin(async move { value })
    }
}

impl<T: FromArg + MaybeSend + 'static> PrefixParam<OptionalMarker> for Option<T> {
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

/// A parameter that takes the rest of the text (`#[option(rest)]`).
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't take the rest of a prefix command's text",
    label = "not readable from text",
    note = "`#[option(rest)]` needs a type implementing `FromArg`, such as `String`, \
            `CleanContent` (with the `cache` feature), or `Option` of one"
)]
pub trait PrefixRest<M>: Sized {
    /// Reads all the text that is left.
    ///
    /// # Errors
    ///
    /// A user error when nothing is left (for a required parameter) or the
    /// text does not parse.
    fn prefix_rest(ctx: &Ctx, args: &mut Args<'_>) -> Result<Self>;
}

impl<T: FromArg> PrefixRest<ArgMarker> for T {
    fn prefix_rest(_: &Ctx, args: &mut Args<'_>) -> Result<Self> {
        args.rest_as::<T>().map_err(arg_error)
    }
}

impl<T: FromArg> PrefixRest<OptionalMarker> for Option<T> {
    fn prefix_rest(_: &Ctx, args: &mut Args<'_>) -> Result<Self> {
        if args.is_empty() {
            return Ok(None);
        }
        args.rest_as::<T>().map(Some).map_err(arg_error)
    }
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
    Error::user(format!("{text}."))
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

numbers!(i8, i16, i32, i64, u8, u16, u32, u64, f64);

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
            return Err(Error::user(format!("`{name}` must be at least {min}.")));
        }
        if let Some(max) = max.filter(|max| number > *max) {
            return Err(Error::user(format!("`{name}` must be at most {max}.")));
        }
    }
    if let Some(length) = value.bound_length() {
        if let Some(min) = min_length.filter(|min| length < *min) {
            return Err(Error::user(format!(
                "`{name}` must be at least {min} characters long."
            )));
        }
        if let Some(max) = max_length.filter(|max| length > *max) {
            return Err(Error::user(format!(
                "`{name}` must be at most {max} characters long."
            )));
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

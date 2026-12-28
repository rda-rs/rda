//! How a command reads an option with `#[option(choices = [..])]`. Discord
//! offers only the listed values in a slash command; what is typed in a
//! message is checked here, with an answer that lists them. Not a public API:
//! the macro's generated code calls these.

use std::fmt;

use rda_model::format::join_fitting;
use rda_model::utils::args::{ArgErrorKind, Args, FromArg};

use super::param::arg_error;
use crate::error::{Error, Result};
use crate::interaction::command::OptionError;
use crate::texts::{self, Value};

/// How many characters of an error the list of choices takes: 25 choices of
/// 100 characters are longer than a message.
const LISTED_CHARS: usize = 1000;

/// A value that can be limited to a list.
pub trait Choices: Sized {
    /// The values as the list has them.
    type Listed: fmt::Display;

    /// The value of `listed` that this one is, as the list spells it;
    /// `None` when it is none of them.
    fn chosen(self, listed: &[Self::Listed]) -> Option<Self>;
}

impl Choices for String {
    type Listed = &'static str;

    /// In any case, as names are typed in a chat; the exact one first, for a
    /// list with both `a` and `A`.
    fn chosen(self, listed: &[&'static str]) -> Option<Self> {
        let typed = self.trim();
        let lowercase = typed.to_lowercase();
        let exact = listed.iter().find(|choice| **choice == typed);
        exact
            .or_else(|| {
                listed
                    .iter()
                    .find(|choice| choice.to_lowercase() == lowercase)
            })
            .map(|choice| (*choice).to_owned())
    }
}

macro_rules! numbers {
    ($($ty:ty),*) => {$(
        impl Choices for $ty {
            type Listed = Self;

            fn chosen(self, listed: &[Self]) -> Option<Self> {
                listed.contains(&self).then_some(self)
            }
        }
    )*};
}

numbers!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f64);

/// A missing value is fine.
impl<T: Choices> Choices for Option<T> {
    type Listed = T::Listed;

    fn chosen(self, listed: &[T::Listed]) -> Option<Self> {
        match self {
            Some(value) => value.chosen(listed).map(Some),
            None => Some(None),
        }
    }
}

/// `value` that Discord sent for the option `name`. The handler relies on
/// the list, so a value from an older registration of the command must not
/// reach it.
///
/// # Errors
///
/// The error for an outdated command when `listed` does not have it.
pub fn known_choice<T: Choices>(value: T, name: &str, listed: &[T::Listed]) -> Result<T> {
    value
        .chosen(listed)
        .ok_or_else(|| OptionError::new("is not one of the choices").into_error_of(name))
}

/// `value` that a user typed for the option `name`, as `listed` spells it.
///
/// # Errors
///
/// A user error with the allowed values when it is none of them.
pub fn check_choice<T: Choices>(value: T, name: &str, listed: &[T::Listed]) -> Result<T> {
    value
        .chosen(listed)
        .ok_or_else(|| not_a_choice(name, listed))
}

/// Reads the next argument as the required option `name`.
///
/// # Errors
///
/// A user error when nothing is left, and one with the allowed values for
/// anything else than one of them.
pub fn prefix_choice<T: FromArg + Choices>(
    args: &mut Args<'_>,
    name: &str,
    listed: &[T::Listed],
) -> Result<T> {
    match args.parse::<T>() {
        Ok(value) => check_choice(value, name, listed),
        // Better than "expected an integer", which most integers are not.
        Err(error)
            if matches!(
                error.kind(),
                ArgErrorKind::Invalid { .. } | ArgErrorKind::OutOfRange { .. }
            ) =>
        {
            Err(not_a_choice(name, listed))
        }
        Err(error) => Err(arg_error(error)),
    }
}

/// Reads the next argument as the option `name` that can be left out. Text
/// that is none of the values is left for the parameters after it.
///
/// # Errors
///
/// A user error with the allowed values when such text is left and the
/// option is the `last` one that takes any.
pub fn prefix_optional_choice<T: FromArg + Choices>(
    args: &mut Args<'_>,
    name: &str,
    listed: &[T::Listed],
    last: bool,
) -> Result<Option<T>> {
    let saved = args.clone();
    let value = args.optional::<T>().map_err(arg_error)?;
    if let Some(chosen) = value.and_then(|value| value.chosen(listed)) {
        return Ok(Some(chosen));
    }
    *args = saved;
    if last && !args.is_empty() {
        return Err(not_a_choice(name, listed));
    }
    Ok(None)
}

/// The user error that lists the values of the option `name`.
fn not_a_choice(name: &str, listed: &[impl fmt::Display]) -> Error {
    // A backtick in a value would end the code it is shown as.
    let shown = |choice: String| format!("`{}`", choice.replace('`', "'"));
    let choices = listed.iter().map(|choice| shown(choice.to_string()));
    let choices = join_fitting(choices, ", ", LISTED_CHARS, |left| format!("… (+{left})"));
    Error::user_text_with(
        texts::VALUE_NOT_A_CHOICE,
        &format!("`{name}` must be one of: {choices}."),
        vec![
            ("option", Value::Text(name.to_owned())),
            ("choices", Value::Text(choices)),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLORS: &[&str] = &["red", "Dark Blue"];

    #[test]
    fn a_typed_value_becomes_the_listed_one() {
        let mut args = Args::new("RED \"dark blue\" 5").unwrap();
        assert_eq!(
            prefix_choice::<String>(&mut args, "color", COLORS).unwrap(),
            "red"
        );
        assert_eq!(
            prefix_choice::<String>(&mut args, "color", COLORS).unwrap(),
            "Dark Blue"
        );
        assert_eq!(prefix_choice::<u8>(&mut args, "count", &[1, 5]).unwrap(), 5);
        assert!(args.is_empty());
        let both = "A".to_owned().chosen(&["a", "A"]);
        assert_eq!(both.as_deref(), Some("A"));
    }

    #[test]
    fn a_refused_value_lists_the_allowed_ones() {
        let error = |text: &str| {
            let mut args = Args::new(text).unwrap();
            prefix_choice::<f64>(&mut args, "factor", &[0.5, 2.0])
                .unwrap_err()
                .user_message()
                .map(str::to_owned)
        };
        let listed = Some("`factor` must be one of: `0.5`, `2`.".to_owned());
        assert_eq!(error("3"), listed);
        assert_eq!(error("two"), listed);
        let missing = error("").unwrap();
        assert!(missing.starts_with("Argument 1: missing"), "{missing}");
    }

    #[test]
    fn an_optional_value_leaves_other_text() {
        let mut args = Args::new("green light").unwrap();
        let read = prefix_optional_choice::<String>(&mut args, "color", COLORS, false);
        assert_eq!(read.unwrap(), None);
        assert_eq!(args.remaining(), "green light");
        let read = prefix_optional_choice::<String>(&mut args, "color", COLORS, true);
        assert!(read.unwrap_err().is_user());
        let mut args = Args::new("").unwrap();
        let read = prefix_optional_choice::<String>(&mut args, "color", COLORS, true);
        assert_eq!(read.unwrap(), None);
    }

    #[test]
    fn a_missing_value_passes_and_a_long_list_is_cut() {
        assert_eq!(check_choice(None::<u8>, "count", &[1, 5]).unwrap(), None);
        assert!(check_choice(Some(2_u8), "count", &[1, 5]).is_err());
        let long: Vec<String> = (0..25).map(|n| format!("{n:0>100}")).collect();
        let error = not_a_choice("name", &long);
        let text = error.user_message().unwrap();
        assert!(text.chars().count() < 1100, "{text}");
        assert!(text.contains("… (+"), "{text}");
    }
}

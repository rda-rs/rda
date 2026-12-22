//! [`PrefixArg`]: how one parameter of a prefix command is typed, for the
//! usage line of the built-in help.

use std::fmt;

/// One parameter of a prefix command as a user types it, for the usage
/// line the built-in help shows (`!ban <user> [reason...]`).
/// `#[command(prefix)]` fills these in from the parameters
/// ([`PrefixSpec::args`](super::PrefixSpec::args)); a hand-written
/// [`Command`](crate::interaction::command::Command) can list them too.
///
/// Its [`Display`](fmt::Display) form is the usage of the parameter:
///
/// | Parameter | Usage |
/// |---|---|
/// | required | `<name>` |
/// | optional (`Option<T>`, a default) | `[name]` |
/// | `#[option(rest)]` | `<name...>` or `[name...]` |
/// | `#[option(greedy)]` | `<name...>` |
/// | `#[option(flag)]` on a `bool` | `[--name]` |
/// | `#[option(flag)]` on another type | `--name <value>` or `[--name <value>]` |
/// | with a [hint](Self::hint) | `<name (hint)>` |
///
/// # Examples
///
/// ```
/// use rda::interaction::prefix::{PrefixArg, PrefixArgKind};
///
/// let user = PrefixArg::new("user", PrefixArgKind::One);
/// let reason = PrefixArg::new("reason", PrefixArgKind::Rest).optional();
/// let silent = PrefixArg::new("silent", PrefixArgKind::Flag);
/// let fields = PrefixArg::new("fields", PrefixArgKind::Rest).hint("key=value ...");
/// assert_eq!(user.to_string(), "<user>");
/// assert_eq!(reason.to_string(), "[reason...]");
/// assert_eq!(silent.to_string(), "[--silent]");
/// let days = PrefixArg::new("days", PrefixArgKind::ValueFlag).optional();
/// assert_eq!(days.to_string(), "[--days <value>]");
/// assert_eq!(fields.to_string(), "<fields (key=value ...)>");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PrefixArg {
    /// The parameter's name, as the help shows it.
    pub name: String,
    /// What the parameter is for; empty when unknown. The help lists it
    /// under the options.
    pub description: String,
    /// How much text the parameter takes.
    pub kind: PrefixArgKind,
    /// Whether the command needs it. A [flag](PrefixArgKind::Flag) never
    /// is.
    pub required: bool,
    /// How the value is typed when the name does not say it, such as
    /// `code block` or `key=value ...`.
    pub hint: Option<String>,
}

/// How much of a prefix command's text a [`PrefixArg`] takes.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PrefixArgKind {
    /// One argument (a word, or a quoted text).
    One,
    /// The rest of the text (`#[option(rest)]`).
    Rest,
    /// As many arguments as parse, at least one (`#[option(greedy)]`).
    Greedy,
    /// `--name` anywhere in the text, or nothing (`#[option(flag)]` on a
    /// `bool`).
    Flag,
    /// `--name value` anywhere in the text (`#[option(flag)]` on a type
    /// other than `bool`).
    ValueFlag,
}

impl PrefixArg {
    /// A required parameter `name` of `kind` (an optional one for a
    /// [flag](PrefixArgKind::Flag)), with no description or hint.
    pub fn new(name: impl Into<String>, kind: PrefixArgKind) -> Self {
        Self {
            name: name.into(),
            description: String::new(),
            kind,
            required: kind != PrefixArgKind::Flag,
            hint: None,
        }
    }

    /// Makes the parameter optional.
    #[must_use]
    pub fn optional(self) -> Self {
        self.required_if(false)
    }

    /// Makes the parameter required if `required` is true and optional if
    /// it is false. A flag stays optional.
    #[must_use]
    pub fn required_if(mut self, required: bool) -> Self {
        self.required = required && self.kind != PrefixArgKind::Flag;
        self
    }

    /// Sets the [`description`](Self#structfield.description).
    #[must_use]
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    /// Sets the [`hint`](Self#structfield.hint).
    #[must_use]
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// Sets the [`hint`](Self#structfield.hint) if there is one, for
    /// generated code.
    #[doc(hidden)]
    #[must_use]
    pub fn hint_if(self, hint: Option<&str>) -> Self {
        match hint {
            Some(hint) => self.hint(hint),
            None => self,
        }
    }
}

impl fmt::Display for PrefixArg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.kind == PrefixArgKind::Flag {
            return write!(f, "[--{}]", self.name);
        }
        if self.kind == PrefixArgKind::ValueFlag {
            let value = self.hint.as_deref().unwrap_or("value");
            return if self.required {
                write!(f, "--{} <{value}>", self.name)
            } else {
                write!(f, "[--{} <{value}>]", self.name)
            };
        }
        let (open, close) = if self.required {
            ('<', '>')
        } else {
            ('[', ']')
        };
        let many = matches!(self.kind, PrefixArgKind::Rest | PrefixArgKind::Greedy);
        match &self.hint {
            Some(hint) => write!(f, "{open}{} ({hint}){close}", self.name),
            None if many => write!(f, "{open}{}...{close}", self.name),
            None => write!(f, "{open}{}{close}", self.name),
        }
    }
}

//! Message builders shared by the request bodies that carry a message.
//!
//! [`Reply`] is one message that converts into each body an interaction
//! response can take (initial response, followup, edit, and component
//! update); [`component`] has the components it can carry, [`embed`] the
//! embeds, [`poll`] the poll it can carry, [`modal`] the popup forms, [`role`] the role
//! colors of role create and edit requests, [`upload`] the files a message
//! attaches, [`voice`] voice messages, and [`AllowedMentions`] who a
//! message may ping.

use std::fmt;

pub mod accessibility;
mod collapsible;
pub mod component;
mod data;
pub mod embed;
mod mentions;
pub mod modal;
mod overflow_menu;
pub mod poll;
mod reply;
pub mod role;
pub mod upload;
pub mod voice;

pub(crate) use self::data::image_type;
pub use self::data::{ImageData, SoundData};
pub use self::embed::Embed;
pub use self::mentions::AllowedMentions;
pub use self::reply::{KeptFile, Reply};

// discord: developers/interactions/receiving-and-responding.mdx and
// resources/webhook.mdx: interaction and webhook message content is up to
// 2000 characters, with up to 10 embeds.
/// The longest content of an interaction message.
pub const MAX_CONTENT_CHARS: usize = 2000;

/// The most embeds in one message.
pub const MAX_EMBEDS: usize = 10;

// discord: developers/resources/message.mdx, "Create Message": `sticker_ids`
// holds up to 3 stickers.
/// The most stickers in one message.
pub const MAX_STICKERS: usize = 3;

// discord: developers/resources/message.mdx, "Create Message": `nonce` has
// up to 25 characters.
/// The longest [nonce](Reply::nonce) of a message, in characters.
pub const MAX_NONCE_CHARS: usize = 25;

/// A message or component broke one of Discord's limits; found before
/// sending, so no invalid request reaches Discord.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ValidationError {
    /// Where, such as `components[0].components[2]`.
    pub path: String,
    /// What was over the limit.
    pub what: &'static str,
    /// The limit.
    pub limit: usize,
    /// The actual value.
    pub actual: usize,
    /// For a repeated custom ID, the ID.
    pub duplicate: Option<String>,
    /// For a message refused by the strict accessibility check, what is
    /// wrong (the numbers are then 0).
    pub accessibility: Option<accessibility::AccessibilityProblem>,
    /// Whether `what` is a rule broken rather than a count over a limit
    /// (the numbers are then 0).
    rule: bool,
}

/// What kind of rule a message or component broke, from
/// [`ValidationError::kind`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ValidationKind {
    /// Too many or too long: [`actual`](ValidationError::actual) is over
    /// [`limit`](ValidationError::limit).
    TooMany,
    /// Too few or too short, such as an empty title or a menu without
    /// options.
    TooFew,
    /// Not a count: [`what`](ValidationError::what) says what to change.
    Invalid,
    /// A custom ID or value is used twice; see
    /// [`duplicate`](field@ValidationError::duplicate).
    Duplicate,
    /// Refused by the strict accessibility check; see
    /// [`accessibility`](field@ValidationError::accessibility).
    Accessibility,
}

impl ValidationError {
    /// What kind of rule was broken, to tell cases apart in code.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::{Reply, ValidationKind};
    ///
    /// let error = Reply::new().content("x".repeat(2001)).validate().unwrap_err();
    /// assert_eq!(error.kind(), ValidationKind::TooMany);
    /// assert_eq!((error.actual, error.limit), (2001, 2000));
    /// ```
    pub fn kind(&self) -> ValidationKind {
        if self.accessibility.is_some() {
            ValidationKind::Accessibility
        } else if self.duplicate.is_some() {
            ValidationKind::Duplicate
        } else if self.rule {
            ValidationKind::Invalid
        } else if self.actual > self.limit {
            ValidationKind::TooMany
        } else {
            ValidationKind::TooFew
        }
    }

    pub(crate) fn new(
        path: impl Into<String>,
        what: &'static str,
        limit: usize,
        actual: usize,
    ) -> Self {
        Self {
            path: path.into(),
            what,
            limit,
            actual,
            duplicate: None,
            accessibility: None,
            rule: false,
        }
    }

    /// A broken rule that is not a count, described by `what` (a sentence
    /// that says what to do).
    pub(crate) fn invalid(path: impl Into<String>, what: &'static str) -> Self {
        Self {
            rule: true,
            ..Self::new(path, what, 0, 0)
        }
    }

    pub(crate) fn from_accessibility(issue: accessibility::AccessibilityIssue) -> Self {
        Self {
            accessibility: Some(issue.problem),
            ..Self::new(issue.path, "accessibility", 0, 0)
        }
    }

    pub(crate) fn duplicate(path: impl Into<String>, id: &str) -> Self {
        Self {
            duplicate: Some(id.to_owned()),
            ..Self::new(path, "unique custom_id", 0, 0)
        }
    }
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(problem) = self.accessibility {
            return write!(
                f,
                "{}: {} (strict accessibility checks are on)",
                self.path,
                problem.advice()
            );
        }
        if self.rule {
            return write!(f, "{}: {}", self.path, self.what);
        }
        match &self.duplicate {
            Some(id) => write!(
                f,
                "{}: custom_id `{id}` is used twice; custom IDs must be unique within a message \
                 or form",
                self.path
            ),
            // The names of counts with a minimum tell it: "answers (1 to 10)".
            None if self.kind() == ValidationKind::TooFew => write!(
                f,
                "{}: {} is {}, which is too few",
                self.path, self.what, self.actual
            ),
            None => write!(
                f,
                "{}: {} is {}, the limit is {}",
                self.path, self.what, self.actual, self.limit
            ),
        }
    }
}

impl std::error::Error for ValidationError {}

#[cfg(test)]
mod tests;

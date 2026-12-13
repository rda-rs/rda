//! Accessibility checks for outgoing messages.
//!
//! Screen readers read an image's alt text and a button's label aloud. An
//! image without alt text is announced as just "image", and a label made
//! only of emoji is read as the emoji's name (or skipped), so the user
//! cannot tell what the button does.
//!
//! [`Reply::accessibility_issues`](super::Reply::accessibility_issues)
//! lists these problems without sending anything.
//! [`Reply::validate_for`](super::Reply::validate_for) runs them with the
//! other checks before a message is sent: in debug builds each problem is
//! logged as a warning, and a client built with
//! [`HttpBuilder::strict_accessibility`](crate::client::HttpBuilder::strict_accessibility)
//! refuses the message instead.

use std::fmt;

/// What is wrong with a part of a message, for people using a screen
/// reader.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AccessibilityProblem {
    /// An image (an attached image file or a thumbnail) has no description,
    /// so a screen reader cannot say what it shows. Set one with
    /// [`Upload::description`](super::upload::Upload::description) or
    /// [`Thumbnail::description`](super::component::Thumbnail::description).
    MissingAltText,
    /// A button or select option label has no letters or digits, only
    /// emoji or symbols, so a screen reader cannot say what it does. Put a
    /// word in the label and keep the emoji with
    /// [`Button::emoji`](super::component::Button::emoji).
    EmojiOnlyLabel,
}

impl AccessibilityProblem {
    /// What to do about the problem, as one sentence for a log line.
    pub fn advice(self) -> &'static str {
        match self {
            Self::MissingAltText => {
                "the image has no description (alt text); add one so screen readers can describe it"
            }
            Self::EmojiOnlyLabel => {
                "the label has no words, only emoji or symbols; add a word so screen readers can say what it does"
            }
        }
    }
}

/// One accessibility problem in a message, and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AccessibilityIssue {
    /// Where, such as `files[0]` or `components[1].components[0]`.
    pub path: String,
    /// What is wrong.
    pub problem: AccessibilityProblem,
}

impl AccessibilityIssue {
    pub(crate) fn new(path: impl Into<String>, problem: AccessibilityProblem) -> Self {
        Self {
            path: path.into(),
            problem,
        }
    }
}

impl fmt::Display for AccessibilityIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.problem.advice())
    }
}

/// Whether a label would be read without meaning: it has characters, but
/// no letter or digit, and at least one of them is not ASCII (an emoji or
/// a symbol such as `★`). Plain ASCII punctuation such as `?` is left
/// alone, since it is often a deliberate short label.
pub(crate) fn emoji_only(label: &str) -> bool {
    let label = label.trim();
    !label.is_empty() && !label.chars().any(char::is_alphanumeric) && !label.is_ascii()
}

/// Whether a file name is an image (PNG, JPEG, GIF, WebP or AVIF), shown
/// inline by Discord clients.
// discord: developers/reference.mdx, "Image Formats" (the image formats);
// developers/resources/message.mdx, attachment `description` is the alt
// text for the file.
pub(crate) fn is_image(name: &str) -> bool {
    let Some((_, extension)) = name.rsplit_once('.') else {
        return false;
    };
    ["png", "jpg", "jpeg", "gif", "webp", "avif"]
        .iter()
        .any(|image| extension.eq_ignore_ascii_case(image))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_without_words_are_emoji_only() {
        assert!(emoji_only("👍"));
        assert!(emoji_only(" ⬅️ ➡️ "));
        assert!(emoji_only("★"));
        assert!(!emoji_only("👍 Like"));
        assert!(!emoji_only("Next"));
        assert!(!emoji_only("2"));
        assert!(!emoji_only("?"), "ASCII punctuation is left alone");
        assert!(!emoji_only(""));
    }

    #[test]
    fn image_files_are_recognised_by_extension() {
        assert!(is_image("chart.PNG"));
        assert!(is_image("photo.jpeg"));
        assert!(!is_image("log.txt"));
        assert!(!is_image("png"));
    }
}

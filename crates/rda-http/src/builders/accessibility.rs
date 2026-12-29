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
///
/// Every image Discord lets a message describe has its own variant, so
/// the [advice](Self::advice) can name the method that fixes it;
/// [`is_missing_alt_text`](Self::is_missing_alt_text) groups them. Images
/// Discord has no description field for (such as a file component or an
/// embed's author icon) are not reported.
///
/// New problems may be added in later releases, so a `match` on this enum
/// needs a `_` arm.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AccessibilityProblem {
    /// An attached image file (PNG, JPEG, GIF, WebP or AVIF, going by the
    /// file name) has no description, so a screen reader cannot say what
    /// it shows. Set one with
    /// [`Upload::description`](super::upload::Upload::description).
    /// Other files are not reported: Discord does not show them as
    /// images.
    ImageFileWithoutDescription,
    /// An embed's image has no alt text. Set the image as
    /// [`EmbedImage::new(url).description(text)`](super::embed::EmbedImage::description).
    EmbedImageWithoutAlt,
    /// An embed's thumbnail has no alt text. Set the thumbnail as
    /// [`EmbedImage::new(url).description(text)`](super::embed::EmbedImage::description).
    EmbedThumbnailWithoutAlt,
    /// A thumbnail component or a media gallery item (Components V2) has
    /// no description. Set one with
    /// [`Thumbnail::description`](super::component::Thumbnail::description)
    /// or [`MediaItem::description`](super::component::MediaItem::description).
    MediaWithoutDescription,
    /// The label of a button, a select option or a menu item has no letters or digits, only
    /// emoji or symbols, so a screen reader cannot say what it does. Put a
    /// word in the label and keep the emoji with
    /// [`Button::emoji`](super::component::Button::emoji).
    EmojiOnlyLabel,
}

impl AccessibilityProblem {
    /// What to do about the problem, as one sentence for a log line.
    pub fn advice(self) -> &'static str {
        match self {
            Self::ImageFileWithoutDescription => {
                "the image file has no description (alt text); add one with Upload::description so screen readers can describe it"
            }
            Self::EmbedImageWithoutAlt => {
                "the embed image has no alt text; set it with EmbedImage::description so screen readers can describe it"
            }
            Self::EmbedThumbnailWithoutAlt => {
                "the embed thumbnail has no alt text; set it with EmbedImage::description so screen readers can describe it"
            }
            Self::MediaWithoutDescription => {
                "the media has no description (alt text); add one with description() so screen readers can describe it"
            }
            Self::EmojiOnlyLabel => {
                "the label has no words, only emoji or symbols; add a word so screen readers can say what it does"
            }
        }
    }

    /// Whether the problem is an image without alt text, of any kind:
    /// an image file, an embed image or thumbnail, or a thumbnail
    /// component or media gallery item.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::accessibility::AccessibilityProblem;
    ///
    /// assert!(AccessibilityProblem::EmbedImageWithoutAlt.is_missing_alt_text());
    /// assert!(!AccessibilityProblem::EmojiOnlyLabel.is_missing_alt_text());
    /// ```
    pub fn is_missing_alt_text(self) -> bool {
        match self {
            Self::ImageFileWithoutDescription
            | Self::EmbedImageWithoutAlt
            | Self::EmbedThumbnailWithoutAlt
            | Self::MediaWithoutDescription => true,
            Self::EmojiOnlyLabel => false,
        }
    }
}

/// One accessibility problem in a message, and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AccessibilityIssue {
    /// Where, such as `attachments[0]` or `components[1].components[0]`.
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

/// Whether `alt` leaves an image undescribed: it is not set, or it is
/// empty or only whitespace, which a screen reader reads as nothing.
pub(crate) fn missing_alt(alt: Option<&str>) -> bool {
    alt.is_none_or(|alt| alt.trim().is_empty())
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
    fn blank_alt_text_counts_as_missing() {
        assert!(missing_alt(None));
        assert!(missing_alt(Some("")));
        assert!(missing_alt(Some("  \n")));
        assert!(!missing_alt(Some("A bar chart")));
    }

    #[test]
    fn every_image_problem_is_missing_alt_text() {
        for problem in [
            AccessibilityProblem::ImageFileWithoutDescription,
            AccessibilityProblem::EmbedImageWithoutAlt,
            AccessibilityProblem::EmbedThumbnailWithoutAlt,
            AccessibilityProblem::MediaWithoutDescription,
        ] {
            assert!(problem.is_missing_alt_text(), "{problem:?}");
        }
        assert!(!AccessibilityProblem::EmojiOnlyLabel.is_missing_alt_text());
    }

    #[test]
    fn image_files_are_recognised_by_extension() {
        assert!(is_image("chart.PNG"));
        assert!(is_image("photo.jpeg"));
        assert!(!is_image("log.txt"));
        assert!(!is_image("png"));
    }
}

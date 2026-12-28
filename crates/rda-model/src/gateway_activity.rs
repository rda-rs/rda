//! [`ActivityButton`], one button of a Rich Presence activity.

use super::Activity;
use crate::raw::RawValue;
use crate::str::Str;
use crate::unknown::UnknownValue;

impl Activity {
    /// The URL of the large image, such as the cover of the album a member
    /// listens to: an asset of the application, a picture from elsewhere
    /// through Discord's media proxy, or a picture of Spotify, Twitch or
    /// YouTube. `None` without a large image, and when the text in its place
    /// is none of these, as the user's program chooses it.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::gateway::Activity;
    ///
    /// let json = r#"{"name": "Song", "type": 2, "created_at": 1,
    ///     "assets": {"large_image": "mp:external/abc/https/example.com/cover.png"}}"#;
    /// let activity: Activity = serde_json::from_str(json).unwrap();
    /// assert_eq!(
    ///     activity.large_image_url().unwrap(),
    ///     "https://media.discordapp.net/external/abc/https/example.com/cover.png"
    /// );
    /// ```
    pub fn large_image_url(&self) -> Option<String> {
        let assets = self.assets.as_ref()?;
        crate::cdn::activity_image(self.application_id, assets.large_image.as_deref()?)
    }

    /// The URL of the small image in the corner of the large one; as
    /// [`large_image_url`](Self::large_image_url).
    pub fn small_image_url(&self) -> Option<String> {
        let assets = self.assets.as_ref()?;
        crate::cdn::activity_image(self.application_id, assets.small_image.as_deref()?)
    }
}

/// One custom button shown on a user's Rich Presence activity
/// ([`Activity::buttons`](super::Activity::buttons)).
///
/// Over the gateway a bot receives only the buttons' labels: Discord hides
/// the URLs they open. The URL appears only in the form a client sends when
/// it sets its own activity, so the type accepts both shapes, and keeps
/// anything else unchanged instead of failing the whole presence.
///
/// Serializing writes the shape that was read: a string for
/// [`Label`](Self::Label), a `{"label", "url"}` object for
/// [`Link`](Self::Link), and the original JSON for [`Unknown`](Self::Unknown).
///
/// # Examples
///
/// ```
/// use rda_model::gateway::ActivityButton;
///
/// let button: ActivityButton = serde_json::from_str(r#""Watch""#).unwrap();
/// assert_eq!(button.label(), Some("Watch"));
/// assert_eq!(button.url(), None);
///
/// let button: ActivityButton =
///     serde_json::from_str(r#"{"label": "Watch", "url": "https://example.com/"}"#).unwrap();
/// assert_eq!(button.url(), Some("https://example.com/"));
/// ```
// discord: discord-api-docs developers/events/gateway-events.mdx, "Activity
// Buttons" (received: labels; sent: label and url); discord-api-types
// payloads/v10/gateway.ts (`GatewayActivityButton[] | string[]`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum ActivityButton {
    /// A button of which only the text is known: the form every received
    /// activity uses.
    Label(Str),
    /// A button with its text and the URL it opens.
    Link {
        /// The text shown on the button.
        label: Str,
        /// The URL the button opens.
        url: Str,
    },
    /// A value of neither shape, kept as Discord sent it.
    Unknown(UnknownValue<RawValue>),
}

impl ActivityButton {
    /// The text shown on the button; `None` for an
    /// [`Unknown`](Self::Unknown) value.
    pub fn label(&self) -> Option<&str> {
        match self {
            Self::Label(label) | Self::Link { label, .. } => Some(label),
            Self::Unknown(_) => None,
        }
    }

    /// The URL the button opens; only a [`Link`](Self::Link) has one.
    pub fn url(&self) -> Option<&str> {
        match self {
            Self::Link { url, .. } => Some(url),
            Self::Label(_) | Self::Unknown(_) => None,
        }
    }

    /// Reads a button from any JSON value; never fails.
    fn from_raw(raw: RawValue) -> Self {
        match raw {
            RawValue::String(label) => Self::Label(label),
            RawValue::Object(ref entries) => {
                let text = |key: &str| {
                    entries
                        .iter()
                        .find(|(k, _)| k == key)
                        .and_then(|(_, value)| value.as_str())
                        .map(Str::from)
                };
                match (text("label"), text("url")) {
                    (Some(label), Some(url)) if entries.len() == 2 => Self::Link { label, url },
                    _ => Self::Unknown(UnknownValue::new(raw)),
                }
            }
            other => Self::Unknown(UnknownValue::new(other)),
        }
    }
}

impl serde_core::Serialize for ActivityButton {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde_core::ser::SerializeMap as _;
        match self {
            Self::Label(label) => serializer.serialize_str(label),
            Self::Link { label, url } => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("label", label)?;
                map.serialize_entry("url", url)?;
                map.end()
            }
            Self::Unknown(raw) => raw.get().serialize(serializer),
        }
    }
}

/// Never fails on a well-formed JSON value: a value of an unexpected shape
/// becomes [`ActivityButton::Unknown`].
impl<'de> serde_core::Deserialize<'de> for ActivityButton {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        RawValue::deserialize(deserializer).map(Self::from_raw)
    }
}

// Parsed by its `Deserialize` impl inside generated types; an `Unknown`
// value is counted as an unknown shape.
crate::de::plain_or_unknown!(ActivityButton => UnknownVariant);

#[cfg(test)]
mod tests {
    use super::*;

    fn read(json: &str) -> ActivityButton {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn reads_and_writes_both_documented_shapes() {
        let label = read(r#""Join""#);
        assert_eq!(label, ActivityButton::Label("Join".into()));
        assert_eq!(serde_json::to_string(&label).unwrap(), r#""Join""#);

        let json = r#"{"label":"Join","url":"https://example.com/join"}"#;
        let link = read(json);
        assert_eq!(link.label(), Some("Join"));
        assert_eq!(link.url(), Some("https://example.com/join"));
        assert_eq!(serde_json::to_string(&link).unwrap(), json);
    }

    #[test]
    fn keeps_other_values_unchanged() {
        for json in [
            "42",
            "null",
            r#"{"label":"Join"}"#,
            r#"{"label":"Join","url":"https://example.com/","style":1}"#,
        ] {
            let button = read(json);
            assert!(matches!(button, ActivityButton::Unknown(_)), "{json}");
            assert_eq!(button.label(), None);
            assert_eq!(serde_json::to_string(&button).unwrap(), json);
        }
    }
}

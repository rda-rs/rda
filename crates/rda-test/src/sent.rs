//! Typed views of what a bot sent: [`SentMessage`] and
//! [`SentComponent`], read from recorded request bodies.
//!
//! Tests usually check a few things about a message: its text, an embed's
//! title, the buttons it offers. [`SentMessage`] holds them as typed
//! fields, so a test does not dig through raw JSON. Get one from
//! [`MockDiscord::sent_messages`](crate::mock::MockDiscord::sent_messages)
//! (messages sent to channels), [`MockCall::message`] (any recorded
//! request), or `Response::sent` and `TestOutcome::last_reply` of the
//! test bot (`gateway` feature) for interaction answers.
//!
//! [`MockCall::message`]: crate::mock::MockCall::message

use bytes::Bytes;
use rda_model::component::MessageComponentType;
use rda_model::id::{ChannelId, MessageId};
use rda_model::message::MessageEmbed;
use serde_json::Value;

/// A message a bot sent, as Discord received it: the body of a create or
/// edit request (or of an interaction response that carries a message).
///
/// Fields the body left out are empty: `content` is `None`, `embeds` and
/// `components` are empty. An edit carries only what it changes.
///
/// # Examples
///
/// ```
/// use rda_test::sent::SentMessage;
///
/// let body = serde_json::json!({
///     "content": "Pick one",
///     "embeds": [{"title": "Poll"}],
///     "components": [{"type": 1, "components": [
///         {"type": 2, "style": 1, "label": "Yes", "custom_id": "vote:yes"},
///         {"type": 2, "style": 4, "label": "No", "custom_id": "vote:no"}
///     ]}]
/// });
/// let message = SentMessage::from_json(body);
/// assert_eq!(message.content.as_deref(), Some("Pick one"));
/// assert_eq!(message.embeds[0].title.as_deref(), Some("Poll"));
/// assert_eq!(message.custom_ids(), ["vote:yes", "vote:no"]);
/// assert_eq!(message.button("No").unwrap().custom_id.as_deref(), Some("vote:no"));
/// ```
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct SentMessage {
    /// The ID the message got, for a message the mock Discord accepted: a
    /// button on it is clicked with this ID. `None` for a request that was
    /// not answered with a message, and for the update of a component's own
    /// message.
    pub id: Option<MessageId>,
    /// The channel it was sent to, for a message sent with
    /// `POST /channels/{channel_id}/messages`; `None` for interaction
    /// answers and webhook messages, whose path names no channel.
    pub channel_id: Option<ChannelId>,
    /// The text, if the body set one.
    pub content: Option<String>,
    /// The embeds, in order. An embed the model cannot read is left out;
    /// [`body`](Self::body) still holds it.
    pub embeds: Vec<MessageEmbed>,
    /// The components, depth-first in display order, without the layout
    /// components that only group others (action rows, sections and
    /// containers): buttons, select menus, text displays, thumbnails,
    /// media galleries, files and separators. A section's accessory
    /// follows its texts.
    pub components: Vec<SentComponent>,
    /// The message flags as raw bits (`0` when unset); see
    /// [`ephemeral`](Self::ephemeral).
    pub flags: u64,
    /// The files sent with it, as `(file name, contents)`, in order.
    pub files: Vec<(String, Bytes)>,
    /// The whole JSON body, for anything else (`null` for none).
    pub body: Value,
}

impl SentMessage {
    /// Reads a message body. Never fails: what is missing or malformed is
    /// left empty.
    pub fn from_json(body: Value) -> Self {
        let content = body
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let embeds = body
            .get("embeds")
            .and_then(Value::as_array)
            .map(|embeds| {
                embeds
                    .iter()
                    .filter_map(|embed| serde_json::from_value(embed.clone()).ok())
                    .collect()
            })
            .unwrap_or_default();
        let mut components = Vec::new();
        if let Some(list) = body.get("components").and_then(Value::as_array) {
            for component in list {
                flatten(component, &mut components);
            }
        }
        let flags = body.get("flags").and_then(Value::as_u64).unwrap_or(0);
        Self {
            id: None,
            channel_id: None,
            content,
            embeds,
            components,
            flags,
            files: Vec::new(),
            body,
        }
    }

    /// Whether the message is ephemeral: only the user who used the
    /// command sees it.
    pub fn ephemeral(&self) -> bool {
        // discord: developers/resources/message.mdx, "Message Flags":
        // EPHEMERAL is 1 << 6.
        self.flags & (1 << 6) != 0
    }

    /// The custom IDs of the interactive components (buttons and menu items
    /// other than links, select menus), in display order.
    pub fn custom_ids(&self) -> Vec<&str> {
        self.components
            .iter()
            .filter_map(|component| component.custom_id.as_deref())
            .collect()
    }

    /// The first button labelled `label`.
    pub fn button(&self, label: &str) -> Option<&SentComponent> {
        self.components.iter().find(|component| {
            component.kind == MessageComponentType::Button
                && component.label.as_deref() == Some(label)
        })
    }

    /// The first item of an overflow menu labelled `label`.
    pub fn menu_item(&self, label: &str) -> Option<&SentComponent> {
        self.components.iter().find(|component| {
            component.kind == MessageComponentType::MenuActionItem
                && component.label.as_deref() == Some(label)
        })
    }

    /// The labels of the buttons, in display order.
    pub fn button_labels(&self) -> Vec<&str> {
        self.components
            .iter()
            .filter(|component| component.kind == MessageComponentType::Button)
            .filter_map(|component| component.label.as_deref())
            .collect()
    }

    /// The texts of the text display components, in display order (the
    /// text of a message with Components V2, which has no `content`).
    pub fn texts(&self) -> Vec<&str> {
        self.components
            .iter()
            .filter_map(|component| component.content.as_deref())
            .collect()
    }
}

/// One component of a [`SentMessage`]: the fields tests check most, and
/// the whole JSON object.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct SentComponent {
    /// What it is: a button, a select menu, a text display, ...
    pub kind: MessageComponentType,
    /// The custom ID of a button, menu item or select menu (not of a link).
    pub custom_id: Option<String>,
    /// The label of a button or menu item.
    pub label: Option<String>,
    /// The URL of a link button or link item.
    pub url: Option<String>,
    /// The text of a text display.
    pub content: Option<String>,
    /// Whether a button or select menu is disabled.
    pub disabled: bool,
    /// The whole JSON object, for anything else (such as a select menu's
    /// options or a button's style).
    pub raw: Value,
}

impl SentComponent {
    fn from_json(raw: &Value, kind: MessageComponentType) -> Self {
        let text = |key: &str| raw.get(key).and_then(Value::as_str).map(str::to_owned);
        Self {
            kind,
            custom_id: text("custom_id"),
            label: text("label"),
            url: text("url"),
            content: text("content"),
            disabled: raw
                .get("disabled")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            raw: raw.clone(),
        }
    }
}

/// Adds `component` (or, for a layout component, its children) to `out`.
fn flatten(component: &Value, out: &mut Vec<SentComponent>) {
    let Some(kind) = component.get("type").and_then(Value::as_i64) else {
        return;
    };
    let kind = MessageComponentType::from_value(kind);
    let list = |value: &Value, key: &str| {
        value
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let children = |out: &mut Vec<SentComponent>| {
        for child in list(component, "components") {
            flatten(&child, out);
        }
    };
    match kind {
        MessageComponentType::ActionRow | MessageComponentType::Container => children(out),
        MessageComponentType::Section => {
            children(out);
            if let Some(accessory) = component.get("accessory") {
                flatten(accessory, out);
            }
        }
        // The labels of groups and items are read from the component itself,
        // which comes before what it holds.
        MessageComponentType::OverflowMenu | MessageComponentType::Collapsible => {
            out.push(SentComponent::from_json(component, kind));
            let key = if kind == MessageComponentType::OverflowMenu {
                "groups"
            } else {
                "items"
            };
            for group in list(component, key) {
                for child in list(&group, "components") {
                    flatten(&child, out);
                }
            }
        }
        _ => out.push(SentComponent::from_json(component, kind)),
    }
}

/// The JSON body and the files of a request: a JSON body, or the
/// `payload_json` part and the file parts of a `multipart/form-data`
/// body.
pub(crate) fn read_body(headers: &http::HeaderMap, body: &[u8]) -> (Value, Vec<(String, Bytes)>) {
    let boundary = headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("multipart/form-data; boundary="));
    match boundary {
        Some(boundary) => read_multipart(body, boundary),
        None => (
            serde_json::from_slice(body).unwrap_or(Value::Null),
            Vec::new(),
        ),
    }
}

/// The `payload_json` and the files of a `multipart/form-data` body.
fn read_multipart(body: &[u8], boundary: &str) -> (Value, Vec<(String, Bytes)>) {
    let delimiter = format!("--{boundary}");
    let mut payload = Value::Null;
    let mut files = Vec::new();
    for part in split(body, delimiter.as_bytes()) {
        let Some(end) = find(part, b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&part[..end]);
        // Each part ends with the line break before the next delimiter.
        let data = part[end + 4..]
            .strip_suffix(b"\r\n")
            .unwrap_or(&part[end + 4..]);
        if head.contains(r#"name="payload_json""#) {
            payload = serde_json::from_slice(data).unwrap_or(Value::Null);
        } else if let Some(name) = head
            .split("filename=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
        {
            files.push((name.to_owned(), Bytes::copy_from_slice(data)));
        }
    }
    (payload, files)
}

/// The pieces of `haystack` between occurrences of `delimiter`.
fn split<'a>(mut haystack: &'a [u8], delimiter: &[u8]) -> Vec<&'a [u8]> {
    let mut pieces = Vec::new();
    while let Some(index) = find(haystack, delimiter) {
        pieces.push(&haystack[..index]);
        haystack = &haystack[index + delimiter.len()..];
    }
    pieces.push(haystack);
    pieces
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn components_are_flattened_in_display_order() {
        let message = SentMessage::from_json(json!({
            "flags": 32832,
            "components": [{"type": 17, "components": [
                {"type": 9, "components": [{"type": 10, "content": "Rules"}],
                 "accessory": {"type": 2, "style": 5, "label": "Read", "url": "https://example.com"}},
                {"type": 14},
                {"type": 1, "components": [
                    {"type": 3, "custom_id": "pick", "disabled": true, "options": []}
                ]}
            ]}]
        }));
        let kinds: Vec<_> = message.components.iter().map(|c| c.kind).collect();
        assert_eq!(
            kinds,
            [
                MessageComponentType::TextDisplay,
                MessageComponentType::Button,
                MessageComponentType::Separator,
                MessageComponentType::StringSelect,
            ]
        );
        assert_eq!(message.texts(), ["Rules"]);
        assert_eq!(message.button_labels(), ["Read"]);
        assert_eq!(
            message.button("Read").unwrap().url.as_deref(),
            Some("https://example.com")
        );
        assert_eq!(message.custom_ids(), ["pick"]);
        assert!(message.components[3].disabled);
        assert!(message.ephemeral());
        assert!(message.content.is_none());
    }

    #[test]
    fn menus_and_collapsibles_are_looked_into() {
        let message = SentMessage::from_json(json!({"components": [
            {"type": 24, "items": [{"label": "More", "components": [
                {"type": 10, "content": "Hidden"},
                {"type": 1, "components": [{"type": 25, "groups": [{"components": [
                    {"type": 26, "label": "Ban", "custom_id": "ban"}
                ]}]}]}
            ]}]}
        ]}));
        assert_eq!(message.texts(), ["Hidden"]);
        assert_eq!(message.custom_ids(), ["ban"]);
        assert!(message.menu_item("Ban").is_some());
        assert!(message.button("Ban").is_none());
        assert_eq!(
            message.components[0].kind,
            MessageComponentType::Collapsible
        );
    }

    #[test]
    fn missing_and_malformed_fields_are_empty() {
        let message = SentMessage::from_json(Value::Null);
        assert!(message.content.is_none() && message.embeds.is_empty());
        let message = SentMessage::from_json(json!({"embeds": "no", "components": [{"x": 1}]}));
        assert!(message.embeds.is_empty() && message.components.is_empty());
        assert!(!message.ephemeral());
    }
}

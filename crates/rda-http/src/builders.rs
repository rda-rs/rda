//! Message builders shared by the request bodies that carry a message.
//!
//! So far: [`Reply`], one message that converts into each body an
//! interaction response can take (initial response, followup, edit, and
//! component update).

use rda_model::raw::RawValue;
use rda_model::str::Str;

use crate::api::{
    IncomingWebhookInteractionRequest, IncomingWebhookRequestPartial,
    IncomingWebhookUpdateForInteractionCallbackRequestPartial, IncomingWebhookUpdateRequestPartial,
    MessageAllowedMentionsRequest, RichEmbed,
};

// discord: developers/resources/message.mdx, "Message Flags".
/// The `EPHEMERAL` message flag: only the user who triggered the interaction
/// sees the message.
pub const EPHEMERAL: i64 = 1 << 6;

/// A message to send in answer to an interaction: as the initial response,
/// a followup, an edit of an earlier response, or an update of the message
/// a component is on.
///
/// The same `Reply` converts into each of those request bodies with `From`,
/// so code that builds a message does not need to know which one it will
/// become. That is what lets a responder turn a reply into a followup or an
/// edit depending on what was sent before.
///
/// By default a reply pings nobody: no user, role or `@everyone` mention in
/// the content notifies anyone unless [`mentions`](Self::mentions) allows
/// it.
///
/// # Examples
///
/// ```
/// use rda_http::builders::Reply;
///
/// let reply = Reply::new().content("Saved.").ephemeral();
/// assert!(reply.is_ephemeral());
/// let from_text: Reply = "Saved.".into();
/// assert!(!from_text.is_ephemeral());
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
#[must_use]
pub struct Reply {
    content: Option<Str>,
    embeds: Vec<RichEmbed>,
    components: Vec<RawValue>,
    flags: i64,
    mentions: Option<MessageAllowedMentionsRequest>,
    tts: bool,
}

impl Reply {
    /// An empty reply.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the text of the message.
    pub fn content(mut self, content: impl Into<Str>) -> Self {
        self.content = Some(content.into());
        self
    }

    /// Adds an embed.
    pub fn embed(mut self, embed: RichEmbed) -> Self {
        self.embeds.push(embed);
        self
    }

    /// Adds a top-level component (an action row, or a layout component),
    /// as raw JSON.
    pub fn component(mut self, component: RawValue) -> Self {
        self.components.push(component);
        self
    }

    /// Makes the message visible only to the user who triggered the
    /// interaction.
    ///
    /// Visibility is fixed when a message is created: an edit cannot make a
    /// public message ephemeral or the other way around, so the flag is left
    /// out of edits.
    pub fn ephemeral(mut self) -> Self {
        self.flags |= EPHEMERAL;
        self
    }

    /// Whether the message is ephemeral.
    pub fn is_ephemeral(&self) -> bool {
        self.flags & EPHEMERAL != 0
    }

    /// Adds raw message `flags` (a bit set of Discord's message flags).
    pub fn flags(mut self, flags: i64) -> Self {
        self.flags |= flags;
        self
    }

    /// Sets who the message may ping, replacing the default of nobody.
    pub fn mentions(mut self, mentions: MessageAllowedMentionsRequest) -> Self {
        self.mentions = Some(mentions);
        self
    }

    /// Sends the message as text-to-speech.
    pub fn tts(mut self) -> Self {
        self.tts = true;
        self
    }

    /// The allowed mentions to send: the chosen ones, or nobody.
    fn allowed_mentions(&self) -> MessageAllowedMentionsRequest {
        self.mentions
            .clone()
            .unwrap_or_else(|| MessageAllowedMentionsRequest::new().parse([]))
    }
}

impl From<&str> for Reply {
    fn from(content: &str) -> Self {
        Self::new().content(content)
    }
}

impl From<String> for Reply {
    fn from(content: String) -> Self {
        Self::new().content(content)
    }
}

/// Applies the fields every message body shares. A macro because the
/// generated bodies are distinct types with same-named setters.
macro_rules! fill {
    ($body:expr, $reply:expr) => {{
        let reply = $reply;
        let mut body = $body.allowed_mentions(reply.allowed_mentions());
        if let Some(content) = reply.content {
            body = body.content(content);
        }
        if !reply.embeds.is_empty() {
            body = body.embeds(reply.embeds);
        }
        if !reply.components.is_empty() {
            body = body.components(reply.components);
        }
        body
    }};
}

impl From<Reply> for IncomingWebhookInteractionRequest {
    /// The data of an initial message response.
    fn from(reply: Reply) -> Self {
        let (flags, tts) = (reply.flags, reply.tts);
        let mut body = fill!(Self::new(), reply);
        if flags != 0 {
            body = body.flags(flags);
        }
        if tts {
            body = body.tts(true);
        }
        body
    }
}

impl From<Reply> for IncomingWebhookRequestPartial {
    /// A followup message.
    fn from(reply: Reply) -> Self {
        let (flags, tts) = (reply.flags, reply.tts);
        let mut body = fill!(Self::new(), reply);
        if flags != 0 {
            body = body.flags(flags);
        }
        if tts {
            body = body.tts(true);
        }
        body
    }
}

impl From<Reply> for IncomingWebhookUpdateRequestPartial {
    /// An edit of an earlier response: visibility and text-to-speech cannot
    /// change, so the ephemeral flag and `tts` are left out.
    fn from(reply: Reply) -> Self {
        let flags = reply.flags & !EPHEMERAL;
        let mut body = fill!(Self::new(), reply);
        if flags != 0 {
            body = body.flags(flags);
        }
        body
    }
}

impl From<Reply> for IncomingWebhookUpdateForInteractionCallbackRequestPartial {
    /// The data of an update of the message a component is on.
    fn from(reply: Reply) -> Self {
        let flags = reply.flags & !EPHEMERAL;
        let mut body = fill!(Self::new(), reply);
        if flags != 0 {
            body = body.flags(flags);
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(body: &impl serde_core::Serialize) -> String {
        serde_json::to_string(body).unwrap()
    }

    #[test]
    fn a_reply_converts_into_each_body_and_pings_nobody_by_default() {
        let reply = Reply::new().content("hi").ephemeral().tts();
        assert_eq!(
            json(&IncomingWebhookInteractionRequest::from(reply.clone())),
            r#"{"allowed_mentions":{"parse":[]},"content":"hi","flags":64,"tts":true}"#
        );
        assert_eq!(
            json(&IncomingWebhookRequestPartial::from(reply.clone())),
            r#"{"allowed_mentions":{"parse":[]},"content":"hi","flags":64,"tts":true}"#
        );
        assert_eq!(
            json(&IncomingWebhookUpdateRequestPartial::from(reply.clone())),
            r#"{"allowed_mentions":{"parse":[]},"content":"hi"}"#,
            "an edit cannot change visibility"
        );
        assert_eq!(
            json(&IncomingWebhookUpdateForInteractionCallbackRequestPartial::from(reply)),
            r#"{"allowed_mentions":{"parse":[]},"content":"hi"}"#
        );
    }
}

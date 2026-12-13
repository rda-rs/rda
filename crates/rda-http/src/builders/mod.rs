//! Message builders shared by the request bodies that carry a message.
//!
//! [`Reply`] is one message that converts into each body an interaction
//! response can take (initial response, followup, edit, and component
//! update); [`component`] has the components it can carry, and [`modal`]
//! the popup forms.

pub mod component;
pub mod modal;
pub mod upload;

use std::fmt;

use rda_model::raw::RawValue;

use self::component::Component;
use rda_model::format::Mention;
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

/// The `IS_COMPONENTS_V2` message flag: the message is laid out with
/// components only. [`Reply`] sets it by itself when a component needs it.
pub const IS_COMPONENTS_V2: i64 = 1 << 15;

// discord: developers/interactions/receiving-and-responding.mdx and
// resources/webhook.mdx: interaction and webhook message content is up to
// 2000 characters, with up to 10 embeds.
/// The longest content of an interaction message.
pub const MAX_CONTENT_CHARS: usize = 2000;
/// The most embeds in one message.
pub const MAX_EMBEDS: usize = 10;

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
}

impl ValidationError {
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
        match &self.duplicate {
            Some(id) => write!(
                f,
                "{}: custom_id `{id}` is used twice; custom IDs must be unique within a message",
                self.path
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
    components: Vec<Component>,
    /// Send `embeds` even when empty (set by `clear_embeds`).
    replace_embeds: bool,
    /// Send `components` even when empty (set by `clear_components`).
    replace_components: bool,
    flags: i64,
    mentions: Option<MessageAllowedMentionsRequest>,
    pings: Vec<Mention>,
    tts: bool,
    files: Vec<upload::Upload>,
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

    /// Attaches a file. Refer to it from an embed or component as
    /// `attachment://<name>` with [`Upload::name`](upload::Upload::name).
    pub fn file(mut self, file: upload::Upload) -> Self {
        self.files.push(file);
        self
    }

    /// The attached files.
    pub fn files(&self) -> &[upload::Upload] {
        &self.files
    }

    /// Removes and returns the attached files, for senders that put them
    /// into a multipart body ([`Request::files`](crate::request::Request::files))
    /// while the rest of the reply becomes the JSON part.
    pub fn take_files(&mut self) -> Vec<upload::Upload> {
        std::mem::take(&mut self.files)
    }

    /// Adds an embed.
    pub fn embed(mut self, embed: RichEmbed) -> Self {
        self.embeds.push(embed);
        self
    }

    /// Removes every embed from the message: drops the embeds added so far
    /// and makes the reply send an empty embed list, so an edit or a
    /// component update takes away the embeds the message has. Embeds
    /// added afterwards are sent instead, replacing the old ones.
    ///
    /// Without this an edit leaves the message's embeds alone unless the
    /// reply adds some: an empty list is not sent by default.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::api::IncomingWebhookUpdateRequestPartial;
    /// use rda_http::builders::Reply;
    ///
    /// let edit = IncomingWebhookUpdateRequestPartial::from(Reply::new().clear_embeds());
    /// let json = serde_json::to_string(&edit).unwrap();
    /// assert!(json.contains(r#""embeds":[]"#));
    /// ```
    pub fn clear_embeds(mut self) -> Self {
        self.embeds.clear();
        self.replace_embeds = true;
        self
    }

    /// Adds a top-level component: an action row, or with Components V2 a
    /// layout component such as a [`Container`](component::Container).
    /// Adding a Components V2 component makes the whole message V2, which
    /// rules out content and embeds.
    pub fn component(mut self, component: impl Into<Component>) -> Self {
        self.components.push(component.into());
        self
    }

    /// Removes every component from the message: drops the components
    /// added so far and makes the reply send an empty component list, so an
    /// edit or a component update takes away the buttons and menus the
    /// message has (for example once a vote has ended). Components added
    /// afterwards are sent instead, replacing the old ones.
    ///
    /// Without this an edit leaves the message's components alone unless
    /// the reply adds some: an empty list is not sent by default.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::api::IncomingWebhookUpdateRequestPartial;
    /// use rda_http::builders::Reply;
    ///
    /// let reply = Reply::new().content("The vote has ended.").clear_components();
    /// let edit = IncomingWebhookUpdateRequestPartial::from(reply);
    /// let json = serde_json::to_string(&edit).unwrap();
    /// assert!(json.contains(r#""components":[]"#));
    /// ```
    pub fn clear_components(mut self) -> Self {
        self.components.clear();
        self.replace_components = true;
        self
    }

    /// Whether the message uses Components V2.
    pub fn is_v2(&self) -> bool {
        self.flags & IS_COMPONENTS_V2 != 0 || self.components.iter().any(Component::is_v2)
    }

    /// Checks the message against Discord's limits, so a mistake fails here
    /// instead of as a rejected request.
    ///
    /// # Errors
    ///
    /// The first rule broken: content over 2000 characters, more than 10
    /// embeds, content or embeds in a Components V2 message, or a component
    /// rule (see [`component::validate`]).
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let Some(content) = &self.content {
            let chars = content.chars().count();
            if chars > MAX_CONTENT_CHARS {
                return Err(ValidationError::new(
                    "content",
                    "characters",
                    MAX_CONTENT_CHARS,
                    chars,
                ));
            }
        }
        if self.files.len() > upload::MAX_FILES {
            return Err(ValidationError::new(
                "attachments",
                "files",
                upload::MAX_FILES,
                self.files.len(),
            ));
        }
        for (index, file) in self.files.iter().enumerate() {
            if file.len() > upload::DEFAULT_FILE_LIMIT {
                return Err(ValidationError::new(
                    format!("attachments[{index}]"),
                    "bytes",
                    upload::DEFAULT_FILE_LIMIT,
                    file.len(),
                ));
            }
        }
        let total: usize = self.files.iter().map(upload::Upload::len).sum();
        if total > upload::MAX_REQUEST_BYTES {
            return Err(ValidationError::new(
                "attachments",
                "total bytes",
                upload::MAX_REQUEST_BYTES,
                total,
            ));
        }
        if self.embeds.len() > MAX_EMBEDS {
            return Err(ValidationError::new(
                "embeds",
                "embeds",
                MAX_EMBEDS,
                self.embeds.len(),
            ));
        }
        if self.is_v2() {
            if self.content.is_some() {
                return Err(ValidationError::new(
                    "content",
                    "content in a Components V2 message",
                    0,
                    1,
                ));
            }
            if !self.embeds.is_empty() {
                return Err(ValidationError::new(
                    "embeds",
                    "embeds in a Components V2 message",
                    0,
                    self.embeds.len(),
                ));
            }
        }
        component::validate(&self.components)
    }

    /// Whether the reply sets components (or clears them).
    pub(crate) fn has_components(&self) -> bool {
        self.replace_components || !self.components.is_empty()
    }

    /// The flags to send: the chosen ones, plus V2 when needed.
    pub(crate) fn effective_flags(&self) -> i64 {
        if self.is_v2() {
            self.flags | IS_COMPONENTS_V2
        } else {
            self.flags
        }
    }

    /// The components as raw JSON values, the form the request bodies take.
    fn raw_components(&self) -> Vec<RawValue> {
        self.components
            .iter()
            .map(|component| {
                use rda_model::json::FromJson as _;
                // Our own component types always serialize to valid JSON.
                let mut json = serde_json::to_vec(component).expect("a component serializes");
                RawValue::from_json(&mut json).expect("serialized JSON parses")
            })
            .collect()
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

    /// Lets the message ping `target`, a user or role mention such as
    /// `user_id.mention()`; everyone else stays unpinged. Put the mention in
    /// the content as well, since only mentions in the text notify anyone.
    /// A channel mention never pings and is ignored.
    ///
    /// When [`mentions`](Self::mentions) is set too, it decides alone and
    /// these targets are not added.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    /// use rda_model::id::UserId;
    ///
    /// let winner = UserId::new(80351110224678912).unwrap().mention();
    /// let reply = Reply::new()
    ///     .content(format!("{winner} won the raffle!"))
    ///     .ping(winner);
    /// # let _ = reply;
    /// ```
    pub fn ping(mut self, target: Mention) -> Self {
        if target.channel().is_none() && !self.pings.contains(&target) {
            self.pings.push(target);
        }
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

    /// The allowed mentions to send: the chosen ones, else the pinged
    /// targets, else nobody.
    fn allowed_mentions(&self) -> MessageAllowedMentionsRequest {
        if let Some(mentions) = &self.mentions {
            return mentions.clone();
        }
        let mut allowed = MessageAllowedMentionsRequest::new().parse([]);
        let users: Vec<_> = self
            .pings
            .iter()
            .filter_map(|ping| ping.user().map(|id| Some(id.cast())))
            .collect();
        let roles: Vec<_> = self
            .pings
            .iter()
            .filter_map(|ping| ping.role().map(Some))
            .collect();
        if !users.is_empty() {
            allowed = allowed.users(users);
        }
        if !roles.is_empty() {
            allowed = allowed.roles(roles);
        }
        allowed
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
        if reply.replace_components || !reply.components.is_empty() {
            body = body.components(reply.raw_components());
        }
        if let Some(content) = reply.content {
            body = body.content(content);
        }
        if reply.replace_embeds || !reply.embeds.is_empty() {
            body = body.embeds(reply.embeds);
        }
        body
    }};
}

impl From<Reply> for IncomingWebhookInteractionRequest {
    /// The data of an initial message response.
    fn from(reply: Reply) -> Self {
        let (flags, tts) = (reply.effective_flags(), reply.tts);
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
        let (flags, tts) = (reply.effective_flags(), reply.tts);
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

impl Reply {
    /// The body of a new channel message (`POST /channels/{id}/messages`).
    ///
    /// `reference` makes it a reply to that message. `ping_reply` lets the
    /// reply ping the replied-to message's author; it does not by default.
    /// Channel messages cannot be ephemeral, so that flag is left out.
    pub fn into_message(
        self,
        reference: Option<crate::api::MessageReferenceRequest>,
        ping_reply: bool,
    ) -> crate::api::MessageCreateRequest {
        let flags = self.effective_flags() & !EPHEMERAL;
        let tts = self.tts;
        let mentions = self.allowed_mentions();
        let mut body = fill!(crate::api::MessageCreateRequest::new(), self);
        if ping_reply {
            body = body.allowed_mentions(mentions.replied_user(true));
        }
        if let Some(reference) = reference {
            body = body.message_reference(reference);
        }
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
    /// change, so the ephemeral flag and `tts` are left out. An edit to
    /// Components V2 clears content, embeds and poll explicitly (sends them
    /// as `null`), which Discord requires when converting a message.
    fn from(reply: Reply) -> Self {
        let flags = reply.effective_flags() & !EPHEMERAL;
        let v2 = reply.is_v2();
        let mut body = fill!(Self::new(), reply);
        if v2 {
            body = body.clear_content().clear_embeds().clear_poll();
        }
        if flags != 0 {
            body = body.flags(flags);
        }
        body
    }
}

impl From<Reply> for crate::api::MessageEditRequestPartial {
    /// An edit of a channel message (`PATCH /channels/{id}/messages/{id}`):
    /// only what the reply sets changes. Channel messages cannot be
    /// ephemeral, so that flag is left out. An edit to Components V2 clears
    /// content and embeds explicitly, which Discord requires.
    fn from(reply: Reply) -> Self {
        let flags = reply.effective_flags() & !EPHEMERAL;
        let v2 = reply.is_v2();
        let mut body = fill!(Self::new(), reply);
        if v2 {
            body = body.clear_content().clear_embeds();
        }
        if flags != 0 {
            body = body.flags(flags);
        }
        body
    }
}

impl From<Reply> for IncomingWebhookUpdateForInteractionCallbackRequestPartial {
    /// The data of an update of the message a component is on.
    fn from(reply: Reply) -> Self {
        let flags = reply.effective_flags() & !EPHEMERAL;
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

    #[test]
    fn pings_allow_only_the_typed_targets() {
        use rda_model::id::{ChannelId, RoleId, UserId};
        let user = UserId::new(7).unwrap().mention();
        let role = RoleId::new(8).unwrap().mention();
        let reply = Reply::new()
            .content(format!("{user} {role}"))
            .ping(user)
            .ping(user)
            .ping(role)
            .ping(ChannelId::new(9).unwrap().mention());
        let json = serde_json::to_value(reply.allowed_mentions()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"parse": [], "users": ["7"], "roles": ["8"]})
        );
        let quiet = serde_json::to_value(Reply::new().allowed_mentions()).unwrap();
        assert_eq!(quiet, serde_json::json!({"parse": []}));
    }

    fn json(body: &impl serde_core::Serialize) -> String {
        serde_json::to_string(body).unwrap()
    }

    #[test]
    fn channel_messages_reply_without_pinging_by_default() {
        use crate::api::MessageReferenceRequest;
        use rda_model::id::Id;

        let reference = || Some(MessageReferenceRequest::new(Id::new(7).unwrap()));
        let body = Reply::from("hi")
            .ephemeral()
            .into_message(reference(), false);
        assert_eq!(
            serde_json::to_string(&body).unwrap(),
            r#"{"allowed_mentions":{"parse":[]},"content":"hi","message_reference":{"message_id":"7"}}"#
        );
        let body = Reply::from("hi").into_message(reference(), true);
        assert!(
            serde_json::to_string(&body)
                .unwrap()
                .contains(r#""allowed_mentions":{"parse":[],"replied_user":true}"#)
        );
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

    #[test]
    fn cleared_components_and_embeds_are_sent_as_empty_lists() {
        use self::component::Button;

        let button = || Component::row([Button::primary("Yes", "vote:yes")]);
        let reply = Reply::new()
            .component(button())
            .embed(RichEmbed::new().title("Poll"))
            .clear_components()
            .clear_embeds();
        let expected = r#"{"allowed_mentions":{"parse":[]},"components":[],"embeds":[]}"#;
        assert_eq!(
            json(&IncomingWebhookUpdateRequestPartial::from(reply.clone())),
            expected
        );
        assert_eq!(
            json(&crate::api::MessageEditRequestPartial::from(reply.clone())),
            expected
        );
        assert_eq!(
            json(&IncomingWebhookUpdateForInteractionCallbackRequestPartial::from(reply)),
            expected
        );

        let replaced = Reply::new().clear_components().component(button());
        let body = json(&IncomingWebhookUpdateRequestPartial::from(replaced));
        assert!(body.contains(r#""components":[{"#), "{body}");

        let untouched = json(&IncomingWebhookUpdateRequestPartial::from(Reply::new()));
        assert_eq!(untouched, r#"{"allowed_mentions":{"parse":[]}}"#);
    }
}

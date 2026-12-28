//! Message builders shared by the request bodies that carry a message.
//!
//! [`Reply`] is one message that converts into each body an interaction
//! response can take (initial response, followup, edit, and component
//! update); [`component`] has the components it can carry, [`embed`] the
//! embeds, [`poll`] the poll it can carry, [`modal`] the popup forms, [`role`] the role
//! colors of role create and edit requests, [`upload`] the files a message
//! attaches, [`voice`] voice messages, and [`AllowedMentions`] who a
//! message may ping.

pub mod accessibility;
mod collapsible;
pub mod component;
mod data;
pub mod embed;
mod mentions;
pub mod modal;
mod overflow_menu;
pub mod poll;
pub mod role;
pub mod upload;
pub mod voice;

use std::fmt;

pub(crate) use self::data::image_type;
pub use self::data::{ImageData, SoundData};
pub use self::mentions::AllowedMentions;

pub use self::embed::Embed;

use self::component::{Button, Component, Select};
use rda_model::format::Mention;
use rda_model::id::{AttachmentId, StickerId};
use rda_model::message::{MessageFlags, Nonce};
use rda_model::str::Str;

use crate::api::{
    CreateMessageInteractionCallbackData, CreateWebhookMessageRequest,
    CustomClientThemeShareRequest, MessageAllowedMentionsRequest, MessageAttachmentRequest,
    RichEmbed, UpdateMessageInteractionCallbackData, UpdateWebhookMessageRequest,
};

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

// discord: discord-api-spec openapi.json, `CustomClientThemeShareRequest`:
// `colors` has 1 to 5 items, `gradient_angle` is 0 to 360 and `base_mix` 0
// to 100.
/// The most colors in a shared client theme.
const MAX_THEME_COLORS: usize = 5;
/// The largest gradient angle of a shared client theme, in degrees.
const MAX_THEME_ANGLE: i64 = 360;
/// The strongest mix of a shared client theme's colors.
const MAX_THEME_MIX: i64 = 100;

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

/// A file of an edited message that stays, with what changes about it; see
/// [`Reply::keep_file`]. An [`AttachmentId`] converts into one that stays as
/// it is.
// discord: developers/resources/message.mdx, "Attachment Request Structure":
// "you can optionally update the `description` and `is_spoiler` fields of
// existing attachments".
#[derive(Clone, Debug, PartialEq)]
#[must_use]
pub struct KeptFile {
    id: AttachmentId,
    description: Option<String>,
    spoiler: Option<bool>,
}

impl KeptFile {
    /// The file `id` of the message, from its `attachments`.
    pub fn new(id: AttachmentId) -> Self {
        Self {
            id,
            description: None,
            spoiler: None,
        }
    }

    /// Replaces the file's description (alt text), at most
    /// [`MAX_DESCRIPTION_CHARS`](upload::MAX_DESCRIPTION_CHARS) characters.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Hides the file behind a spoiler until it is clicked.
    pub fn spoiler(self) -> Self {
        self.spoiler_if(true)
    }

    /// [`spoiler`](Self::spoiler) if `condition` is true; with `false`, a
    /// hidden file is shown openly again. Without either call the file stays
    /// as it is.
    pub fn spoiler_if(mut self, condition: bool) -> Self {
        self.spoiler = Some(condition);
        self
    }

    fn into_request(self) -> MessageAttachmentRequest {
        let mut file = MessageAttachmentRequest::new(self.id);
        if let Some(description) = self.description {
            file = file.description(description);
        }
        if let Some(spoiler) = self.spoiler {
            file = file.is_spoiler(spoiler);
        }
        file
    }
}

impl From<AttachmentId> for KeptFile {
    fn from(id: AttachmentId) -> Self {
        Self::new(id)
    }
}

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
    flags: MessageFlags,
    mentions: Option<AllowedMentions>,
    pings: Vec<Mention>,
    tts: bool,
    files: Vec<upload::Upload>,
    /// The files of the edited message that stay (set by `clear_files` and
    /// `keep_file`); `None` when the reply does not say.
    kept_files: Option<Vec<KeptFile>>,
    poll: Option<poll::Poll>,
    stickers: Vec<StickerId>,
    theme: Option<Box<CustomClientThemeShareRequest>>,
    nonce: Option<Str>,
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
    ///
    /// A Components V2 message shows a file only where a component refers to
    /// it: add a [`FileDisplay`](component::FileDisplay), a
    /// [`MediaGallery`](component::MediaGallery) or a
    /// [`Thumbnail`](component::Thumbnail). In debug builds a new message
    /// that forgets this, or refers to a file it does not have, logs a
    /// warning.
    ///
    /// In an edit, new files replace every file the message has; name the
    /// ones that stay with [`keep_file`](Self::keep_file).
    pub fn file(mut self, file: upload::Upload) -> Self {
        self.files.push(file);
        self
    }

    /// The files attached so far.
    pub fn attached_files(&self) -> &[upload::Upload] {
        &self.files
    }

    /// Removes and returns the attached files, for senders that put them
    /// into a multipart body ([`Request::files`](crate::request::Request::files))
    /// while the rest of the reply becomes the JSON part.
    pub fn take_files(&mut self) -> Vec<upload::Upload> {
        std::mem::take(&mut self.files)
    }

    /// Removes every file from the message: drops the files attached so
    /// far and makes an edit or a component update with this reply take
    /// away the files the message has. Files attached afterwards are sent
    /// instead, and [`keep_file`](Self::keep_file) after it names files
    /// that stay.
    ///
    /// Without this an edit leaves the message's files alone unless the
    /// reply attaches some or keeps some. A new message has no earlier
    /// files, so there it only drops the ones attached so far.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::api::UpdateWebhookMessageRequest;
    /// use rda_http::builders::Reply;
    ///
    /// let reply = Reply::new().content("The chart is out of date.").clear_files();
    /// let edit = UpdateWebhookMessageRequest::from(reply);
    /// let json = serde_json::to_string(&edit).unwrap();
    /// assert!(json.contains(r#""attachments":[]"#));
    /// ```
    // discord: developers/resources/message.mdx, "Edit Message": the
    // `attachments` array lists every file that stays, old and new.
    pub fn clear_files(mut self) -> Self {
        self.files.clear();
        self.kept_files = Some(Vec::new());
        self
    }

    /// Keeps the file `id` of the message that an edit or a component
    /// update with this reply changes; call it once for each file that
    /// stays. Files of the message that are not kept are removed, whether
    /// or not the reply [attaches](Self::file) new ones, which go behind
    /// the kept ones. The IDs are in the message's `attachments`.
    ///
    /// To remove every file use [`clear_files`](Self::clear_files); to
    /// leave the files as they are, call neither. A new message has no
    /// earlier files, so there it changes nothing.
    ///
    /// # Examples
    ///
    /// A log that gets one more screenshot and keeps the earlier ones:
    ///
    /// ```
    /// use rda_http::builders::Reply;
    /// use rda_http::builders::upload::Upload;
    /// use rda_model::message::Message;
    ///
    /// fn with_screenshot(log: &Message, image: Vec<u8>) -> Reply {
    ///     log.attachments
    ///         .iter()
    ///         .fold(Reply::new(), |reply, file| reply.keep_file(file.id))
    ///         .file(Upload::bytes("screenshot.png", image))
    /// }
    /// ```
    ///
    /// A [`KeptFile`] changes a file that stays, for example to hide it:
    ///
    /// ```
    /// use rda_http::builders::{KeptFile, Reply};
    /// use rda_model::id::AttachmentId;
    ///
    /// fn hide(file: AttachmentId) -> Reply {
    ///     Reply::new().keep_file(KeptFile::new(file).spoiler())
    /// }
    /// ```
    pub fn keep_file(mut self, file: impl Into<KeptFile>) -> Self {
        let file = file.into();
        let kept = self.kept_files.get_or_insert_default();
        match kept.iter_mut().find(|kept| kept.id == file.id) {
            Some(kept) => *kept = file,
            None => kept.push(file),
        }
        self
    }

    /// The `attachments` of an edit body: the kept files, or `None` when
    /// the reply does not say which stay. New files join the list when the
    /// body becomes a multipart one.
    fn take_kept_files(&mut self) -> Option<Vec<MessageAttachmentRequest>> {
        let kept = self.kept_files.take()?;
        Some(kept.into_iter().map(KeptFile::into_request).collect())
    }

    /// Attaches a poll to the message, replacing any poll set before. A
    /// message can carry content, embeds and files besides the poll, but
    /// not Components V2.
    ///
    /// A poll can only come with a new message: the initial response, a
    /// followup, a channel message, or the edit that fills in a deferred
    /// response. It cannot be added to a message that was already sent,
    /// so [`validate_edit`](Self::validate_edit) rejects it, and the edit
    /// bodies of sent messages leave it out. In a server, sending a poll
    /// needs the Send Polls permission.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    /// use rda_http::builders::poll::Poll;
    ///
    /// let reply = Reply::new()
    ///     .content("Movie night!")
    ///     .poll(Poll::new("Which film?").answer("Alien").answer("Arrival"));
    /// assert!(reply.has_poll());
    /// ```
    pub fn poll(mut self, poll: poll::Poll) -> Self {
        self.poll = Some(poll);
        self
    }

    /// Whether the message carries a poll.
    pub fn has_poll(&self) -> bool {
        self.poll.is_some()
    }

    /// Shares a client theme: people who see the message can try it and take it
    /// over. A message can consist of the theme alone. It has 1 to 5 colors,
    /// an angle of 0 to 360 and a mix of 0 to 100, which
    /// [`validate`](Self::validate) checks.
    ///
    /// Only new channel messages carry a theme. Answers to interactions,
    /// webhook messages and forum posts leave it out (an answer or a webhook
    /// message that has nothing else is refused), an edit cannot add one
    /// ([`validate_edit`](Self::validate_edit) reports it), and neither can a
    /// Components V2 message have one.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::api::CustomClientThemeShareRequest;
    /// use rda_http::builders::Reply;
    /// use rda_model::color::Color;
    ///
    /// let colors = [Color::new(0x58_65F2), Color::new(0xE5_58F2)];
    /// let sunset = CustomClientThemeShareRequest::new(58, colors, 0);
    /// let reply = Reply::new().shared_client_theme(sunset);
    /// assert!(reply.validate_new().is_ok());
    /// ```
    // discord: developers/resources/message.mdx, "Create Message" and "Shared
    // Client Theme Object".
    pub fn shared_client_theme(mut self, theme: CustomClientThemeShareRequest) -> Self {
        self.theme = Some(Box::new(theme));
        self
    }

    /// Adds a sticker to the message: a guild sticker the bot can use (one
    /// of the guild's own, in that guild) or a standard sticker. A message
    /// holds up to [`MAX_STICKERS`], and may consist of stickers alone.
    ///
    /// Only new channel messages carry stickers: messages sent to a
    /// channel or a user, replies to a received message, and the first
    /// message of a forum post. Interaction responses, followups and
    /// webhook messages have no place for them, so those bodies leave the
    /// stickers out, and a reply of stickers alone is refused there
    /// ([`validate_response_for`](Self::validate_response_for)); an edit
    /// cannot add any, so
    /// [`validate_edit`](Self::validate_edit) rejects them. A Components
    /// V2 message cannot carry stickers either.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    /// use rda_model::id::StickerId;
    ///
    /// let wave = StickerId::new(749054660769218631).unwrap();
    /// let reply = Reply::new().content("Welcome aboard!").sticker(wave);
    /// assert_eq!(reply.sticker_ids(), [wave]);
    /// reply.validate().unwrap();
    /// ```
    pub fn sticker(mut self, sticker: StickerId) -> Self {
        self.stickers.push(sticker);
        self
    }

    /// Adds every sticker of `stickers`, in order; see
    /// [`sticker`](Self::sticker).
    pub fn stickers(mut self, stickers: impl IntoIterator<Item = StickerId>) -> Self {
        self.stickers.extend(stickers);
        self
    }

    /// The stickers added with [`sticker`](Self::sticker) and
    /// [`stickers`](Self::stickers).
    pub fn sticker_ids(&self) -> &[StickerId] {
        &self.stickers
    }

    /// Gives a new channel message a `nonce`, a name of up to
    /// [`MAX_NONCE_CHARS`] characters that makes it safe to send twice:
    /// when the bot already sent a message with the same nonce in the past
    /// few minutes, Discord creates nothing and answers with that earlier
    /// message.
    ///
    /// Use it for messages sent by work that may run again, such as a
    /// background job that stops between sending and saving. The nonce
    /// must be the same each time, so make it from what the message is
    /// about (`format!("reminder-{id}")`) and never from the time or a
    /// random number; a job context makes one with `idempotency_nonce`.
    /// Different messages need different nonces: the second one would not
    /// be sent, whatever its text.
    ///
    /// The message helpers of RDA also try such a message again after a
    /// network error or a server error. For that they give a message without
    /// a nonce a [random one](Self::random_nonce), which does nothing for
    /// work that runs again (see
    /// [`HttpBuilder::message_nonces`](crate::client::HttpBuilder::message_nonces)).
    ///
    /// Discord remembers a nonce only for a few minutes. Work that runs
    /// again after an hour sends its message again, so save what was sent
    /// where that matters.
    ///
    /// Only new channel messages have a nonce: messages sent to a channel
    /// or a user and replies to a message. Interaction responses,
    /// followups, webhook messages, forum posts and edits leave it out.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    ///
    /// let reply = Reply::new().content("Time to stretch!").nonce("reminder-1042");
    /// let json = serde_json::to_string(&reply.into_message(None, false)).unwrap();
    /// assert!(json.contains(r#""nonce":"reminder-1042""#));
    /// assert!(json.contains(r#""enforce_nonce":true"#));
    /// ```
    // discord: developers/resources/message.mdx, "Create Message", `nonce`
    // and `enforce_nonce`: "checked for uniqueness in the past few minutes";
    // the earlier message is returned.
    pub fn nonce(mut self, nonce: impl Into<Str>) -> Self {
        self.nonce = Some(nonce.into());
        self
    }

    /// Whether the message has a [`nonce`](Self::nonce), so that sending it
    /// twice creates it once.
    pub fn has_nonce(&self) -> bool {
        self.nonce.is_some()
    }

    /// Gives the message a random [`nonce`](Self::nonce) unless it has one,
    /// so that this one send can be repeated after a network error without
    /// posting the message twice.
    ///
    /// The message helpers of RDA do this themselves. Use it with
    /// [`create_message`](crate::client::Api::create_message) and
    /// [`idempotent`](crate::request::Request::idempotent). Sending a clone
    /// of the result as another message does not work: Discord takes it for
    /// the same one.
    ///
    /// Does nothing on wasm32, which has no source of random numbers of its
    /// own.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    ///
    /// let first = Reply::new().content("Hello!").random_nonce();
    /// let second = Reply::new().content("Hello!").random_nonce();
    /// assert!(first.has_nonce());
    /// assert_ne!(first, second);
    /// ```
    pub fn random_nonce(self) -> Self {
        if self.has_nonce() || cfg!(target_arch = "wasm32") {
            return self;
        }
        use std::hash::BuildHasher as _;
        // Every `RandomState` has keys of its own.
        let random = std::hash::RandomState::new().hash_one(0x6e6f_6e63_u64);
        self.nonce(format!("{random:016x}"))
    }

    /// Makes the message a voice message playing `voice`: attaches the
    /// recording as the message's only file, replacing files attached
    /// before, and adds the [`MessageFlags::IS_VOICE_MESSAGE`] flag.
    ///
    /// A voice message carries nothing else, so
    /// [`validate`](Self::validate) refuses it with text, embeds,
    /// components, a poll, stickers or more files; see
    /// [`VoiceMessage`](voice::VoiceMessage) for the rules and where voice
    /// messages can be sent.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    ///
    /// use rda_http::builders::Reply;
    /// use rda_http::builders::voice::VoiceMessage;
    ///
    /// # let (recording, samples): (Vec<u8>, Vec<u8>) = (vec![1; 64], vec![30; 32]);
    /// let voice = VoiceMessage::new(recording, Duration::from_secs(5), samples);
    /// let reply = Reply::new().voice_message(voice);
    /// assert_eq!(reply.attached_files().len(), 1);
    ///
    /// // Text is not allowed next to the recording.
    /// assert!(reply.content("Listen!").validate().is_err());
    /// ```
    pub fn voice_message(mut self, voice: voice::VoiceMessage) -> Self {
        self.files = vec![voice.into_upload()];
        self.flags |= MessageFlags::IS_VOICE_MESSAGE;
        self
    }

    /// Whether the message is a voice message: it has the
    /// [`MessageFlags::IS_VOICE_MESSAGE`] flag, usually from
    /// [`voice_message`](Self::voice_message).
    pub fn is_voice_message(&self) -> bool {
        self.flags.contains(MessageFlags::IS_VOICE_MESSAGE)
    }

    /// Checks the rules of a voice message: one recording with its
    /// metadata, and nothing else.
    // discord: developers/resources/message.mdx, "Voice Messages", and
    // topics/opcodes-and-status-codes.mdx, codes 50159 to 50161.
    fn validate_voice(&self) -> Result<(), ValidationError> {
        for (index, file) in self.files.iter().enumerate() {
            if let Some(voice) = file.voice_metadata() {
                voice.validate(&format!("attachments[{index}]"), file.len())?;
            }
        }
        if !self.is_voice_message() {
            return Ok(());
        }
        let one_recording = matches!(
            self.files.as_slice(),
            [recording] if recording.voice_metadata().is_some()
        );
        if !one_recording {
            return Err(ValidationError::invalid(
                "attachments",
                "a voice message has exactly one file, the recording; \
                 attach it with `Reply::voice_message`",
            ));
        }
        let extra = [
            (
                "content",
                self.content.as_ref().is_some_and(|text| !text.is_empty()),
            ),
            ("embeds", !self.embeds.is_empty()),
            ("components", !self.components.is_empty()),
            ("poll", self.poll.is_some()),
            ("sticker_ids", !self.stickers.is_empty()),
            ("shared_client_theme", self.theme.is_some()),
        ];
        if let Some((path, _)) = extra.into_iter().find(|(_, present)| *present) {
            return Err(ValidationError::invalid(
                path,
                "a voice message carries only its recording; send this in another message",
            ));
        }
        Ok(())
    }

    /// The custom IDs of the message's buttons, select menus and menu items,
    /// also of those inside rows and containers, in order. Raw components are
    /// not looked into.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    /// use rda_http::builders::component::{Button, Component};
    ///
    /// let vote = Reply::new().content("Tea?").component(Component::row([
    ///     Button::primary("Yes", "yes"),
    ///     Button::link("Why?", "https://example.com"),
    ///     Button::primary("No", "no"),
    /// ]));
    /// assert_eq!(vote.custom_ids(), ["yes", "no"]);
    /// ```
    pub fn custom_ids(&self) -> Vec<&str> {
        let mut ids = Vec::new();
        for component in &self.components {
            component.collect_custom_ids(&mut ids);
        }
        ids
    }

    /// Whether the message has nothing to show: no text (or only empty
    /// text), no embeds, no components, no files, no poll, no stickers and no
    /// theme. Discord
    /// refuses to send such a message, so builders that need a message,
    /// such as a forum post's first message, check this before sending.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    ///
    /// assert!(Reply::new().is_empty());
    /// assert!(Reply::new().content("").is_empty());
    /// assert!(!Reply::new().content("Hello").is_empty());
    /// ```
    pub fn is_empty(&self) -> bool {
        self.is_empty_as_response() && self.stickers.is_empty() && self.theme.is_none()
    }

    /// Whether nothing is left to show where stickers and a theme are left
    /// out: in an answer to an interaction and in a webhook message.
    fn is_empty_as_response(&self) -> bool {
        self.content
            .as_ref()
            .is_none_or(|content| content.is_empty())
            && self.embeds.is_empty()
            && self.components.is_empty()
            && self.files.is_empty()
            && self.poll.is_none()
    }

    /// Attaches every file of `files`, in order; see [`file`](Self::file).
    pub fn files(mut self, files: impl IntoIterator<Item = upload::Upload>) -> Self {
        self.files.extend(files);
        self
    }

    /// Adds every component of `components`, in order; see
    /// [`component`](Self::component).
    pub fn components<C: Into<Component>>(
        mut self,
        components: impl IntoIterator<Item = C>,
    ) -> Self {
        self.components
            .extend(components.into_iter().map(Into::into));
        self
    }

    /// Adds an embed: an [`Embed`] built part by part, or a
    /// [`RichEmbed`] request body. A message holds up to [`MAX_EMBEDS`];
    /// see [`embed`] for the limits on their texts.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::{Embed, Reply};
    ///
    /// let reply = Reply::new()
    ///     .content("Here are the numbers:")
    ///     .embed(Embed::new().title("Stats").inline_field("Members", "42"));
    /// reply.validate().unwrap();
    /// ```
    pub fn embed(mut self, embed: impl Into<RichEmbed>) -> Self {
        self.embeds.push(embed.into());
        self
    }

    /// Adds every embed of `embeds`, in order; see [`embed`](Self::embed).
    pub fn embeds<E: Into<RichEmbed>>(mut self, embeds: impl IntoIterator<Item = E>) -> Self {
        self.embeds.extend(embeds.into_iter().map(Into::into));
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
    /// use rda_http::api::UpdateWebhookMessageRequest;
    /// use rda_http::builders::Reply;
    ///
    /// let edit = UpdateWebhookMessageRequest::from(Reply::new().clear_embeds());
    /// let json = serde_json::to_string(&edit).unwrap();
    /// assert!(json.contains(r#""embeds":[]"#));
    /// ```
    pub fn clear_embeds(mut self) -> Self {
        self.embeds.clear();
        self.replace_embeds = true;
        self
    }

    /// Adds a top-level component: an action row (for buttons and menus,
    /// [`button`](Self::button), [`buttons`](Self::buttons) and
    /// [`select`](Self::select) make it), or with Components V2 a
    /// layout component such as a [`Container`](component::Container).
    /// Adding a Components V2 component makes the whole message V2, which
    /// rules out content and embeds.
    pub fn component(mut self, component: impl Into<Component>) -> Self {
        self.components.push(component.into());
        self
    }

    /// Adds a button to the message: in the row of buttons added just before it
    /// while that has room (a row holds five), else in a new row. A button
    /// that is on its own in a [`component`](Self::component) call has no row
    /// around it, and Discord rejects the message.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    /// use rda_http::builders::component::{Button, Select, SelectOption};
    ///
    /// let reply = Reply::new()
    ///     .content("Join the event?")
    ///     .button(Button::success("Join", "join"))
    ///     .button(Button::danger("Leave", "leave")) // next to the first
    ///     .select(Select::string("team").options([SelectOption::new("Red", "red")]));
    /// # let _ = reply;
    /// ```
    pub fn button(mut self, button: Button) -> Self {
        component::push_button(&mut self.components, button);
        self
    }

    /// Adds `buttons` in a row of their own, or in several when there are more
    /// than five.
    pub fn buttons(mut self, buttons: impl IntoIterator<Item = Button>) -> Self {
        component::push_buttons(&mut self.components, buttons);
        self
    }

    /// Adds a select menu, which has a row of its own.
    pub fn select(self, select: Select) -> Self {
        self.component(Component::row([select]))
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
    /// use rda_http::api::UpdateWebhookMessageRequest;
    /// use rda_http::builders::Reply;
    ///
    /// let reply = Reply::new().content("The vote has ended.").clear_components();
    /// let edit = UpdateWebhookMessageRequest::from(reply);
    /// let json = serde_json::to_string(&edit).unwrap();
    /// assert!(json.contains(r#""components":[]"#));
    /// ```
    pub fn clear_components(mut self) -> Self {
        self.components.clear();
        self.replace_components = true;
        self
    }

    /// A reply with the components a message has: to edit the message with
    /// one of them changed (see [`change_button`](Self::change_button)), or
    /// with all of them [grayed out](Self::disable_components).
    ///
    /// It holds the components only, so an edit leaves the text, the embeds
    /// and the files of the message as they are. See
    /// [the conversion](component::Component#impl-From<%26MessageComponent>-for-Component)
    /// for what is taken over.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    /// use rda_model::message::Message;
    ///
    /// // The answer to a click on a "Take" button.
    /// fn taken(message: &Message, by: &str) -> Reply {
    ///     Reply::components_of(message)
    ///         .change_button("take", |button| button.label(format!("Taken by {by}")).disabled())
    /// }
    /// # let _ = taken;
    /// ```
    pub fn components_of(message: &rda_model::message::Message) -> Self {
        let mut reply = Self::new();
        if message.flags.contains(MessageFlags::IS_COMPONENTS_V2) {
            reply = reply.flags(MessageFlags::IS_COMPONENTS_V2);
        }
        for component in &message.components {
            reply = reply.component(component::Component::from(component));
        }
        reply
    }

    /// Changes the button that sends `custom_id`, wherever in the reply it is:
    /// to gray out, rename or recolor one button of a message. Without such a
    /// button nothing changes.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    /// use rda_http::builders::component::{Button, Component};
    ///
    /// let reply = Reply::new()
    ///     .component(Component::row([Button::primary("Take", "take")]))
    ///     .change_button("take", Button::disabled);
    /// # let _ = reply;
    /// ```
    pub fn change_button(
        mut self,
        custom_id: &str,
        change: impl FnOnce(component::Button) -> component::Button,
    ) -> Self {
        let button = self
            .components
            .iter_mut()
            .find_map(|component| component.button_mut(custom_id));
        if let Some(button) = button {
            *button = change(button.clone());
        }
        self
    }

    /// Grays out every button, select menu and item of an overflow menu in
    /// the reply, so nobody can use them any more: for the last update of a
    /// message whose time is over.
    ///
    /// Buttons that open a link or a purchase and menu items that open a link
    /// stay usable, since they do not need the bot. An overflow menu still
    /// opens, since Discord grays out only its items.
    /// [Raw](component::Component::Raw) components stay as they are.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    /// use rda_http::builders::component::{Button, Component};
    ///
    /// let vote = Reply::new().component(Component::row([
    ///     Button::primary("Vote", "vote"),
    ///     Button::link("Rules", "https://example.com"),
    /// ]));
    /// let ended = Reply::new().component(Component::row([
    ///     Button::primary("Vote", "vote").disabled(),
    ///     Button::link("Rules", "https://example.com"),
    /// ]));
    /// assert_eq!(vote.disable_components(), ended);
    /// ```
    pub fn disable_components(mut self) -> Self {
        for component in &mut self.components {
            component.disable();
        }
        self
    }

    /// Makes an edit or component update with this reply replace the whole
    /// message instead of only the parts the reply sets: text, embeds and
    /// components the reply leaves unset are removed from the message
    /// rather than kept. Use it when one message shows different content
    /// over time, such as the pages of a paginated list, where a page
    /// without text must take away the text of the page before.
    ///
    /// It sends empty text when the reply has none, an empty embed list
    /// (as [`clear_embeds`](Self::clear_embeds) does, keeping the embeds
    /// added so far) and an empty component list (keeping the components
    /// added so far). Embeds and components added afterwards are sent as
    /// usual. A Components V2 reply carries no text or embeds, so only its
    /// components are replaced; call this after adding the components that
    /// make it V2. The poll is not affected, and neither are the files: they
    /// stay unless the reply attaches new ones or removes them with
    /// [`clear_files`](Self::clear_files).
    ///
    /// For a new message (an initial response, a followup, a channel
    /// message) it changes nothing visible: such a message has no earlier
    /// parts to remove.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::api::UpdateWebhookMessageRequest;
    /// use rda_http::builders::{Embed, Reply};
    ///
    /// let page = Reply::new().embed(Embed::new().title("Page 2")).replace_message();
    /// let edit = UpdateWebhookMessageRequest::from(page);
    /// let json = serde_json::to_string(&edit).unwrap();
    /// assert!(json.contains(r#""content":"""#), "the old text goes away");
    /// assert!(json.contains(r#""components":[]"#), "and so do old buttons");
    /// assert!(json.contains("Page 2"));
    /// ```
    pub fn replace_message(mut self) -> Self {
        if !self.is_v2() {
            if self.content.is_none() {
                self.content = Some(Str::from(""));
            }
            self.replace_embeds = true;
        }
        self.replace_components = true;
        self
    }

    /// Whether the message uses Components V2.
    pub fn is_v2(&self) -> bool {
        self.flags.contains(MessageFlags::IS_COMPONENTS_V2)
            || self.components.iter().any(Component::is_v2)
    }

    /// Checks the message against Discord's limits, so a mistake fails here
    /// instead of as a rejected request.
    ///
    /// # Errors
    ///
    /// The first rule broken: content over 2000 characters, more than
    /// [`MAX_FILES`](upload::MAX_FILES) files (the ones an edit
    /// [keeps](Self::keep_file) included) or more than
    /// [`MAX_REQUEST_BYTES`](upload::MAX_REQUEST_BYTES) in them, a file
    /// description over 1024 characters, more than 100 users or roles to
    /// ping, an empty [`nonce`](Self::nonce) or one over
    /// [`MAX_NONCE_CHARS`], more than 10
    /// embeds, an embed text over its limit or more than 6000 embed
    /// characters in all (see [`embed`]), more than [`MAX_STICKERS`]
    /// stickers, content, embeds, a poll or stickers in a Components V2
    /// message, a poll rule (see [`Poll::validate`](poll::Poll::validate)), a
    /// shared theme whose colors, angle or mix are out of range (see
    /// [`shared_client_theme`](Self::shared_client_theme)), a voice
    /// message rule (see [`VoiceMessage`](voice::VoiceMessage)), or a
    /// component rule (see [`component::validate_message`]).
    ///
    /// An empty message passes, since an edit may leave everything alone;
    /// see [`validate_new`](Self::validate_new). How large one file may be
    /// depends on the server's boosts or on the interaction, so Discord
    /// checks that.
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
        let files = self.files.len() + self.kept_files.as_ref().map_or(0, Vec::len);
        if files > upload::MAX_FILES {
            return Err(ValidationError::new(
                "attachments",
                "files",
                upload::MAX_FILES,
                files,
            ));
        }
        if let Some(nonce) = &self.nonce {
            let chars = nonce.chars().count();
            if chars == 0 {
                return Err(ValidationError::invalid(
                    "nonce",
                    "a nonce cannot be empty; leave it out or make it from what the message \
                     is about",
                ));
            }
            if chars > MAX_NONCE_CHARS {
                return Err(ValidationError::new(
                    "nonce",
                    "characters",
                    MAX_NONCE_CHARS,
                    chars,
                ));
            }
        }
        // discord: discord-api-spec openapi.json, MessageAttachmentRequest:
        // `description` and `title` have at most 1024 characters each. The
        // kept files come first in the list that is sent.
        let kept = self.kept_files.iter().flatten();
        let kept = kept.map(|file| (file.description.as_deref(), None));
        let new = self.files.iter();
        let new = new.map(|file| (file.description_text(), file.title_text()));
        for (index, (description, title)) in kept.chain(new).enumerate() {
            for (field, text, limit) in [
                ("description", description, upload::MAX_DESCRIPTION_CHARS),
                ("title", title, upload::MAX_TITLE_CHARS),
            ] {
                let chars = text.map_or(0, |text| text.chars().count());
                if chars > limit {
                    let path = format!("attachments[{index}].{field}");
                    return Err(ValidationError::new(path, "characters", limit, chars));
                }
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
        embed::validate_all(&self.embeds)?;
        self.validate_mentions()?;
        self.validate_voice()?;
        if self.stickers.len() > MAX_STICKERS {
            return Err(ValidationError::new(
                "sticker_ids",
                "stickers",
                MAX_STICKERS,
                self.stickers.len(),
            ));
        }
        if self.is_v2() {
            if !self.stickers.is_empty() {
                // discord: developers/resources/message.mdx, "Create
                // Message": with IS_COMPONENTS_V2, `sticker_ids` fails
                // with 400.
                return Err(ValidationError::invalid(
                    "sticker_ids",
                    "a Components V2 message cannot have stickers; send them in a message of \
                     their own",
                ));
            }
            if self.content.is_some() {
                return Err(ValidationError::invalid(
                    "content",
                    "a Components V2 message cannot have content; put the text into a text \
                     display (`Component::text`)",
                ));
            }
            if !self.embeds.is_empty() {
                return Err(ValidationError::invalid(
                    "embeds",
                    "a Components V2 message cannot have embeds; show the same in a \
                     container (`Container`)",
                ));
            }
            if self.poll.is_some() {
                // discord: developers/resources/message.mdx, "Create
                // Message": with IS_COMPONENTS_V2 a poll fails with 400.
                return Err(ValidationError::invalid(
                    "poll",
                    "a Components V2 message cannot have a poll; send it in a message of its \
                     own",
                ));
            }
            if self.theme.is_some() {
                return Err(ValidationError::invalid(
                    "shared_client_theme",
                    "a Components V2 message cannot have a theme; send it in a message of its \
                     own",
                ));
            }
        }
        if let Some(poll) = &self.poll {
            poll.validate()?;
        }
        self.validate_theme()?;
        component::validate_message(&self.components, self.is_v2())
    }

    /// Like [`validate`](Self::validate), for a new message, which must not
    /// be [empty](Self::is_empty).
    ///
    /// # Errors
    ///
    /// What [`validate`](Self::validate) finds, and an empty message.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    ///
    /// assert!(Reply::new().content("Hello").validate_new().is_ok());
    /// assert!(Reply::new().content("").validate_new().is_err());
    /// ```
    pub fn validate_new(&self) -> Result<(), ValidationError> {
        if self.is_empty() {
            return Err(ValidationError::invalid(
                "content",
                "the message is empty; give it text, an embed, a component, a file, a sticker \
                 or a poll",
            ));
        }
        self.validate()
    }

    /// Checks the colors, the angle and the mix of a shared theme.
    fn validate_theme(&self) -> Result<(), ValidationError> {
        let Some(theme) = &self.theme else {
            return Ok(());
        };
        // The body keeps its fields to itself, so this reads what it sends.
        let sent = serde_json::to_value(&**theme).unwrap_or_default();
        if let Some(colors) = sent["colors"].as_array()
            && !(1..=MAX_THEME_COLORS).contains(&colors.len())
        {
            return Err(ValidationError::new(
                "shared_client_theme.colors",
                "theme colors (1 to 5)",
                MAX_THEME_COLORS,
                colors.len(),
            ));
        }
        let outside = |field: &str, most: i64| {
            let value = sent[field].as_i64();
            value.is_some_and(|value| !(0..=most).contains(&value))
        };
        if outside("gradient_angle", MAX_THEME_ANGLE) {
            return Err(ValidationError::invalid(
                "shared_client_theme.gradient_angle",
                "the angle of a theme's colors is 0 to 360 degrees",
            ));
        }
        if outside("base_mix", MAX_THEME_MIX) {
            return Err(ValidationError::invalid(
                "shared_client_theme.base_mix",
                "a theme mixes its colors in with a strength of 0 to 100",
            ));
        }
        Ok(())
    }

    /// Checks how many users and roles the message may ping.
    // discord: developers/resources/message.mdx, "Allowed Mentions
    // Structure": `users` and `roles` hold at most 100 IDs.
    fn validate_mentions(&self) -> Result<(), ValidationError> {
        let (users, roles) = match &self.mentions {
            Some(mentions) => mentions.listed(),
            None => (
                self.pings
                    .iter()
                    .filter(|ping| ping.user().is_some())
                    .count(),
                self.pings
                    .iter()
                    .filter(|ping| ping.role().is_some())
                    .count(),
            ),
        };
        for (path, what, count) in [
            ("allowed_mentions.users", "users to ping", users),
            ("allowed_mentions.roles", "roles to ping", roles),
        ] {
            if count > mentions::MAX_LISTED {
                return Err(ValidationError::new(
                    path,
                    what,
                    mentions::MAX_LISTED,
                    count,
                ));
            }
        }
        Ok(())
    }

    /// Like [`validate`](Self::validate), for a reply that edits a message
    /// that was already sent: a channel message edit or a component
    /// update.
    ///
    /// # Errors
    ///
    /// What [`validate`](Self::validate) finds, and what an edit cannot
    /// carry: a poll, stickers, a theme or a voice message. Send those as a
    /// new message instead.
    pub fn validate_edit(&self) -> Result<(), ValidationError> {
        // discord: developers/resources/poll.mdx, "Poll Endpoints": a poll
        // message cannot be edited; resources/webhook.mdx, "Edit Webhook
        // Message": a poll can only be added to a deferred response.
        if self.poll.is_some() {
            return Err(ValidationError::invalid(
                "poll",
                "an edit cannot add or change a poll; send it as a new message",
            ));
        }
        // discord: developers/resources/message.mdx, "Edit Message": the
        // edit body has no `shared_client_theme` and no `sticker_ids`.
        if self.theme.is_some() {
            return Err(ValidationError::invalid(
                "shared_client_theme",
                "an edit cannot add a theme; send it as a new message",
            ));
        }
        if !self.stickers.is_empty() {
            return Err(ValidationError::invalid(
                "sticker_ids",
                "an edit cannot add stickers; send them as a new message",
            ));
        }
        // discord: developers/resources/message.mdx, "Voice Messages":
        // they cannot be edited (error 50162).
        let voice_file = self
            .files
            .iter()
            .any(|file| file.voice_metadata().is_some());
        if self.is_voice_message() || voice_file {
            return Err(ValidationError::invalid(
                "flags",
                "a voice message cannot be edited or made by an edit; send it as a new message",
            ));
        }
        self.validate()
    }

    /// The accessibility problems in the message, in message order:
    ///
    /// - attached image files without a description
    ///   ([`ImageFileWithoutDescription`](accessibility::AccessibilityProblem::ImageFileWithoutDescription),
    ///   path `attachments[i]`),
    /// - embed images and thumbnails without alt text
    ///   ([`EmbedImageWithoutAlt`](accessibility::AccessibilityProblem::EmbedImageWithoutAlt)
    ///   and
    ///   [`EmbedThumbnailWithoutAlt`](accessibility::AccessibilityProblem::EmbedThumbnailWithoutAlt),
    ///   paths `embeds[i].image` and `embeds[i].thumbnail`),
    /// - thumbnail components and media gallery items without a
    ///   description
    ///   ([`MediaWithoutDescription`](accessibility::AccessibilityProblem::MediaWithoutDescription)),
    /// - button or select option labels with only emoji
    ///   ([`EmojiOnlyLabel`](accessibility::AccessibilityProblem::EmojiOnlyLabel)).
    ///
    /// Alt text that is empty or only whitespace counts as missing. Nothing
    /// here breaks a Discord limit; see the [`accessibility`] module for
    /// why they matter.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::accessibility::AccessibilityProblem;
    /// use rda_http::builders::component::{Button, Component};
    /// use rda_http::builders::embed::EmbedImage;
    /// use rda_http::builders::upload::Upload;
    /// use rda_http::builders::{Embed, Reply};
    ///
    /// let reply = Reply::new()
    ///     .file(Upload::bytes("chart.png", vec![0u8; 4]))
    ///     .embed(
    ///         Embed::new()
    ///             .image(EmbedImage::new("https://example.com/map.png").description("A map of the event area"))
    ///             .thumbnail("https://example.com/logo.png"),
    ///     )
    ///     .component(Component::row([Button::primary("👍", "like")]));
    /// let issues = reply.accessibility_issues();
    /// assert_eq!(issues[0].path, "attachments[0]");
    /// assert_eq!(issues[0].problem, AccessibilityProblem::ImageFileWithoutDescription);
    /// assert_eq!(issues[1].path, "embeds[0].thumbnail");
    /// assert_eq!(issues[1].problem, AccessibilityProblem::EmbedThumbnailWithoutAlt);
    /// assert_eq!(issues[2].problem, AccessibilityProblem::EmojiOnlyLabel);
    /// assert_eq!(issues.len(), 3);
    /// ```
    pub fn accessibility_issues(&self) -> Vec<accessibility::AccessibilityIssue> {
        use accessibility::{AccessibilityIssue, AccessibilityProblem, missing_alt};

        let mut issues = Vec::new();
        for (index, file) in self.files.iter().enumerate() {
            if missing_alt(file.description_text()) && accessibility::is_image(file.name()) {
                issues.push(AccessibilityIssue::new(
                    format!("attachments[{index}]"),
                    AccessibilityProblem::ImageFileWithoutDescription,
                ));
            }
        }
        // discord: developers/resources/message.mdx, "Embed Image
        // Structure": `description` is the image's alt text; the spec's
        // `RichEmbedThumbnail` has the same `description` field.
        for (index, embed) in self.embeds.iter().enumerate() {
            let image = embed.image.as_ref();
            let thumbnail = embed.thumbnail.as_ref();
            for (key, alt, problem) in [
                (
                    "image",
                    image.map(|image| image.description.as_deref()),
                    AccessibilityProblem::EmbedImageWithoutAlt,
                ),
                (
                    "thumbnail",
                    thumbnail.map(|thumbnail| thumbnail.description.as_deref()),
                    AccessibilityProblem::EmbedThumbnailWithoutAlt,
                ),
            ] {
                if alt.is_some_and(missing_alt) {
                    issues.push(AccessibilityIssue::new(
                        format!("embeds[{index}].{key}"),
                        problem,
                    ));
                }
            }
        }
        component::accessibility(&self.components, &mut issues);
        issues
    }

    /// [`validate`](Self::validate), then the accessibility checks as
    /// `http` is set up for them: in debug builds each
    /// [accessibility issue](Self::accessibility_issues) is logged as a
    /// warning; with
    /// [`HttpBuilder::strict_accessibility`](crate::client::HttpBuilder::strict_accessibility)
    /// the first one refuses the message. Release builds without strict
    /// checks skip them.
    ///
    /// # Errors
    ///
    /// As [`validate`](Self::validate); with strict accessibility checks,
    /// also a [`ValidationError`] whose
    /// [`accessibility`](ValidationError::accessibility) says what is
    /// wrong.
    pub fn validate_for(&self, http: &crate::client::Http) -> Result<(), ValidationError> {
        self.validate()?;
        self.check_accessibility(http)
    }

    /// [`validate_new`](Self::validate_new), then the accessibility checks
    /// of [`validate_for`](Self::validate_for). This is what RDA's own send
    /// paths call before sending a new message.
    ///
    /// In debug builds it also logs a warning for an `attachment://` URL
    /// that names no attached [`file`](Self::file), and for a file that a
    /// Components V2 message does not show anywhere.
    ///
    /// # Errors
    ///
    /// As [`validate_for`](Self::validate_for), and an empty message.
    pub fn validate_new_for(&self, http: &crate::client::Http) -> Result<(), ValidationError> {
        self.validate_new()?;
        if cfg!(debug_assertions) {
            for (path, problem) in self.file_problems() {
                tracing::warn!(%path, "{problem}");
            }
        }
        self.check_accessibility(http)
    }

    /// [`validate_new_for`](Self::validate_new_for), for an answer to an
    /// interaction, a followup or a webhook message. These have no place for
    /// stickers and a shared theme: next to other parts they are left out,
    /// but a reply made of them alone would arrive empty, so it is refused.
    ///
    /// # Errors
    ///
    /// As [`validate_new_for`](Self::validate_new_for), and a reply that has
    /// nothing but stickers or a theme.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn run(http: rda_http::client::Http) {
    /// use rda_http::builders::Reply;
    /// use rda_model::id::StickerId;
    ///
    /// let wave = StickerId::new(749054660769218631).unwrap();
    /// let reply = Reply::new().sticker(wave);
    /// assert!(reply.validate_new_for(&http).is_ok());
    /// assert!(reply.validate_response_for(&http).is_err());
    /// # }
    /// ```
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Callback Data Structure", and developers/resources/
    // webhook.mdx, "Execute Webhook": the bodies have no `sticker_ids` and
    // no `shared_client_theme`.
    pub fn validate_response_for(&self, http: &crate::client::Http) -> Result<(), ValidationError> {
        if self.is_empty_as_response() {
            if !self.stickers.is_empty() {
                return Err(ValidationError::invalid(
                    "sticker_ids",
                    "an answer to an interaction or a webhook message cannot have stickers, and \
                     the reply has nothing else; add text, or send the stickers to the channel",
                ));
            }
            if self.theme.is_some() {
                return Err(ValidationError::invalid(
                    "shared_client_theme",
                    "an answer to an interaction or a webhook message cannot have a theme, and \
                     the reply has nothing else; add text, or send the theme to the channel",
                ));
            }
        }
        self.validate_new_for(http)
    }

    /// [`validate_edit`](Self::validate_edit), then the accessibility checks
    /// of [`validate_for`](Self::validate_for), for a reply that edits a
    /// message that was already sent.
    ///
    /// Only what the reply sets is checked, since the rest of the message
    /// stays as it is: an edit of the text alone passes whatever the
    /// message's images and buttons look like.
    ///
    /// # Errors
    ///
    /// As [`validate_edit`](Self::validate_edit); with
    /// [strict accessibility checks](crate::client::HttpBuilder::strict_accessibility)
    /// also the first accessibility problem.
    pub fn validate_edit_for(&self, http: &crate::client::Http) -> Result<(), ValidationError> {
        self.validate_edit()?;
        self.check_accessibility(http)
    }

    /// What is wrong between the attached files and the places that refer to
    /// them, as path and advice. Only for a new message: an edit may refer
    /// to files the message has already.
    fn file_problems(&self) -> Vec<(String, String)> {
        let mut references = component::FileReferences::default();
        for (index, embed) in self.embeds.iter().enumerate() {
            let image = embed.image.as_ref().and_then(|image| image.url.as_deref());
            let thumbnail = embed.thumbnail.as_ref();
            let thumbnail = thumbnail.and_then(|thumbnail| thumbnail.url.as_deref());
            let footer = embed.footer.as_ref();
            let footer = footer.and_then(|footer| footer.icon_url.as_deref());
            let author = embed.author.as_ref();
            let author = author.and_then(|author| author.icon_url.as_deref());
            for (key, url) in [
                ("image", image),
                ("thumbnail", thumbnail),
                ("footer.icon_url", footer),
                ("author.icon_url", author),
            ] {
                if let Some(url) = url {
                    references.url(format!("embeds[{index}].{key}"), url);
                }
            }
        }
        references.components(&self.components, "components");

        let mut problems = Vec::new();
        for (path, name) in &references.found {
            if !self.files.iter().any(|file| file.name() == *name) {
                problems.push((
                    path.clone(),
                    format!(
                        "the message has no file named `{name}`; attach it with `Reply::file` \
                         and take the name from `Upload::name`, which replaces spaces and \
                         special characters"
                    ),
                ));
            }
        }
        // discord: developers/components/reference.mdx, on the
        // IS_COMPONENTS_V2 flag: "Attachments won't show by default - they
        // must be exposed through components".
        if self.is_v2() && !references.raw {
            for (index, file) in self.files.iter().enumerate() {
                let name = file.name();
                if !references.found.iter().any(|(_, shown)| *shown == name) {
                    problems.push((
                        format!("attachments[{index}]"),
                        format!(
                            "a Components V2 message shows a file only where a component refers \
                             to it; add `FileDisplay::new(\"{name}\")` or a media gallery"
                        ),
                    ));
                }
            }
        }
        problems
    }

    fn check_accessibility(&self, http: &crate::client::Http) -> Result<(), ValidationError> {
        let strict = http.strict_accessibility();
        if !strict && !cfg!(debug_assertions) {
            return Ok(());
        }
        let issues = self.accessibility_issues();
        if strict {
            if let Some(issue) = issues.into_iter().next() {
                return Err(ValidationError::from_accessibility(issue));
            }
            return Ok(());
        }
        for issue in issues {
            tracing::warn!(path = %issue.path, "accessibility: {}", issue.problem.advice());
        }
        Ok(())
    }

    /// Whether the reply sets components (or clears them).
    pub(crate) fn has_components(&self) -> bool {
        self.replace_components || !self.components.is_empty()
    }

    /// Whether an edit with this reply changes the message's components: it
    /// has components, or removes the old ones
    /// ([`clear_components`](Self::clear_components),
    /// [`replace_message`](Self::replace_message)). Otherwise an edit leaves
    /// the components as they are.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    ///
    /// let text = Reply::new().content("Approved.");
    /// assert!(!text.sets_components());
    /// assert!(text.clear_components().sets_components());
    /// ```
    pub fn sets_components(&self) -> bool {
        self.has_components()
    }

    /// The flags to send: the chosen ones, plus V2 when needed.
    pub(crate) fn effective_flags(&self) -> MessageFlags {
        if self.is_v2() {
            self.flags | MessageFlags::IS_COMPONENTS_V2
        } else {
            self.flags
        }
    }

    /// Makes the message visible only to the user who triggered the
    /// interaction.
    ///
    /// Visibility is fixed when a message is created: an edit cannot make a
    /// public message ephemeral or the other way around, so the flag is left
    /// out of edits.
    pub fn ephemeral(self) -> Self {
        self.ephemeral_if(true)
    }

    /// Makes the message ephemeral if `condition` is true and public if it
    /// is false. Use it when the visibility is decided at runtime, such as
    /// a `hidden` option of the command.
    ///
    /// With `false` the [`MessageFlags::EPHEMERAL`] flag is removed, also
    /// when an earlier [`ephemeral`](Self::ephemeral) or
    /// [`flags`](Self::flags) call added it. Like
    /// [`ephemeral`](Self::ephemeral), it only matters when the message is
    /// created.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::Reply;
    ///
    /// let hidden = false;
    /// let reply = Reply::new().content("Pong!").ephemeral_if(hidden);
    /// assert!(!reply.is_ephemeral());
    /// assert!(Reply::new().ephemeral_if(true).is_ephemeral());
    /// ```
    pub fn ephemeral_if(mut self, condition: bool) -> Self {
        self.flags.set(MessageFlags::EPHEMERAL, condition);
        self
    }

    /// Whether the message is ephemeral.
    pub fn is_ephemeral(&self) -> bool {
        self.flags.contains(MessageFlags::EPHEMERAL)
    }

    /// Adds message `flags`, such as
    /// [`MessageFlags::SUPPRESS_EMBEDS`] or
    /// [`MessageFlags::SUPPRESS_NOTIFICATIONS`]; flags set earlier stay.
    ///
    /// [`ephemeral`](Self::ephemeral) is the same as adding
    /// [`MessageFlags::EPHEMERAL`], and [`MessageFlags::IS_COMPONENTS_V2`]
    /// is added by itself when a component needs it. Flags an endpoint
    /// does not accept are left out where RDA knows it (`EPHEMERAL` on
    /// channel messages and edits); Discord rejects or ignores the others.
    pub fn flags(mut self, flags: MessageFlags) -> Self {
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
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_http::builders::{AllowedMentions, Reply};
    ///
    /// // Pings the users written in the text, never roles or @everyone.
    /// let reply = Reply::new()
    ///     .content("Welcome, <@80351110224678912>!")
    ///     .mentions(AllowedMentions::none().all_users());
    /// # let _ = reply;
    /// ```
    pub fn mentions(mut self, mentions: AllowedMentions) -> Self {
        self.mentions = Some(mentions);
        self
    }

    /// Sets who the message may ping when it chose nothing itself: no
    /// [`mentions`](Self::mentions) and no [`ping`](Self::ping). For a
    /// bot-wide policy (RDA's client applies its `allowed_mentions` this
    /// way); a reply that chose its own keeps it.
    pub fn default_mentions(mut self, mentions: AllowedMentions) -> Self {
        if self.mentions.is_none() && self.pings.is_empty() {
            self.mentions = Some(mentions);
        }
        self
    }

    /// Sends the message as text-to-speech.
    pub fn tts(self) -> Self {
        self.tts_if(true)
    }

    /// Sends the message as text-to-speech if `condition` is true and as a
    /// normal message if it is false, undoing an earlier
    /// [`tts`](Self::tts).
    pub fn tts_if(mut self, condition: bool) -> Self {
        self.tts = condition;
        self
    }

    /// The allowed mentions to send: the chosen ones, else the pinged
    /// targets, else nobody.
    fn allowed_mentions(&self) -> MessageAllowedMentionsRequest {
        if let Some(mentions) = &self.mentions {
            return mentions.clone().into();
        }
        let mut allowed = MessageAllowedMentionsRequest::new().parse([]);
        let users: Vec<_> = self.pings.iter().filter_map(|ping| ping.user()).collect();
        let roles: Vec<_> = self.pings.iter().filter_map(|ping| ping.role()).collect();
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

impl From<Embed> for Reply {
    /// A message with only this embed, so `ctx.reply(embed)` works.
    fn from(embed: Embed) -> Self {
        Self::new().embed(embed)
    }
}

impl From<RichEmbed> for Reply {
    /// A message with only this embed.
    fn from(embed: RichEmbed) -> Self {
        Self::new().embed(embed)
    }
}

/// Applies the fields every message body shares. A macro because the
/// generated bodies are distinct types with same-named setters.
macro_rules! fill {
    ($body:expr, $reply:expr) => {{
        let reply = $reply;
        let mut body = $body.allowed_mentions(reply.allowed_mentions());
        if reply.replace_components || !reply.components.is_empty() {
            body = body.components(reply.components);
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

impl From<Reply> for CreateMessageInteractionCallbackData {
    /// The data of an initial message response.
    fn from(mut reply: Reply) -> Self {
        let (flags, tts, poll) = (reply.effective_flags(), reply.tts, reply.poll.take());
        let mut body = fill!(Self::new(), reply);
        if let Some(poll) = poll {
            body = body.poll(poll.into());
        }
        if !flags.is_empty() {
            body = body.flags(flags);
        }
        if tts {
            body = body.tts(true);
        }
        body
    }
}

impl From<Reply> for CreateWebhookMessageRequest {
    /// A followup message.
    fn from(mut reply: Reply) -> Self {
        let (flags, tts, poll) = (reply.effective_flags(), reply.tts, reply.poll.take());
        let mut body = fill!(Self::new(), reply);
        if let Some(poll) = poll {
            body = body.poll(poll.into());
        }
        if !flags.is_empty() {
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
    /// Channel messages cannot be ephemeral, so that flag is left out. A
    /// [`nonce`](Self::nonce) is sent together with `enforce_nonce`.
    pub fn into_message(
        mut self,
        reference: Option<crate::api::MessageReferenceRequest>,
        ping_reply: bool,
    ) -> crate::api::CreateMessageRequest {
        let flags = self.effective_flags().difference(MessageFlags::EPHEMERAL);
        let tts = self.tts;
        let mentions = self.allowed_mentions();
        let poll = self.poll.take();
        let stickers = std::mem::take(&mut self.stickers);
        let theme = self.theme.take();
        let nonce = self.nonce.take();
        let mut body = fill!(crate::api::CreateMessageRequest::new(), self);
        if let Some(nonce) = nonce {
            body = body.nonce(Nonce::String(nonce)).enforce_nonce(true);
        }
        if let Some(poll) = poll {
            body = body.poll(poll.into());
        }
        if !stickers.is_empty() {
            body = body.sticker_ids(stickers);
        }
        if let Some(theme) = theme {
            body = body.shared_client_theme(*theme);
        }
        if ping_reply {
            body = body.allowed_mentions(mentions.replied_user(true));
        }
        if let Some(reference) = reference {
            body = body.message_reference(reference);
        }
        if !flags.is_empty() {
            body = body.flags(flags);
        }
        if tts {
            body = body.tts(true);
        }
        body
    }
}

impl From<Reply> for crate::api::ForumThreadMessageRequest {
    /// The first message of a post in a forum or media channel. Only the
    /// flags Discord accepts there are kept (suppress embeds, suppress
    /// notifications, Components V2); text-to-speech and a poll are not
    /// part of this body and are left out. Stickers are sent.
    // discord: developers/resources/channel.mdx, "Start Thread in Forum or
    // Media Channel", "Forum and Media Thread Message Params Object".
    fn from(mut reply: Reply) -> Self {
        let allowed = MessageFlags::SUPPRESS_EMBEDS
            | MessageFlags::SUPPRESS_NOTIFICATIONS
            | MessageFlags::IS_COMPONENTS_V2;
        let flags = reply.effective_flags().intersection(allowed);
        let stickers = std::mem::take(&mut reply.stickers);
        let mut body = fill!(Self::new(), reply);
        if !stickers.is_empty() {
            body = body.sticker_ids(stickers);
        }
        if !flags.is_empty() {
            body = body.flags(flags);
        }
        body
    }
}

impl From<Reply> for UpdateWebhookMessageRequest {
    /// An edit of an earlier response: visibility and text-to-speech cannot
    /// change, so the ephemeral flag and `tts` are left out. An edit to
    /// Components V2 clears content, embeds and poll explicitly (sends them
    /// as `null`), which Discord requires when converting a message.
    ///
    /// A poll is sent too: Discord accepts it only when the edit fills in
    /// a deferred response.
    fn from(mut reply: Reply) -> Self {
        let flags = reply.effective_flags().difference(MessageFlags::EPHEMERAL);
        let v2 = reply.is_v2();
        let poll = reply.poll.take();
        let kept = reply.take_kept_files();
        let mut body = fill!(Self::new(), reply);
        if let Some(kept) = kept {
            body = body.attachments(kept);
        }
        if let Some(poll) = poll {
            body = body.poll(poll.into());
        }
        if v2 {
            body = body.clear_content().clear_embeds().clear_poll();
        }
        if !flags.is_empty() {
            body = body.flags(flags);
        }
        body
    }
}

impl From<Reply> for crate::api::UpdateMessageRequest {
    /// An edit of a channel message (`PATCH /channels/{id}/messages/{id}`):
    /// only what the reply sets changes. Channel messages cannot be
    /// ephemeral, so that flag is left out. An edit to Components V2 clears
    /// content and embeds explicitly, which Discord requires. A poll cannot
    /// be edited and is left out; see [`Reply::validate_edit`].
    fn from(mut reply: Reply) -> Self {
        let flags = reply.effective_flags().difference(MessageFlags::EPHEMERAL);
        let v2 = reply.is_v2();
        let kept = reply.take_kept_files();
        let mut body = fill!(Self::new(), reply);
        if let Some(kept) = kept {
            body = body.attachments(kept);
        }
        if v2 {
            body = body.clear_content().clear_embeds();
        }
        if !flags.is_empty() {
            body = body.flags(flags);
        }
        body
    }
}

impl From<Reply> for UpdateMessageInteractionCallbackData {
    /// The data of an update of the message a component is on. A poll
    /// cannot be added by an update and is left out; see
    /// [`Reply::validate_edit`]. An update to Components V2 clears content
    /// and embeds explicitly, which Discord requires.
    fn from(mut reply: Reply) -> Self {
        let flags = reply.effective_flags().difference(MessageFlags::EPHEMERAL);
        let v2 = reply.is_v2();
        let kept = reply.take_kept_files();
        let mut body = fill!(Self::new(), reply);
        if let Some(kept) = kept {
            body = body.attachments(kept);
        }
        if v2 {
            body = body.clear_content().clear_embeds();
        }
        if !flags.is_empty() {
            body = body.flags(flags);
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The edit bodies a reply can become, as JSON.
    fn edits(reply: &Reply) -> [serde_json::Value; 3] {
        let response = UpdateWebhookMessageRequest::from(reply.clone());
        let message = crate::api::UpdateMessageRequest::from(reply.clone());
        let update = UpdateMessageInteractionCallbackData::from(reply.clone());
        [
            serde_json::to_value(&response).unwrap(),
            serde_json::to_value(&message).unwrap(),
            serde_json::to_value(&update).unwrap(),
        ]
    }

    #[test]
    fn an_edit_says_which_files_stay_only_when_asked() {
        let id = |id| AttachmentId::new(id).unwrap();
        for body in edits(&Reply::new().content("Hi").replace_message()) {
            assert!(body.get("attachments").is_none(), "{body}");
        }
        for body in edits(&Reply::new().clear_files()) {
            assert_eq!(body["attachments"], serde_json::json!([]));
        }
        let kept = Reply::new()
            .keep_file(id(5))
            .keep_file(id(7))
            .keep_file(id(5));
        for body in edits(&kept) {
            assert_eq!(
                body["attachments"],
                serde_json::json!([{"id": "5"}, {"id": "7"}])
            );
        }
        // Clearing starts over, also for the files attached so far.
        let cleared = kept.file(upload::Upload::bytes("a.txt", "a")).clear_files();
        assert!(cleared.attached_files().is_empty());
        for body in edits(&cleared.keep_file(id(9))) {
            assert_eq!(body["attachments"], serde_json::json!([{"id": "9"}]));
        }
    }

    #[test]
    fn a_new_message_has_no_files_to_keep() {
        let reply = Reply::new().content("Hi").clear_files();
        let message = serde_json::to_value(reply.clone().into_message(None, false)).unwrap();
        assert!(message.get("attachments").is_none());
        let response = serde_json::to_value(CreateMessageInteractionCallbackData::from(reply));
        assert!(response.unwrap().get("attachments").is_none());
    }

    #[test]
    fn a_kept_file_can_change() {
        let (first, second) = (AttachmentId::new(8).unwrap(), AttachmentId::new(9).unwrap());
        let reply = Reply::new()
            .keep_file(first)
            .keep_file(KeptFile::new(second).spoiler_if(false))
            .keep_file(KeptFile::new(first).description("A chart").spoiler());
        for body in edits(&reply) {
            assert_eq!(
                body["attachments"],
                serde_json::json!([
                    {"id": "8", "description": "A chart", "is_spoiler": true},
                    {"id": "9", "is_spoiler": false}
                ])
            );
        }
        let long = KeptFile::new(first).description("x".repeat(1025));
        let error = Reply::new().keep_file(long).validate().unwrap_err();
        assert!(error.path.starts_with("attachments"), "{error}");
    }

    #[test]
    fn kept_files_count_toward_the_limit() {
        let ids = (1..=10).map(|id| AttachmentId::new(id).unwrap());
        let full = ids.fold(Reply::new(), Reply::keep_file);
        assert!(full.validate().is_ok());
        let error = full
            .file(upload::Upload::bytes("a.txt", "a"))
            .validate()
            .unwrap_err();
        assert_eq!((error.path.as_str(), error.actual), ("attachments", 11));
    }

    #[test]
    fn a_nonce_is_enforced_and_only_new_channel_messages_have_one() {
        let reply = Reply::new().content("Hi").nonce("job-1");
        assert!(reply.has_nonce());
        let message = serde_json::to_value(reply.clone().into_message(None, false)).unwrap();
        assert_eq!(message["nonce"], "job-1");
        assert_eq!(message["enforce_nonce"], true);
        let response = CreateMessageInteractionCallbackData::from(reply.clone());
        let response = serde_json::to_value(&response).unwrap();
        for body in edits(&reply).into_iter().chain([response]) {
            assert!(body.get("nonce").is_none(), "{body}");
        }
        assert!(reply.validate().is_ok());
        let nonce = |nonce: String| Reply::new().nonce(nonce).validate();
        assert!(nonce("n".repeat(25)).is_ok());
        assert_eq!(nonce("n".repeat(26)).unwrap_err().path, "nonce");
        assert_eq!(nonce(String::new()).unwrap_err().path, "nonce");
    }

    #[test]
    fn an_update_to_components_v2_clears_the_old_content_and_embeds() {
        let update = |reply: Reply| {
            let body = UpdateMessageInteractionCallbackData::from(reply);
            serde_json::to_value(&body).unwrap()
        };
        let v2 = update(Reply::new().component(Component::text("New")));
        assert_eq!(v2.get("content"), Some(&serde_json::Value::Null));
        assert_eq!(v2.get("embeds"), Some(&serde_json::Value::Null));
        let plain = update(Reply::new().content("New"));
        assert_eq!(plain["content"], "New");
        assert!(plain.get("embeds").is_none());
    }

    #[test]
    fn a_forum_post_message_keeps_only_the_flags_discord_takes_there() {
        let reply = Reply::new()
            .content("First post")
            .flags(MessageFlags::SUPPRESS_EMBEDS | MessageFlags::SUPPRESS_NOTIFICATIONS)
            .ephemeral()
            .tts();
        let body = crate::api::ForumThreadMessageRequest::from(reply);
        let json = serde_json::to_value(&body).unwrap();
        let expected =
            (MessageFlags::SUPPRESS_EMBEDS | MessageFlags::SUPPRESS_NOTIFICATIONS).bits();
        assert_eq!(json["content"], "First post");
        assert_eq!(json["flags"], expected);
        assert!(json.get("tts").is_none());
    }

    #[test]
    fn stickers_reach_new_channel_messages_and_forum_posts_only() {
        let sticker = StickerId::new(7).unwrap();
        let reply = Reply::new().content("Hi").sticker(sticker);
        let message = serde_json::to_value(reply.clone().into_message(None, false)).unwrap();
        assert_eq!(message["sticker_ids"], serde_json::json!(["7"]));
        let post = crate::api::ForumThreadMessageRequest::from(reply.clone());
        let post = serde_json::to_value(&post).unwrap();
        assert_eq!(post["sticker_ids"], serde_json::json!(["7"]));
        // An interaction response has no field for them.
        let response = CreateMessageInteractionCallbackData::from(reply);
        let response = serde_json::to_value(&response).unwrap();
        assert!(response.get("sticker_ids").is_none());
        // Without stickers the field is left out.
        let plain = serde_json::to_value(Reply::new().content("Hi").into_message(None, false));
        assert!(plain.unwrap().get("sticker_ids").is_none());
    }

    #[test]
    fn new_messages_need_content_and_fit_the_limits() {
        assert_eq!(
            Reply::new().validate_new().unwrap_err().kind(),
            ValidationKind::Invalid
        );
        assert!(Reply::new().validate().is_ok());
        let ids = (1..=101).map(|id| rda_model::id::UserId::new(id).unwrap());
        let error = Reply::new()
            .content("hi")
            .mentions(AllowedMentions::none().users(ids))
            .validate()
            .unwrap_err();
        assert_eq!(error.path, "allowed_mentions.users");
        assert_eq!(error.kind(), ValidationKind::TooMany);
        let file = |len: usize| {
            Reply::new().file(upload::Upload::bytes("a.txt", "a").description("d".repeat(len)))
        };
        assert!(file(1024).validate().is_ok());
        let error = file(1025).validate().unwrap_err();
        assert_eq!(error.path, "attachments[0].description");
        // Whether one large file fits depends on the server.
        let large = upload::Upload::bytes("a.bin", vec![0; upload::DEFAULT_FILE_LIMIT + 1]);
        assert!(Reply::new().file(large).validate().is_ok());
        let empty = Reply::new().component(component::Component::row([component::Select::string(
            "menu",
        )]));
        let error = empty.validate().unwrap_err();
        assert_eq!(error.kind(), ValidationKind::TooFew);
        assert!(error.to_string().contains("too few"), "{error}");
    }

    #[test]
    fn components_that_say_nothing_are_refused() {
        use component::{Component, Container, Select, SelectOption};
        let menu = |options: Vec<SelectOption>| {
            component::validate(&[Component::row([Select::string("menu").options(options)])])
        };
        assert!(
            menu(vec![
                SelectOption::new("A", "a"),
                SelectOption::new("B", "b")
            ])
            .is_ok()
        );
        assert!(
            menu(vec![
                SelectOption::new("A", "a"),
                SelectOption::new("B", "a")
            ])
            .is_err()
        );
        assert!(menu(vec![SelectOption::new("", "a")]).is_err());
        assert!(
            menu(vec![
                SelectOption::new("A", "a").selected(),
                SelectOption::new("B", "b").selected(),
            ])
            .is_err()
        );
        assert!(component::validate(&[Component::text("")]).is_err());
        let empty = Container::new(Vec::<Component>::new());
        assert!(component::validate(&[empty.clone().into()]).is_err());
        assert!(component::validate(&[empty.text("Hello").into()]).is_ok());
    }

    #[test]
    fn stickers_are_checked_against_the_limits() {
        let sticker = |id| StickerId::new(id).unwrap();
        let three = Reply::new().stickers((1..=3).map(sticker));
        three.validate().unwrap();
        let error = three.clone().sticker(sticker(4)).validate().unwrap_err();
        assert_eq!(
            (error.path.as_str(), error.limit, error.actual),
            ("sticker_ids", 3, 4)
        );
        let error = three.validate_edit().unwrap_err();
        assert_eq!(error.path, "sticker_ids");
        let v2 = Reply::new()
            .sticker(sticker(1))
            .flags(MessageFlags::IS_COMPONENTS_V2);
        let error = v2.validate().unwrap_err();
        assert_eq!(error.path, "sticker_ids");
        assert_eq!(error.kind(), ValidationKind::Invalid);
    }

    #[test]
    fn what_a_components_v2_message_cannot_have_is_named_with_a_way_out() {
        let v2 = || Reply::new().component(Component::text("Hello"));
        v2().validate().unwrap();
        for (reply, text) in [
            (
                v2().content("Hello"),
                "content: a Components V2 message cannot have content; put the text into a \
                 text display (`Component::text`)",
            ),
            (
                v2().embed(Embed::new().title("Hello")),
                "embeds: a Components V2 message cannot have embeds; show the same in a \
                 container (`Container`)",
            ),
            (
                v2().poll(poll::Poll::new("Q").answer("A")),
                "poll: a Components V2 message cannot have a poll; send it in a message of its \
                 own",
            ),
        ] {
            let error = reply.validate().unwrap_err();
            assert_eq!(error.kind(), ValidationKind::Invalid);
            assert_eq!(error.to_string(), text);
        }
    }

    #[test]
    fn what_an_edit_cannot_add_is_named_with_a_way_out() {
        let reply = Reply::new().poll(poll::Poll::new("Q").answer("A"));
        let error = reply.validate_edit().unwrap_err();
        assert_eq!(error.kind(), ValidationKind::Invalid);
        assert_eq!(
            error.to_string(),
            "poll: an edit cannot add or change a poll; send it as a new message"
        );
    }

    #[test]
    fn embed_images_and_thumbnails_without_alt_text_are_reported() {
        use accessibility::AccessibilityProblem;
        use embed::EmbedImage;

        let reply = Reply::new()
            .embed(Embed::new().title("Text only"))
            .embed(
                Embed::new()
                    .image("https://example.com/map.png")
                    .thumbnail(EmbedImage::new("https://example.com/logo.png").description("   ")),
            )
            .embed(
                Embed::new()
                    .image(EmbedImage::new("https://example.com/map.png").description("A map"))
                    .thumbnail(EmbedImage::new("attachment://logo.png").description("The logo")),
            );
        let found: Vec<_> = reply
            .accessibility_issues()
            .into_iter()
            .map(|issue| (issue.path, issue.problem))
            .collect();
        assert_eq!(
            found,
            [
                (
                    "embeds[1].image".to_owned(),
                    AccessibilityProblem::EmbedImageWithoutAlt
                ),
                (
                    "embeds[1].thumbnail".to_owned(),
                    AccessibilityProblem::EmbedThumbnailWithoutAlt
                ),
            ]
        );
    }

    #[test]
    fn references_to_files_the_message_lacks_are_reported() {
        use component::{Container, MediaGallery, MediaItem};

        let file = || upload::Upload::bytes("my chart.png", vec![0u8; 4]);
        let paths = |reply: Reply| -> Vec<String> {
            reply
                .file_problems()
                .into_iter()
                .map(|(path, _)| path)
                .collect()
        };
        let embed = |url: &str| Reply::new().file(file()).embed(Embed::new().image(url));
        assert_eq!(paths(embed("https://example.com/a.png")), [""; 0]);
        assert_eq!(paths(embed("attachment://my_chart.png")), [""; 0]);
        let wrong = embed("attachment://my chart.png");
        assert_eq!(paths(wrong.clone()), ["embeds[0].image"]);
        let (_, advice) = wrong.file_problems().remove(0);
        assert!(advice.contains("no file named `my chart.png`"), "{advice}");

        let gallery = MediaGallery::new([
            MediaItem::new("attachment://my_chart.png"),
            MediaItem::new("attachment://other.png"),
        ]);
        let card = Container::new([Component::from(gallery)]);
        assert_eq!(
            paths(Reply::new().file(file()).component(card)),
            ["components[0].components[0].items[1]"]
        );
    }

    #[test]
    fn files_a_components_v2_message_does_not_show_are_reported() {
        use component::FileDisplay;

        let reply = || {
            Reply::new()
                .file(upload::Upload::bytes("log.txt", "text"))
                .component(Component::text("The log:"))
        };
        let problems = reply().file_problems();
        assert_eq!(problems.len(), 1);
        assert_eq!(problems[0].0, "attachments[0]");
        assert!(problems[0].1.contains("FileDisplay::new(\"log.txt\")"));
        let shown = reply().component(FileDisplay::new("log.txt"));
        assert!(shown.file_problems().is_empty());
        let plain = Reply::new().file(upload::Upload::bytes("log.txt", "text"));
        assert!(plain.file_problems().is_empty());
    }

    #[test]
    fn media_and_files_with_blank_descriptions_are_reported() {
        use accessibility::AccessibilityProblem;
        use component::{MediaGallery, MediaItem};

        let reply = Reply::new()
            .file(upload::Upload::bytes("photo.jpg", vec![0u8; 4]).description(" "))
            .file(upload::Upload::bytes("photo.webp", vec![0u8; 4]).description("A cat"))
            .file(upload::Upload::bytes("game.zip", vec![0u8; 4]))
            .component(Component::from(MediaGallery::new([
                MediaItem::new("attachment://photo.webp").description("A cat"),
                MediaItem::new("https://example.com/b.png").description(""),
                MediaItem::new("https://example.com/c.png"),
            ])));
        let found: Vec<_> = reply
            .accessibility_issues()
            .into_iter()
            .map(|issue| (issue.path, issue.problem))
            .collect();
        assert_eq!(
            found,
            [
                (
                    "attachments[0]".to_owned(),
                    AccessibilityProblem::ImageFileWithoutDescription
                ),
                (
                    "components[0].items[1]".to_owned(),
                    AccessibilityProblem::MediaWithoutDescription
                ),
                (
                    "components[0].items[2]".to_owned(),
                    AccessibilityProblem::MediaWithoutDescription
                ),
            ]
        );
    }

    #[test]
    fn replacing_a_message_keeps_what_the_reply_sets() {
        let page = Reply::new()
            .content("two")
            .component(Component::row([component::Button::primary("x", "x")]))
            .replace_message();
        let json = serde_json::to_string(&UpdateWebhookMessageRequest::from(page)).unwrap();
        assert!(json.contains(r#""content":"two""#), "{json}");
        assert!(json.contains(r#""embeds":[]"#), "{json}");
        assert!(json.contains(r#""custom_id":"x""#), "{json}");
        let v2 = Reply::new()
            .component(Component::text("hi"))
            .replace_message();
        v2.validate().unwrap();
    }

    #[test]
    fn flag_setters_with_a_condition_match_the_plain_ones() {
        assert_eq!(Reply::new().ephemeral_if(true), Reply::new().ephemeral());
        assert_eq!(Reply::new().ephemeral().ephemeral_if(false), Reply::new());
        let flagged = Reply::new().flags(MessageFlags::EPHEMERAL | MessageFlags::SUPPRESS_EMBEDS);
        assert_eq!(
            flagged.ephemeral_if(false).effective_flags(),
            MessageFlags::SUPPRESS_EMBEDS
        );
        assert_eq!(Reply::new().tts_if(true), Reply::new().tts());
        assert_eq!(Reply::new().tts().tts_if(false), Reply::new());
    }

    #[test]
    fn default_mentions_apply_only_to_replies_that_chose_none() {
        use rda_model::id::UserId;
        let users = AllowedMentions::none().all_users();
        let plain = Reply::new().default_mentions(users.clone());
        assert_eq!(
            serde_json::to_value(plain.allowed_mentions()).unwrap(),
            serde_json::json!({"parse": ["users"]})
        );
        let pinging = Reply::new()
            .ping(UserId::new(7).unwrap().mention())
            .default_mentions(users);
        assert_eq!(
            serde_json::to_value(pinging.allowed_mentions()).unwrap(),
            serde_json::json!({"parse": [], "users": ["7"]})
        );
    }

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
            json(&CreateMessageInteractionCallbackData::from(reply.clone())),
            r#"{"allowed_mentions":{"parse":[]},"content":"hi","flags":64,"tts":true}"#
        );
        assert_eq!(
            json(&CreateWebhookMessageRequest::from(reply.clone())),
            r#"{"allowed_mentions":{"parse":[]},"content":"hi","flags":64,"tts":true}"#
        );
        assert_eq!(
            json(&UpdateWebhookMessageRequest::from(reply.clone())),
            r#"{"allowed_mentions":{"parse":[]},"content":"hi"}"#,
            "an edit cannot change visibility"
        );
        assert_eq!(
            json(&UpdateMessageInteractionCallbackData::from(reply)),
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
            json(&UpdateWebhookMessageRequest::from(reply.clone())),
            expected
        );
        assert_eq!(
            json(&crate::api::UpdateMessageRequest::from(reply.clone())),
            expected
        );
        assert_eq!(
            json(&UpdateMessageInteractionCallbackData::from(reply)),
            expected
        );

        let replaced = Reply::new().clear_components().component(button());
        let body = json(&UpdateWebhookMessageRequest::from(replaced));
        assert!(body.contains(r#""components":[{"#), "{body}");

        let untouched = json(&UpdateWebhookMessageRequest::from(Reply::new()));
        assert_eq!(untouched, r#"{"allowed_mentions":{"parse":[]}}"#);
    }

    #[test]
    fn a_poll_goes_into_new_messages_and_never_into_edits() {
        use self::poll::Poll;

        let reply = || Reply::new().poll(Poll::new("Q").answer("A"));
        let poll = r#""poll":{"answers":[{"poll_media":{"text":"A"}}],"question":{"text":"Q"}}"#;
        for body in [
            json(&CreateMessageInteractionCallbackData::from(reply())),
            json(&CreateWebhookMessageRequest::from(reply())),
            json(&reply().into_message(None, false)),
            json(&UpdateWebhookMessageRequest::from(reply())),
        ] {
            assert!(body.contains(poll), "{body}");
        }
        let edit = json(&crate::api::UpdateMessageRequest::from(reply()));
        assert!(!edit.contains("poll"), "{edit}");
        assert!(reply().validate().is_ok());
        assert_eq!(reply().validate_edit().unwrap_err().path, "poll");
        assert!(Reply::new().content("hi").validate_edit().is_ok());
    }

    #[test]
    fn a_theme_goes_into_new_channel_messages_only() {
        let theme = CustomClientThemeShareRequest::new(58, [rda_model::color::Color::new(1)], 0);
        let reply = Reply::new().shared_client_theme(theme);
        assert!(!reply.is_empty());
        assert!(reply.validate_new().is_ok());
        let sent = json(&reply.clone().into_message(None, false));
        assert!(sent.contains(r#""shared_client_theme":{"#), "{sent}");
        let path = "shared_client_theme";
        assert_eq!(reply.validate_edit().unwrap_err().path, path);
        let v2 = reply.component(Component::text("hi"));
        assert_eq!(v2.validate().unwrap_err().path, path);
    }

    #[test]
    fn a_theme_is_validated_with_the_message() {
        let check = |mix, colors: u32, angle| {
            let colors = (0..colors).map(rda_model::color::Color::new);
            let theme = CustomClientThemeShareRequest::new(mix, colors, angle);
            Reply::new().shared_client_theme(theme).validate_new()
        };
        check(0, 1, 0).unwrap();
        check(100, 5, 360).unwrap();
        for (mix, colors, angle, field, kind) in [
            (50, 0, 0, "colors", ValidationKind::TooFew),
            (50, 6, 0, "colors", ValidationKind::TooMany),
            (50, 1, 361, "gradient_angle", ValidationKind::Invalid),
            (50, 1, -1, "gradient_angle", ValidationKind::Invalid),
            (101, 1, 0, "base_mix", ValidationKind::Invalid),
            (-1, 1, 0, "base_mix", ValidationKind::Invalid),
        ] {
            let error = check(mix, colors, angle).unwrap_err();
            assert_eq!(error.path, format!("shared_client_theme.{field}"));
            assert_eq!(error.kind(), kind, "{error}");
        }
    }

    #[test]
    fn a_poll_is_validated_with_the_message() {
        use self::poll::Poll;

        let empty = Reply::new().poll(Poll::new("Q"));
        assert_eq!(empty.validate().unwrap_err().path, "poll.answers");
        let v2 = Reply::new()
            .component(Component::text("hi"))
            .poll(Poll::new("Q").answer("A"));
        assert_eq!(v2.validate().unwrap_err().path, "poll");
    }
}

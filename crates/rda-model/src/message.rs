//! Messages: messages and what they contain: embeds, attachments, reactions, polls, stickers and allowed mentions; message search.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::message::*;

mod attachment;
mod reaction;
mod system;

pub use reaction::ReactionEmoji;

use std::fmt;

use crate::cdn::{CdnUrl, ImageFormat, SignedUrl};
use crate::flags::AttachmentFlags;
use crate::str::Str;

/// The CDN format of a sticker with the given format type.
// discord: developers/reference.mdx, "CDN Endpoints" (Sticker footnote: PNG for
// PNG and APNG, GIF for GIF, Lottie for LOTTIE)
pub(crate) fn sticker_image_format(format: Option<StickerFormatType>) -> ImageFormat {
    match format {
        Some(StickerFormatType::Lottie) => ImageFormat::Lottie,
        Some(StickerFormatType::Gif) => ImageFormat::Gif,
        _ => ImageFormat::Png,
    }
}

impl StandardSticker {
    /// The URL of the sticker's image, in the format its `format_type` says:
    /// PNG for PNG and APNG stickers, Lottie JSON for Lottie stickers and GIF
    /// (from the media proxy) for GIF stickers.
    pub fn url(&self) -> CdnUrl {
        CdnUrl::sticker(self.id, sticker_image_format(self.format_type))
    }
}

impl StickerPack {
    /// The URL of the sticker pack's banner image, or `None` if it has none.
    pub fn banner_url(&self) -> Option<CdnUrl> {
        Some(CdnUrl::sticker_pack_banner(self.banner_asset_id?))
    }
}

impl MessageEmbedField {
    /// Whether the field is shown next to other inline fields: the
    /// [`inline`](Self::inline) flag, or `false` when Discord left it out.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::message::MessageEmbedField;
    ///
    /// let field: MessageEmbedField =
    ///     serde_json::from_str(r#"{"name": "Uptime", "value": "3 days"}"#).unwrap();
    /// assert_eq!(field.inline, None);
    /// assert!(!field.is_inline());
    /// ```
    // discord: developers/resources/message.mdx, "Embed Field Structure"
    // (`inline?`; Discord shows a field without it on its own line).
    pub fn is_inline(&self) -> bool {
        self.inline.unwrap_or(false)
    }
}

impl MessageReference {
    /// How the reference is used: the [`kind`](Self::kind) Discord sent, or
    /// [`MessageReferenceType::Default`] when it left the type out, as it
    /// did for every reference before forwards existed.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::message::{MessageReference, MessageReferenceType};
    ///
    /// let reference: MessageReference =
    ///     serde_json::from_str(r#"{"channel_id": "20", "message_id": "50"}"#).unwrap();
    /// assert_eq!(reference.kind, None);
    /// assert_eq!(reference.reference_type(), MessageReferenceType::Default);
    /// ```
    // discord: developers/resources/message.mdx, "Message Reference
    // Structure" (`type?`: "If `type` is unset, `DEFAULT` can be assumed").
    pub fn reference_type(&self) -> MessageReferenceType {
        self.kind.unwrap_or(MessageReferenceType::Default)
    }
}

impl Attachment {
    /// The expiry information of the attachment's signed [`url`](Self::url),
    /// or `None` if the URL carries no readable signature.
    ///
    /// Attachment URLs expire some time after Discord sends them. Check
    /// [`SignedUrl::is_expired`] with the current time before using a URL
    /// that was kept for a while, and fetch the message again if it has
    /// expired.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_base::time::Wall;
    /// use rda_model::message::Attachment;
    ///
    /// fn usable(attachment: &Attachment, now: Wall) -> bool {
    ///     attachment.signed_url().is_none_or(|url| !url.is_expired(now))
    /// }
    /// ```
    pub fn signed_url(&self) -> Option<SignedUrl<'_>> {
        SignedUrl::parse(&self.url)
    }
}

/// A message nonce: a value the sender attaches to a new message to recognise
/// it when Discord echoes it back.
///
/// Discord accepts and returns either an integer or a string (up to 25
/// characters), and returns it in the form it was sent.
// discord: discord-api-docs developers/resources/message.mdx, Message Object
// (nonce: integer or string).
///
/// # Examples
///
/// ```
/// use rda_model::message::Nonce;
///
/// let nonce: Nonce = serde_json::from_str(r#""334385199974967041""#).unwrap();
/// assert_eq!(nonce, Nonce::String("334385199974967041".into()));
/// let nonce: Nonce = serde_json::from_str("42").unwrap();
/// assert_eq!(nonce, Nonce::Integer(42));
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Nonce {
    /// An integer nonce.
    Integer(i64),
    /// A string nonce.
    String(Str),
}

impl fmt::Display for Nonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Integer(value) => write!(f, "{value}"),
            Self::String(value) => f.write_str(value),
        }
    }
}

impl serde_core::Serialize for Nonce {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Integer(value) => serializer.serialize_i64(*value),
            Self::String(value) => serializer.serialize_str(value),
        }
    }
}

/// Which file an entry of a message's `attachments` is about: one that is
/// sent with the request, or one the message has already.
///
/// Requests take anything that converts into it: the number of a new file or
/// the [`AttachmentId`](crate::id::AttachmentId) of one that stays.
///
/// ```
/// use rda_model::id::AttachmentId;
/// use rda_model::message::AttachmentRef;
///
/// assert_eq!(AttachmentRef::from(0), AttachmentRef::New(0));
/// let id = AttachmentId::new(900).unwrap();
/// assert_eq!(AttachmentRef::from(id), AttachmentRef::Existing(id));
/// ```
// discord: developers/resources/message.mdx, "Attachment Request Structure":
// "attachment id, for new attachments this must match the `n` in `files[n]`".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AttachmentRef {
    /// The new file `n` of the upload, counted from 0.
    New(u32),
    /// A file of the message that is edited.
    Existing(crate::id::AttachmentId),
}

impl From<u32> for AttachmentRef {
    fn from(index: u32) -> Self {
        Self::New(index)
    }
}

impl From<crate::id::AttachmentId> for AttachmentRef {
    fn from(id: crate::id::AttachmentId) -> Self {
        Self::Existing(id)
    }
}

impl serde_core::Serialize for AttachmentRef {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::New(index) => serializer.serialize_u32(*index),
            Self::Existing(id) => id.serialize(serializer),
        }
    }
}

impl<'de> serde_core::Deserialize<'de> for Nonce {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct NonceVisitor;

        impl serde_core::de::Visitor<'_> for NonceVisitor {
            type Value = Nonce;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an integer or a string")
            }

            fn visit_i64<E: serde_core::de::Error>(self, value: i64) -> Result<Nonce, E> {
                Ok(Nonce::Integer(value))
            }

            fn visit_u64<E: serde_core::de::Error>(self, value: u64) -> Result<Nonce, E> {
                i64::try_from(value)
                    .map(Nonce::Integer)
                    .map_err(|_| E::custom(format_args!("nonce {value} is too large")))
            }

            fn visit_str<E: serde_core::de::Error>(self, value: &str) -> Result<Nonce, E> {
                Ok(Nonce::String(Str::new(value)))
            }
        }

        deserializer.deserialize_any(NonceVisitor)
    }
}

bitflags::bitflags! {
    /// The flags of a message: a bit set of Discord's message flags.
    ///
    /// Received messages carry the flags Discord set ([`HAS_THREAD`],
    /// [`IS_CROSSPOST`], ...). When sending, only a few flags can be set,
    /// and which ones depends on the endpoint:
    ///
    /// - creating a channel message: [`SUPPRESS_EMBEDS`],
    ///   [`SUPPRESS_NOTIFICATIONS`], [`IS_VOICE_MESSAGE`] and
    ///   [`IS_COMPONENTS_V2`];
    /// - editing a message: [`SUPPRESS_EMBEDS`] (and [`IS_COMPONENTS_V2`],
    ///   which can be added but never removed);
    /// - an interaction response or followup: additionally [`EPHEMERAL`].
    ///
    /// Bits RDA does not know are kept, so a newer flag survives a
    /// round trip through this type.
    ///
    /// [`HAS_THREAD`]: Self::HAS_THREAD
    /// [`IS_CROSSPOST`]: Self::IS_CROSSPOST
    /// [`SUPPRESS_EMBEDS`]: Self::SUPPRESS_EMBEDS
    /// [`SUPPRESS_NOTIFICATIONS`]: Self::SUPPRESS_NOTIFICATIONS
    /// [`IS_VOICE_MESSAGE`]: Self::IS_VOICE_MESSAGE
    /// [`IS_COMPONENTS_V2`]: Self::IS_COMPONENTS_V2
    /// [`EPHEMERAL`]: Self::EPHEMERAL
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::message::MessageFlags;
    ///
    /// let flags = MessageFlags::EPHEMERAL | MessageFlags::SUPPRESS_EMBEDS;
    /// assert_eq!(flags.bits(), 68);
    /// assert!(flags.contains(MessageFlags::EPHEMERAL));
    ///
    /// let received: MessageFlags = serde_json::from_str("32").unwrap();
    /// assert_eq!(received, MessageFlags::HAS_THREAD);
    /// ```
    // discord: discord-api-docs developers/resources/message.mdx, "Message Flags";
    // which flags can be sent: message.mdx "Create Message", webhook.mdx
    // "Execute Webhook" and interactions/receiving-and-responding.mdx
    // "Messages".
    #[derive(Copy, Clone, PartialEq, Eq, Hash, Default)]
    pub struct MessageFlags: u64 {
        /// The message was published to the channels that follow this
        /// announcement channel.
        const CROSSPOSTED = 1 << 0;
        /// The message is a copy of a message from a followed announcement
        /// channel.
        const IS_CROSSPOST = 1 << 1;
        /// The message shows no embeds. Can be set when sending and editing.
        const SUPPRESS_EMBEDS = 1 << 2;
        /// The source message of this crosspost has been deleted.
        const SOURCE_MESSAGE_DELETED = 1 << 3;
        /// The message came from Discord's urgent message system.
        const URGENT = 1 << 4;
        /// The message has a thread with the same ID as the message.
        const HAS_THREAD = 1 << 5;
        /// Only the user who triggered the interaction can see the message.
        /// Can be set on interaction responses and followups only.
        const EPHEMERAL = 1 << 6;
        /// The message is a deferred interaction response: the bot is
        /// "thinking".
        const LOADING = 1 << 7;
        /// Some mentioned roles could not be mentioned and their members
        /// not added to the thread.
        const FAILED_TO_MENTION_SOME_ROLES_IN_THREAD = 1 << 8;
        /// The message triggers no push or desktop notifications. Can be
        /// set when sending.
        const SUPPRESS_NOTIFICATIONS = 1 << 12;
        /// The message is a voice message.
        const IS_VOICE_MESSAGE = 1 << 13;
        /// The message has a snapshot of a forwarded message.
        const HAS_SNAPSHOT = 1 << 14;
        /// The message is laid out entirely with components (Components
        /// V2): `content`, `embeds` and polls cannot be used. Once a
        /// message has this flag, an edit cannot remove it.
        const IS_COMPONENTS_V2 = 1 << 15;
    }
}

impl fmt::Debug for MessageFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MessageFlags(")?;
        if self.is_empty() {
            f.write_str("empty")?;
        } else {
            bitflags::parser::to_writer(self, &mut *f)?;
        }
        f.write_str(")")
    }
}

impl serde_core::Serialize for MessageFlags {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(self.bits())
    }
}

impl<'de> serde_core::Deserialize<'de> for MessageFlags {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde_core::de::Error as _;
        let bits = crate::de::int(deserializer)?;
        u64::try_from(bits)
            .map(Self::from_bits_retain)
            .map_err(|_| D::Error::custom(format_args!("`{bits}` is not a set of message flags")))
    }
}

// Parsed by its `Deserialize` impl inside generated types.
crate::de::plain!(MessageFlags, Nonce);

impl ContentScanMetadata {
    /// Whether Discord's content scanning found something: explicit content,
    /// gore, self-harm or a kind this version of RDA has no name for.
    /// [`flags`](Self::flags) says what.
    ///
    /// An app that posts media from users should look at this in the message it
    /// sent, and again in each later `MessageUpdate` event of it: a scan can
    /// take longer than sending, and its result then comes with an update.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::component::UnfurledMedia;
    ///
    /// fn must_go(media: &UnfurledMedia) -> bool {
    ///     let scan = media.content_scan_metadata.as_ref();
    ///     scan.is_some_and(|scan| scan.is_flagged())
    /// }
    /// ```
    // discord: discord-api-docs developers/components/reference.mdx, "Content
    // Scan Metadata".
    pub fn is_flagged(&self) -> bool {
        !self.flags.is_empty()
    }
}

impl Attachment {
    /// Whether the attachment is blurred until the user clicks it: marked
    /// with the spoiler flag, or uploaded with a `SPOILER_` file name.
    pub fn is_spoiler(&self) -> bool {
        let spoiler = AttachmentFlags::IS_SPOILER;
        self.flags.is_some_and(|flags| flags.contains(spoiler))
            || self.filename.starts_with("SPOILER_")
    }
}

impl MessageAttachment {
    /// Whether the attachment is blurred until the user clicks it: marked
    /// with the spoiler flag, or uploaded with a `SPOILER_` file name.
    pub fn is_spoiler(&self) -> bool {
        let spoiler = AttachmentFlags::IS_SPOILER;
        self.flags.is_some_and(|flags| flags.contains(spoiler))
            || self.filename.starts_with("SPOILER_")
    }
}

impl PollResults {
    /// How many votes the answer has; 0 for one that nobody chose, which
    /// Discord leaves out.
    ///
    /// Before the poll is finalized ([`is_finalized`](Self::is_finalized))
    /// the numbers can be slightly off.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::message::Message;
    ///
    /// fn result(message: &Message) -> Option<String> {
    ///     let poll = message.poll.as_ref()?;
    ///     let results = poll.results.as_ref()?;
    ///     let lines = poll.answers.iter().map(|answer| {
    ///         let text = answer.poll_media.text.as_deref().unwrap_or_default();
    ///         format!("{text}: {}", results.votes(answer.answer_id))
    ///     });
    ///     Some(lines.collect::<Vec<_>>().join("\n"))
    /// }
    /// # let _ = result;
    /// ```
    // discord: developers/resources/poll.mdx, "Poll Results Object": an answer
    // without an entry has no votes; the counts are exact once finalized.
    pub fn votes(&self, answer_id: u32) -> u64 {
        self.answer_counts
            .iter()
            .find(|entry| entry.id == answer_id)
            .map_or(0, |entry| u64::try_from(entry.count).unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::MessageFlags;

    #[test]
    fn message_flags_keep_unknown_bits() {
        let flags: MessageFlags = serde_json::from_str("1048640").unwrap();
        assert!(flags.contains(MessageFlags::EPHEMERAL));
        assert_eq!(serde_json::to_string(&flags).unwrap(), "1048640");
        assert_eq!(
            format!("{:?}", MessageFlags::EPHEMERAL | MessageFlags::HAS_THREAD),
            "MessageFlags(HAS_THREAD | EPHEMERAL)"
        );
        assert_eq!(
            format!("{:?}", MessageFlags::empty()),
            "MessageFlags(empty)"
        );
        assert!(serde_json::from_str::<MessageFlags>("-1").is_err());
    }
}

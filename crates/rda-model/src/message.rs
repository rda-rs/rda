//! Messages: messages and what they contain: embeds, attachments, reactions, polls, stickers and allowed mentions; message search.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::message::*;

use std::fmt;

use crate::cdn::{CdnUrl, ImageFormat, SignedUrl};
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

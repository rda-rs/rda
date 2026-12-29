//! Images and sounds that Discord takes inside a JSON body.

use std::fmt;

use rda_model::str::Str;

use super::ValidationError;

/// An image inside a request body: an emoji, an avatar, an icon, a banner or
/// the cover of an event. Discord takes it as text, a `data:` URI.
///
/// The builders of `rda::ext`, such as `create_emoji`, take the bytes of the
/// file and make this value on their own. It is for the bodies of
/// [`Http::api`](crate::client::Http::api).
///
/// # Examples
///
/// ```no_run
/// use rda_http::api::CreateGuildEmojiRequest;
/// use rda_http::builders::ImageData;
///
/// let image = ImageData::new(std::fs::read("wave.png")?)?;
/// let body = CreateGuildEmojiRequest::new("wave", image);
/// # let _ = body;
/// # Ok::<_, Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ImageData(Str);

impl ImageData {
    /// The image in `file`, the bytes of a PNG, JPEG, GIF, WebP or AVIF file.
    /// The format is told from the first bytes. Which formats and sizes an
    /// endpoint takes is Discord's to say.
    ///
    /// # Errors
    ///
    /// When the bytes are no file of these formats.
    pub fn new(file: impl AsRef<[u8]>) -> Result<Self, ValidationError> {
        let file = file.as_ref();
        let kind = image_type(file).ok_or_else(|| {
            ValidationError::invalid("image", "it must be a PNG, JPEG, GIF, WebP or AVIF file")
        })?;
        Ok(Self(data_uri(kind, file)))
    }

    /// An image that is a `data:` URI already, such as
    /// `data:image/png;base64,...`. The text is not checked.
    pub fn from_data_uri(uri: impl Into<Str>) -> Self {
        Self(uri.into())
    }

    /// The `data:` URI that is sent.
    pub fn as_data_uri(&self) -> &str {
        &self.0
    }
}

/// A sound inside a request body: a new soundboard sound. Discord takes it as
/// text, a `data:` URI.
///
/// `create_sound` of `rda::ext` takes the bytes of the file and makes this
/// value on its own. It is for the bodies of
/// [`Http::api`](crate::client::Http::api).
///
/// # Examples
///
/// ```no_run
/// use rda_http::api::CreateGuildSoundboardSoundRequest;
/// use rda_http::builders::SoundData;
///
/// let sound = SoundData::new(std::fs::read("fanfare.mp3")?)?;
/// let body = CreateGuildSoundboardSoundRequest::new("fanfare", sound);
/// # let _ = body;
/// # Ok::<_, Box<dyn std::error::Error>>(())
/// ```
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SoundData(Str);

impl SoundData {
    /// The sound in `file`, the bytes of an MP3 or Ogg file. The format is
    /// told from the first bytes.
    ///
    /// # Errors
    ///
    /// When the bytes are no file of these formats.
    pub fn new(file: impl AsRef<[u8]>) -> Result<Self, ValidationError> {
        let file = file.as_ref();
        let kind = sound_type(file)
            .ok_or_else(|| ValidationError::invalid("sound", "it must be an MP3 or Ogg file"))?;
        Ok(Self(data_uri(kind, file)))
    }

    /// A sound that is a `data:` URI already, such as
    /// `data:audio/mpeg;base64,...`. The text is not checked.
    pub fn from_data_uri(uri: impl Into<Str>) -> Self {
        Self(uri.into())
    }

    /// The `data:` URI that is sent.
    pub fn as_data_uri(&self) -> &str {
        &self.0
    }
}

// The files are large: `Debug` tells their kind and size.
impl fmt::Debug for ImageData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ImageData({})", Short(&self.0))
    }
}

impl fmt::Debug for SoundData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SoundData({})", Short(&self.0))
    }
}

struct Short<'a>(&'a str);

impl fmt::Display for Short<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = self
            .0
            .split_once(',')
            .map_or("no data URI", |(kind, _)| kind);
        write!(f, "{kind}, {} characters", self.0.len())
    }
}

impl serde_core::Serialize for ImageData {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl serde_core::Serialize for SoundData {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

/// The content type of the image in `bytes`, from its signature. `None` for
/// anything but a PNG, JPEG, GIF, WebP or AVIF file.
// discord: developers/resources/emoji.mdx, "Emoji Formats" (JPEG, PNG,
// GIF, WebP and AVIF); developers/reference.mdx, "Image Data" (the
// content type must match the data).
pub(crate) fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if bytes.get(4..8) == Some(b"ftyp")
        && matches!(bytes.get(8..12), Some(b"avif" | b"avis"))
    {
        Some("image/avif")
    } else {
        None
    }
}

/// The content type of the sound in `bytes`, from its signature: MP3 (an
/// ID3 tag or an MPEG layer III frame) or Ogg. `None` for anything else.
// discord: developers/resources/soundboard.mdx, "Create Guild Soundboard
// Sound": the sound is MP3 or Ogg data, encoded like image data.
fn sound_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"ID3") || matches!(bytes, [0xFF, second, ..] if second & 0xE6 == 0xE2) {
        Some("audio/mpeg")
    } else if bytes.starts_with(b"OggS") {
        Some("audio/ogg")
    } else {
        None
    }
}

/// `bytes` as a base64 `data:` URI of content type `kind`.
fn data_uri(kind: &str, bytes: &[u8]) -> Str {
    format!("data:{kind};base64,{}", crate::oauth::base64(bytes)).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_images_become_data_uris() {
        let uri = |file: &[u8]| ImageData::new(file).unwrap().as_data_uri().to_owned();
        let png = b"\x89PNG\r\n\x1a\nab";
        assert_eq!(uri(png), "data:image/png;base64,iVBORw0KGgphYg==");
        assert!(uri(b"GIF89a!").starts_with("data:image/gif;base64,R0lGODlhIQ"));
        assert!(uri(b"RIFF\0\0\0\0WEBPVP8 ").starts_with("data:image/webp;"));
        assert!(uri(b"\0\0\0\x1cftypavif").starts_with("data:image/avif;"));
        assert!(uri(&[0xFF, 0xD8, 0xFF, 0xE0]).ends_with("base64,/9j/4A=="));
        let error = ImageData::new(b"plain text").unwrap_err();
        assert!(error.to_string().contains("PNG"), "{error}");
    }

    #[test]
    fn mp3_and_ogg_sounds_become_data_uris() {
        let uri = |file: &[u8]| SoundData::new(file).unwrap().as_data_uri().to_owned();
        assert_eq!(uri(b"ID3\x04"), "data:audio/mpeg;base64,SUQzBA==");
        for frame in [[0xFF, 0xFB], [0xFF, 0xF3], [0xFF, 0xE2]] {
            assert!(uri(&frame).starts_with("data:audio/mpeg;"));
        }
        assert!(uri(b"OggS\0").starts_with("data:audio/ogg;"));
        assert!(SoundData::new(b"RIFF\0\0\0\0WAVE").is_err());
    }

    #[test]
    fn a_data_uri_is_kept_as_it_is() {
        let uri = "data:image/png;base64,iVBORw0KGgphYg==";
        assert_eq!(ImageData::from_data_uri(uri).as_data_uri(), uri);
        let sound = "data:audio/ogg;base64,T2dnUw==";
        assert_eq!(SoundData::from_data_uri(sound).as_data_uri(), sound);
    }

    #[test]
    fn debug_does_not_print_the_file() {
        let image = ImageData::new(b"GIF89a!").unwrap();
        assert_eq!(
            format!("{image:?}"),
            "ImageData(data:image/gif;base64, 34 characters)"
        );
    }
}

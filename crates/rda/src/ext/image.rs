//! Image and sound data for uploads that Discord takes inline in JSON
//! (emojis, webhook avatars, event covers, soundboard sounds): a `data:`
//! URI whose content type is read from the file's first bytes.

use crate::error::{Error, Result};

/// For [`data_uri`]: images whose largest size Discord does not document.
pub(super) const NO_LIMIT: usize = usize::MAX;

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The content type of the image in `bytes`, from its signature: PNG,
/// JPEG, GIF, WebP or AVIF. `None` for anything else.
// discord: developers/resources/emoji.mdx, "Emoji Formats" (JPEG, PNG,
// GIF, WebP and AVIF); developers/reference.mdx, "Image Data" (the
// content type must match the data).
pub(super) fn content_type(bytes: &[u8]) -> Option<&'static str> {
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

/// `bytes` as a `data:` URI (`data:image/png;base64,...`).
///
/// # Errors
///
/// A user error, naming `what`, for an image larger than `max_bytes` or
/// one that is not a PNG, JPEG, GIF, WebP or AVIF file.
pub(super) fn data_uri(bytes: &[u8], max_bytes: usize, what: &str) -> Result<String> {
    if bytes.len() > max_bytes {
        return Err(Error::user(format!(
            "The {what} is {} KiB; it can be at most {} KiB.",
            bytes.len().div_ceil(1024),
            max_bytes / 1024
        )));
    }
    let Some(kind) = content_type(bytes) else {
        return Err(Error::user(format!(
            "The {what} must be a PNG, JPEG, GIF, WebP or AVIF file."
        )));
    };
    Ok(encode(kind, bytes))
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

/// `bytes`, an MP3 or Ogg file, as a `data:` URI (`data:audio/mpeg;base64,...`).
///
/// # Errors
///
/// A user error, naming `what`, for a file larger than `max_bytes` or one
/// that is not an MP3 or Ogg file.
pub(super) fn sound_data_uri(bytes: &[u8], max_bytes: usize, what: &str) -> Result<String> {
    if bytes.len() > max_bytes {
        return Err(Error::user(format!(
            "The {what} is {} KiB; it can be at most {} KiB.",
            bytes.len().div_ceil(1024),
            max_bytes / 1024
        )));
    }
    let Some(kind) = sound_type(bytes) else {
        return Err(Error::user(format!(
            "The {what} must be an MP3 or Ogg file."
        )));
    };
    Ok(encode(kind, bytes))
}

/// `bytes` as a base64 `data:` URI of content type `kind`.
fn encode(kind: &str, bytes: &[u8]) -> String {
    let mut out = String::with_capacity(kind.len() + 13 + bytes.len().div_ceil(3) * 4);
    out.push_str("data:");
    out.push_str(kind);
    out.push_str(";base64,");
    for chunk in bytes.chunks(3) {
        let mut group = [0; 3];
        group[..chunk.len()].copy_from_slice(chunk);
        let value = u32::from_be_bytes([0, group[0], group[1], group[2]]);
        for index in 0..4 {
            if index <= chunk.len() {
                let sextet = (value >> (18 - 6 * index)) & 63;
                out.push(char::from(BASE64[sextet as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_images_become_data_uris() {
        let png = b"\x89PNG\r\n\x1a\nab";
        assert_eq!(
            data_uri(png, 100, "image").unwrap(),
            "data:image/png;base64,iVBORw0KGgphYg=="
        );
        assert!(
            data_uri(b"GIF89a!", 100, "image")
                .unwrap()
                .starts_with("data:image/gif;base64,R0lGODlhIQ")
        );
        let webp = b"RIFF\0\0\0\0WEBPVP8 ";
        assert!(
            data_uri(webp, 100, "image")
                .unwrap()
                .starts_with("data:image/webp;")
        );
        let avif = b"\0\0\0\x1cftypavif";
        assert!(
            data_uri(avif, 100, "image")
                .unwrap()
                .starts_with("data:image/avif;")
        );
        assert!(
            data_uri(&[0xFF, 0xD8, 0xFF, 0xE0], 100, "image")
                .unwrap()
                .ends_with("base64,/9j/4A==")
        );
    }

    #[test]
    fn unknown_or_large_images_are_user_errors() {
        let error = data_uri(b"plain text", 100, "emoji image").unwrap_err();
        assert!(error.is_user(), "{error}");
        let error = data_uri(&[0xFF, 0xD8, 0xFF, 0], 3, "emoji image").unwrap_err();
        assert!(error.is_user(), "{error}");
    }

    #[test]
    fn mp3_and_ogg_sounds_become_data_uris() {
        assert_eq!(
            sound_data_uri(b"ID3\x04", 100, "sound").unwrap(),
            "data:audio/mpeg;base64,SUQzBA=="
        );
        for frame in [[0xFF, 0xFB], [0xFF, 0xF3], [0xFF, 0xE2]] {
            assert!(
                sound_data_uri(&frame, 100, "sound")
                    .unwrap()
                    .starts_with("data:audio/mpeg;")
            );
        }
        assert!(
            sound_data_uri(b"OggS\0", 100, "sound")
                .unwrap()
                .starts_with("data:audio/ogg;")
        );
        let error = sound_data_uri(b"RIFF\0\0\0\0WAVE", 100, "sound").unwrap_err();
        assert!(error.is_user(), "{error}");
        let error = sound_data_uri(b"OggS\0", 4, "sound").unwrap_err();
        assert!(error.is_user(), "{error}");
    }
}

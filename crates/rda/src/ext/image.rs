//! Image and sound data for uploads that Discord takes inline in JSON
//! (emojis, webhook avatars, event covers, soundboard sounds), with errors
//! that name what is wrong with the file.

use rda_http::builders::{ImageData, SoundData};

use crate::error::{Error, Result};

/// For [`image_data`]: images whose largest size Discord does not document.
pub(super) const NO_LIMIT: usize = usize::MAX;

/// The image in `bytes`.
///
/// # Errors
///
/// A user error, naming `what`, for an image larger than `max_bytes` or
/// one that is not a PNG, JPEG, GIF, WebP or AVIF file.
pub(super) fn image_data(bytes: &[u8], max_bytes: usize, what: &str) -> Result<ImageData> {
    check_size(bytes, max_bytes, what)?;
    ImageData::new(bytes).map_err(|_| {
        Error::user(format!(
            "The {what} must be a PNG, JPEG, GIF, WebP or AVIF file."
        ))
    })
}

/// The sound in `bytes`, an MP3 or Ogg file.
///
/// # Errors
///
/// A user error, naming `what`, for a file larger than `max_bytes` or one
/// that is not an MP3 or Ogg file.
pub(super) fn sound_data(bytes: &[u8], max_bytes: usize, what: &str) -> Result<SoundData> {
    check_size(bytes, max_bytes, what)?;
    SoundData::new(bytes)
        .map_err(|_| Error::user(format!("The {what} must be an MP3 or Ogg file.")))
}

fn check_size(bytes: &[u8], max_bytes: usize, what: &str) -> Result {
    if bytes.len() > max_bytes {
        return Err(Error::user(format!(
            "The {what} is {} KiB; it can be at most {} KiB.",
            bytes.len().div_ceil(1024),
            max_bytes / 1024
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_or_large_files_are_user_errors() {
        let image = |bytes: &[u8], max| image_data(bytes, max, "emoji image").map(drop);
        let sound = |bytes: &[u8], max| sound_data(bytes, max, "sound").map(drop);
        for error in [
            image(b"plain text", 100),
            image(&[0xFF, 0xD8, 0xFF, 0], 3),
            sound(b"RIFF\0\0\0\0WAVE", 100),
            sound(b"OggS\0", 4),
        ] {
            let error = error.unwrap_err();
            assert!(error.is_user(), "{error}");
        }
        image(b"GIF89a!", 100).unwrap();
        sound(b"OggS\0", 5).unwrap();
    }
}

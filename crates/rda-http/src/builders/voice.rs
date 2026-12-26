//! Voice messages: [`VoiceMessage`], a recording sent as the playable
//! audio clip Discord's clients show with a waveform, rather than as an
//! ordinary file.
//!
//! Send one with [`Reply::voice_message`](super::Reply::voice_message).
//! RDA does not decode audio: the caller passes the recording's length
//! and its waveform, as a recorder or an audio library reports them.

use std::fmt;
use std::time::Duration;

use bytes::Bytes;

use super::ValidationError;
use super::upload::Upload;

// discord: discord-api-spec openapi.json, `MessageAttachmentRequest`:
// `waveform` is a string of at most 400 characters, the base64 encoding
// of at most 300 bytes.
/// The longest waveform a voice message may carry, in bytes (one byte per
/// sample).
pub const MAX_WAVEFORM_BYTES: usize = 300;

// discord: discord-api-spec openapi.json, `MessageAttachmentRequest`:
// `duration_secs` is between 0 and 2147483647.
/// The longest duration a voice message may state.
pub const MAX_DURATION: Duration = Duration::from_secs(2_147_483_647);

/// The file name voice messages are uploaded under.
const FILE_NAME: &str = "voice-message.ogg";

// discord: developers/resources/message.mdx, "Voice Messages": clients
// upload Opus audio in an OGG container.
/// The content type a voice message is sent with unless
/// [`VoiceMessage::content_type`] sets another.
pub const DEFAULT_CONTENT_TYPE: &str = "audio/ogg";

/// A voice message: one audio recording with its duration and waveform.
///
/// Discord's rules for voice messages, which
/// [`Reply::validate`](super::Reply::validate) checks before sending:
///
/// - The message carries the recording and nothing else: no text,
///   embeds, components, poll, stickers or other files.
/// - The file must be sent with an `audio/` content type; RDA sends
///   [`DEFAULT_CONTENT_TYPE`] (OGG, the container Discord's own clients
///   upload, with Opus audio) unless [`content_type`](Self::content_type)
///   says otherwise.
/// - The duration and the waveform are required. The waveform is a
///   preview of the whole recording, one byte (an amplitude, 0 to 255)
///   per sample. Discord's clients take at most one sample per 100
///   milliseconds and at most 256 samples; at most
///   [`MAX_WAVEFORM_BYTES`] are accepted. RDA base64-encodes it.
/// - A voice message cannot be edited once sent.
///
/// Voice messages can be sent as channel messages (to a channel or a
/// user, or as a reply to a received message) and as the initial
/// response to an interaction; followups and webhook messages do not
/// accept the voice message flag. In a server, sending one needs the
/// Send Voice Messages permission.
///
/// # Examples
///
/// ```
/// use std::time::Duration;
///
/// use rda_http::builders::Reply;
/// use rda_http::builders::voice::VoiceMessage;
///
/// # let recording: Vec<u8> = vec![0; 16];
/// // The amplitudes a recorder sampled, here a short rise and fall.
/// let waveform = vec![0, 40, 120, 255, 180, 60, 10];
/// let voice = VoiceMessage::new(recording, Duration::from_millis(3_400), waveform);
/// let reply = Reply::new().voice_message(voice);
/// assert!(reply.is_voice_message());
/// reply.validate().unwrap();
/// ```
#[derive(Clone, PartialEq)]
#[must_use]
pub struct VoiceMessage {
    audio: Bytes,
    metadata: VoiceMetadata,
}

impl VoiceMessage {
    /// A voice message of the recording `audio` (the file's bytes),
    /// `duration` long, with the `waveform` samples (one byte each).
    ///
    /// Nothing is checked here; [`validate`](Self::validate) (which
    /// [`Reply::validate`](super::Reply::validate) calls) checks the
    /// limits.
    pub fn new(audio: impl Into<Bytes>, duration: Duration, waveform: impl Into<Vec<u8>>) -> Self {
        Self {
            audio: audio.into(),
            metadata: VoiceMetadata {
                duration,
                waveform: waveform.into(),
                content_type: DEFAULT_CONTENT_TYPE.to_owned(),
            },
        }
    }

    /// Sets the content type the recording is sent with, such as
    /// `audio/mpeg`, replacing [`DEFAULT_CONTENT_TYPE`]. It must start
    /// with `audio/`, or Discord ignores the duration and waveform.
    pub fn content_type(mut self, content_type: impl Into<String>) -> Self {
        self.metadata.content_type = content_type.into();
        self
    }

    /// The recording's length.
    pub fn duration(&self) -> Duration {
        self.metadata.duration
    }

    /// The waveform samples, one byte each.
    pub fn waveform(&self) -> &[u8] {
        &self.metadata.waveform
    }

    /// The size of the recording in bytes.
    pub fn len(&self) -> usize {
        self.audio.len()
    }

    /// Whether the recording is empty.
    pub fn is_empty(&self) -> bool {
        self.audio.is_empty()
    }

    /// Checks the voice message against Discord's rules for its fields.
    ///
    /// # Errors
    ///
    /// An empty recording, a content type that does not start with
    /// `audio/` or holds control characters, a duration over
    /// [`MAX_DURATION`], or an empty waveform or one longer than
    /// [`MAX_WAVEFORM_BYTES`].
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.metadata.validate("attachments[0]", self.audio.len())
    }

    /// The file to upload, carrying the voice metadata.
    pub(super) fn into_upload(self) -> Upload {
        Upload::bytes(FILE_NAME, self.audio).voice(self.metadata)
    }
}

impl fmt::Debug for VoiceMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VoiceMessage")
            .field("len", &self.audio.len())
            .field("duration", &self.metadata.duration)
            .field("waveform_len", &self.metadata.waveform.len())
            .field("content_type", &self.metadata.content_type)
            .finish()
    }
}

/// What makes an uploaded file a voice message, kept on its [`Upload`].
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct VoiceMetadata {
    duration: Duration,
    waveform: Vec<u8>,
    content_type: String,
}

impl VoiceMetadata {
    /// The content type of the file part.
    pub(crate) fn content_type(&self) -> &str {
        &self.content_type
    }

    /// The fields of the file's attachment entry.
    pub(crate) fn attachment_fields(&self) -> [(&'static str, serde_json::Value); 2] {
        [
            ("duration_secs", self.duration.as_secs_f64().into()),
            ("waveform", crate::oauth::base64(&self.waveform).into()),
        ]
    }

    /// Checks the fields of the file at `path`, `len` bytes long.
    pub(crate) fn validate(&self, path: &str, len: usize) -> Result<(), ValidationError> {
        if len == 0 {
            return Err(ValidationError::invalid(
                path,
                "a voice message needs a recording; the audio is empty",
            ));
        }
        let subtype = self.content_type.strip_prefix("audio/").unwrap_or_default();
        let printable = self
            .content_type
            .bytes()
            .all(|byte| byte == b' ' || byte.is_ascii_graphic());
        if subtype.is_empty() || !printable {
            return Err(ValidationError::invalid(
                format!("{path}.content_type"),
                "a voice message needs an `audio/` content type, such as `audio/ogg`",
            ));
        }
        if self.duration > MAX_DURATION {
            return Err(ValidationError::new(
                format!("{path}.duration_secs"),
                "seconds",
                usize::try_from(MAX_DURATION.as_secs()).unwrap_or(usize::MAX),
                usize::try_from(self.duration.as_secs()).unwrap_or(usize::MAX),
            ));
        }
        if self.waveform.is_empty() {
            return Err(ValidationError::invalid(
                format!("{path}.waveform"),
                "a voice message needs a waveform; pass at least one sample",
            ));
        }
        if self.waveform.len() > MAX_WAVEFORM_BYTES {
            return Err(ValidationError::new(
                format!("{path}.waveform"),
                "waveform samples",
                MAX_WAVEFORM_BYTES,
                self.waveform.len(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builders::Reply;
    use rda_model::message::MessageFlags;

    fn voice() -> VoiceMessage {
        VoiceMessage::new("OggS", Duration::from_millis(2_500), [0u8, 128, 255])
    }

    #[test]
    fn the_recording_is_uploaded_as_audio_with_its_metadata() {
        let mut reply = Reply::new().voice_message(voice());
        reply.validate().unwrap();
        let files = reply.take_files();
        let payload = serde_json::to_vec(&reply.into_message(None, false)).unwrap();
        let body = crate::builders::upload::multipart(&payload, &files, None).unwrap();
        let text = String::from_utf8(body.bytes.to_vec()).unwrap();
        assert!(text.contains(
            r#""attachments":[{"duration_secs":2.5,"filename":"voice-message.ogg","id":0,"waveform":"AID/"}]"#
        ));
        assert!(text.contains(&format!(
            r#""flags":{}"#,
            MessageFlags::IS_VOICE_MESSAGE.bits()
        )));
        assert!(text.contains(
            "name=\"files[0]\"; filename=\"voice-message.ogg\"\r\nContent-Type: audio/ogg\r\n"
        ));
    }

    #[test]
    fn a_voice_message_carries_nothing_else() {
        let reply = || Reply::new().voice_message(voice());
        let error = reply().content("Listen!").validate().unwrap_err();
        assert_eq!(error.path, "content");
        let error = reply()
            .file(Upload::bytes("notes.txt", "x"))
            .validate()
            .unwrap_err();
        assert_eq!(error.path, "attachments");
        let sticker = rda_model::id::StickerId::new(1).unwrap();
        assert_eq!(
            reply().sticker(sticker).validate().unwrap_err().path,
            "sticker_ids"
        );
        // The flag alone, without a recording, is not a voice message.
        let flag_only = Reply::new().flags(MessageFlags::IS_VOICE_MESSAGE);
        assert_eq!(flag_only.validate().unwrap_err().path, "attachments");
        // Attaching the recording replaces earlier files.
        let replaced = Reply::new()
            .file(Upload::bytes("old.txt", "x"))
            .voice_message(voice());
        assert_eq!(replaced.attached_files().len(), 1);
        replaced.validate().unwrap();
        // And it cannot be edited.
        assert_eq!(reply().validate_edit().unwrap_err().path, "flags");
    }

    #[test]
    fn the_metadata_is_checked() {
        let error = |voice: VoiceMessage| voice.validate().unwrap_err().path;
        let empty = VoiceMessage::new(Bytes::new(), Duration::from_secs(1), [1u8]);
        assert_eq!(error(empty), "attachments[0]");
        assert_eq!(
            error(voice().content_type("video/mp4")),
            "attachments[0].content_type"
        );
        assert_eq!(
            error(voice().content_type("audio/ogg\r\nX: 1")),
            "attachments[0].content_type"
        );
        assert_eq!(
            error(voice().content_type("audio/")),
            "attachments[0].content_type"
        );
        voice().content_type("audio/mpeg").validate().unwrap();
        let long = VoiceMessage::new("OggS", MAX_DURATION + Duration::from_secs(1), [1u8]);
        assert_eq!(error(long), "attachments[0].duration_secs");
        let silent = VoiceMessage::new("OggS", Duration::from_secs(1), Vec::new());
        assert_eq!(error(silent), "attachments[0].waveform");
        let samples = vec![7u8; MAX_WAVEFORM_BYTES];
        VoiceMessage::new("OggS", Duration::from_secs(30), samples.clone())
            .validate()
            .unwrap();
        let mut too_many = samples;
        too_many.push(7);
        let too_many = VoiceMessage::new("OggS", Duration::from_secs(30), too_many);
        let error = too_many.validate().unwrap_err();
        assert_eq!((error.limit, error.actual), (300, 301));
        // 300 bytes encode to the 400 base64 characters Discord accepts.
        assert_eq!(crate::oauth::base64(&[7u8; MAX_WAVEFORM_BYTES]).len(), 400);
    }
}

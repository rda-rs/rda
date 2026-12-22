//! Files of messages and of command options are the same thing.

use super::{Attachment, MessageAttachment};

/// A message's file as the type command options and modals give, so one
/// function handles both.
///
/// ```
/// use rda_model::message::{Attachment, Message};
///
/// fn first_file(message: &Message) -> Option<Attachment> {
///     message.attachments.first().cloned().map(Attachment::from)
/// }
/// ```
impl From<MessageAttachment> for Attachment {
    fn from(file: MessageAttachment) -> Self {
        // Every field is named, so a field added to only one of the types
        // does not get lost unnoticed.
        let MessageAttachment {
            application,
            clip_created_at,
            clip_participants,
            content_type,
            description,
            duration_secs,
            ephemeral,
            filename,
            flags,
            height,
            id,
            placeholder,
            placeholder_version,
            proxy_url,
            size,
            title,
            url,
            waveform,
            width,
            extra,
        } = file;
        Self {
            application,
            clip_created_at,
            clip_participants,
            content_type,
            description,
            duration_secs,
            ephemeral,
            filename,
            flags,
            height,
            id,
            placeholder,
            placeholder_version,
            proxy_url,
            size,
            title,
            url,
            waveform,
            width,
            extra,
        }
    }
}

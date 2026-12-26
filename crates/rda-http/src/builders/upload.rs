//! Files sent with a message: [`Upload`], and the `multipart/form-data`
//! body that carries them.

use std::fmt;

use bytes::Bytes;

use crate::client::Body;

// discord: developers/reference.mdx, "Uploading Files": the default
// per-file limit is 20 MiB (more with Nitro or a boosted server; an
// interaction says its own limit in `attachment_size_limit`).
/// The size limit of one file in a server without boosts. A boosted server
/// takes larger ones
/// ([`max_upload_bytes`](rda_model::user::PremiumGuildTier::max_upload_bytes)),
/// so this is not checked before sending.
pub const DEFAULT_FILE_LIMIT: usize = 20 * 1024 * 1024;

// discord: developers/resources/message.mdx, "Create Message",
// "Limitations": the whole request is at most 25 MiB; and the attachment
// list holds at most 10 files.
/// The largest request body a message may have, files included.
pub const MAX_REQUEST_BYTES: usize = 25 * 1024 * 1024;
/// The most files in one message.
pub const MAX_FILES: usize = 10;
// discord: discord-api-spec openapi.json, MessageAttachmentRequest.
/// The longest description of a file, in characters.
pub const MAX_DESCRIPTION_CHARS: usize = 1024;
/// The longest title of a file, in characters.
pub const MAX_TITLE_CHARS: usize = 1024;

/// A file to send with a message, such as an image or a log.
///
/// Attach it with [`Reply::file`](super::Reply::file). In an embed or a
/// component, refer to it as `attachment://<name>` using
/// [`name`](Self::name), which is the file name after cleaning.
///
/// The bytes are held in memory; a message whose files are larger than
/// [`MAX_REQUEST_BYTES`] together is refused before sending
/// ([`Reply::validate`](super::Reply::validate)).
///
/// # Examples
///
/// ```
/// use rda_http::builders::upload::Upload;
///
/// let log = Upload::bytes("build log.txt", "all green").description("The build log");
/// assert_eq!(log.name(), "build_log.txt");
/// ```
#[derive(Clone, PartialEq)]
#[must_use]
pub struct Upload {
    name: String,
    data: Bytes,
    title: Option<String>,
    description: Option<String>,
    spoiler: bool,
    /// Set for the recording of a voice message.
    voice: Option<super::voice::VoiceMetadata>,
}

impl Upload {
    /// A file named `name` with the contents `data`.
    ///
    /// The name is cleaned to the characters Discord keeps
    /// (`A-Z a-z 0-9 . _ -`; anything else becomes `_`), so the
    /// `attachment://` reference matches what Discord stores. An empty name
    /// becomes `file`.
    pub fn bytes(name: impl AsRef<str>, data: impl Into<Bytes>) -> Self {
        Self {
            name: clean_name(name.as_ref()),
            data: data.into(),
            title: None,
            description: None,
            spoiler: false,
            voice: None,
        }
    }

    /// A file read from `path`, named after its file name.
    ///
    /// # Errors
    ///
    /// When the file cannot be read.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn path(path: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        let path = path.as_ref();
        let data = std::fs::read(path)?;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        Ok(Self::bytes(name, data))
    }

    /// Sets a title for the file, at most [`MAX_TITLE_CHARS`] characters.
    /// The [name](Self::name) stays as it is.
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Sets the file's description (alt text), read by screen readers; at
    /// most [`MAX_DESCRIPTION_CHARS`] characters.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    /// Hides the file behind a spoiler.
    pub fn spoiler(self) -> Self {
        self.spoiler_if(true)
    }

    /// Hides the file behind a spoiler if `condition` is true and shows it
    /// openly if it is false, undoing an earlier
    /// [`spoiler`](Self::spoiler). Use it when the user chooses whether
    /// an upload is a spoiler.
    pub fn spoiler_if(mut self, condition: bool) -> Self {
        self.spoiler = condition;
        self
    }

    /// Makes the file the recording of a voice message.
    pub(crate) fn voice(mut self, metadata: super::voice::VoiceMetadata) -> Self {
        self.voice = Some(metadata);
        self
    }

    /// The voice message metadata, for the recording of one.
    pub(crate) fn voice_metadata(&self) -> Option<&super::voice::VoiceMetadata> {
        self.voice.as_ref()
    }

    /// The description (alt text), if one is set.
    pub(crate) fn description_text(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// The title, if one is set.
    pub(crate) fn title_text(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// The file name as sent, for `attachment://` references.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The size in bytes.
    pub fn len(&self) -> usize {
        self.data.len()
    }

    /// Whether the file is empty.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
}

impl fmt::Debug for Upload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Upload")
            .field("name", &self.name)
            .field("len", &self.data.len())
            .field("title", &self.title)
            .field("description", &self.description)
            .field("spoiler", &self.spoiler)
            .field("voice", &self.voice.is_some())
            .finish()
    }
}

/// `name` with everything replaced that Discord would change in the name of a
/// file, so that `attachment://` URLs still find it.
pub(super) fn clean_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '.' | '_' | '-' => c,
            _ => '_',
        })
        .collect();
    if cleaned.is_empty() {
        "file".to_owned()
    } else {
        cleaned
    }
}

/// Boundaries to choose from; one that occurs in no part is used.
const BOUNDARIES: [(&str, &str); 8] = [
    (
        "rda-5b1f0c7e9d2a4836",
        "multipart/form-data; boundary=rda-5b1f0c7e9d2a4836",
    ),
    (
        "rda-c48e2f61a07d93b5",
        "multipart/form-data; boundary=rda-c48e2f61a07d93b5",
    ),
    (
        "rda-0e9a7d3c5f81b264",
        "multipart/form-data; boundary=rda-0e9a7d3c5f81b264",
    ),
    (
        "rda-9d3e51a8c02f7b64",
        "multipart/form-data; boundary=rda-9d3e51a8c02f7b64",
    ),
    (
        "rda-71f4b0c6e83a2d95",
        "multipart/form-data; boundary=rda-71f4b0c6e83a2d95",
    ),
    (
        "rda-e2a85d197c4b0f36",
        "multipart/form-data; boundary=rda-e2a85d197c4b0f36",
    ),
    (
        "rda-46c0f9e3b7182ad5",
        "multipart/form-data; boundary=rda-46c0f9e3b7182ad5",
    ),
    (
        "rda-b8072c5ad9e1f643",
        "multipart/form-data; boundary=rda-b8072c5ad9e1f643",
    ),
];

/// Wraps the JSON message `payload` and `files` into a multipart body:
/// `payload_json` with an `attachments` list (`id` = the file's index),
/// then `files[n]`. With `inside`, the list goes into that object of the
/// payload (created if missing) instead of the top level: an interaction
/// callback carries its message in `data`. Attachments the payload lists
/// already stay in it, such as those an edit keeps.
///
/// # Errors
///
/// [`MultipartError::NotAnObject`] when `payload` (or the `inside`
/// member) is not a JSON object; [`MultipartError::Boundary`] when every
/// boundary occurs in the data (only for data made to contain them all).
///
/// The output depends only on the input, so encoding the same message
/// twice (a retried request) gives the same bytes.
pub(crate) fn multipart(
    payload: &[u8],
    files: &[Upload],
    inside: Option<&str>,
) -> Result<Body, MultipartError> {
    use MultipartError::NotAnObject;
    let mut json: serde_json::Value = if payload.is_empty() {
        serde_json::Value::Object(serde_json::Map::new())
    } else {
        serde_json::from_slice(payload).map_err(|_| NotAnObject)?
    };
    let attachments = files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            let mut attachment = serde_json::json!({ "id": index, "filename": file.name });
            if let Some(title) = &file.title {
                attachment["title"] = title.as_str().into();
            }
            if let Some(description) = &file.description {
                attachment["description"] = description.as_str().into();
            }
            if file.spoiler {
                attachment["is_spoiler"] = true.into();
            }
            if let Some(voice) = &file.voice {
                for (key, value) in voice.attachment_fields() {
                    attachment[key] = value;
                }
            }
            attachment
        })
        .collect::<Vec<_>>();
    let mut message = json.as_object_mut().ok_or(NotAnObject)?;
    if let Some(key) = inside {
        message = message
            .entry(key)
            .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()))
            .as_object_mut()
            .ok_or(NotAnObject)?;
    }
    // An edit may list the files of the message it keeps, and a raw body may
    // describe the new ones itself.
    let list = message
        .entry("attachments")
        .and_modify(|list| {
            if list.is_null() {
                *list = serde_json::Value::Array(Vec::new());
            }
        })
        .or_insert_with(|| serde_json::Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or(NotAnObject)?;
    for attachment in attachments {
        let index = attachment["id"].to_string();
        let same = list.iter_mut().find(|listed| match &listed["id"] {
            serde_json::Value::String(id) => *id == index,
            id => *id == attachment["id"],
        });
        match same.and_then(serde_json::Value::as_object_mut) {
            Some(listed) => {
                for (key, value) in attachment.as_object().into_iter().flatten() {
                    listed.entry(key).or_insert_with(|| value.clone());
                }
            }
            None => list.push(attachment),
        }
    }
    let payload = serde_json::to_vec(&json).map_err(|_| NotAnObject)?;
    let (boundary, content_type) = BOUNDARIES
        .into_iter()
        .find(|(boundary, _)| {
            let needle = boundary.as_bytes();
            !contains(&payload, needle) && files.iter().all(|file| !contains(&file.data, needle))
        })
        .ok_or(MultipartError::Boundary)?;
    let mut body =
        Vec::with_capacity(payload.len() + files.iter().map(Upload::len).sum::<usize>() + 512);
    part(
        &mut body,
        boundary,
        "payload_json",
        None,
        Some("application/json"),
        &payload,
    );
    for (index, file) in files.iter().enumerate() {
        let name = format!("files[{index}]");
        part(
            &mut body,
            boundary,
            &name,
            Some(&file.name),
            Some(
                file.voice
                    .as_ref()
                    .map_or("application/octet-stream", |voice| voice.content_type()),
            ),
            &file.data,
        );
    }
    finish(&mut body, boundary);
    Ok(Body {
        bytes: body.into(),
        content_type,
    })
}

/// The JSON and the files of a message body that [`multipart`] or a plain
/// JSON body made. Descriptions and spoiler marks stay in the JSON's
/// `attachments`.
pub(crate) fn read(body: &Body) -> (serde_json::Value, Vec<Upload>) {
    use serde_json::Value;
    let json = |bytes: &[u8]| serde_json::from_slice(bytes).unwrap_or(Value::Null);
    let Some(boundary) = body
        .content_type
        .strip_prefix("multipart/form-data; boundary=")
    else {
        return (json(&body.bytes), Vec::new());
    };
    let delimiter = format!("--{boundary}");
    let (mut payload, mut files) = (Value::Null, Vec::new());
    let mut rest = &body.bytes[..];
    while let Some(start) = position(rest, delimiter.as_bytes()) {
        let part = &rest[start + delimiter.len()..];
        // Each part ends with the line break before the next delimiter.
        let end = position(part, delimiter.as_bytes()).unwrap_or(part.len());
        rest = &part[end..];
        let part = &part[..end];
        let Some(head) = position(part, b"\r\n\r\n") else {
            continue;
        };
        let data = &part[head + 4..];
        let data = data.strip_suffix(b"\r\n").unwrap_or(data);
        let head = String::from_utf8_lossy(&part[..head]);
        let name = head
            .split_once("filename=\"")
            .and_then(|(_, rest)| rest.split('"').next());
        if head.contains(r#"name="payload_json""#) {
            payload = json(data);
        } else if let Some(name) = name {
            files.push(Upload::bytes(name, body.bytes.slice_ref(data)));
        }
    }
    (payload, files)
}

/// Where `needle` begins in `haystack`.
fn position(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// A multipart body of plain form `fields` followed by `file` in the field
/// `file_field`, for the endpoints that take a form instead of JSON. The
/// file's description and spoiler mark have no place in a form and are
/// left out.
///
/// # Errors
///
/// [`MultipartError::Boundary`] when every boundary occurs in the data.
pub(crate) fn form(
    fields: &[(&str, &str)],
    file_field: &str,
    file: &Upload,
) -> Result<Body, MultipartError> {
    let (boundary, content_type) = BOUNDARIES
        .into_iter()
        .find(|(boundary, _)| {
            let needle = boundary.as_bytes();
            !contains(&file.data, needle)
                && fields
                    .iter()
                    .all(|(_, value)| !contains(value.as_bytes(), needle))
        })
        .ok_or(MultipartError::Boundary)?;
    let mut body = Vec::with_capacity(file.len() + 1024);
    for (name, value) in fields {
        part(&mut body, boundary, name, None, None, value.as_bytes());
    }
    part(
        &mut body,
        boundary,
        file_field,
        Some(&file.name),
        Some(file_type(&file.data)),
        &file.data,
    );
    finish(&mut body, boundary);
    Ok(Body {
        bytes: body.into(),
        content_type,
    })
}

/// The content type of a file in a form, from its first bytes: the image
/// types Discord takes, or JSON (a Lottie sticker).
fn file_type(data: &[u8]) -> &'static str {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if data.starts_with(b"GIF8") {
        "image/gif"
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else if data.trim_ascii_start().starts_with(b"{") {
        "application/json"
    } else if data.starts_with(USER_ID_CSV_HEADER.as_bytes()) {
        "text/csv"
    } else {
        "application/octet-stream"
    }
}

/// The first line of the user ID lists Discord reads and returns.
// discord: developers/resources/invite.mdx, "Get Target Users": "a CSV file
// with the header `user_id` and each user ID on its own line".
pub(crate) const USER_ID_CSV_HEADER: &str = "user_id\n";

/// Why a message and its files could not be made into a multipart body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MultipartError {
    /// The message is not a JSON object.
    NotAnObject,
    /// The message or a file contains every boundary there is to choose
    /// from.
    Boundary,
}

impl MultipartError {
    /// What went wrong, for an invalid-request error.
    pub(crate) fn message(self) -> &'static str {
        match self {
            Self::NotAnObject => "the message body cannot carry files",
            Self::Boundary => {
                "a file or the message contains every multipart boundary the client can use, so \
                 it cannot be sent as an attachment; change the file's bytes"
            }
        }
    }
}

/// Writes the closing boundary.
fn finish(body: &mut Vec<u8>, boundary: &str) {
    body.extend_from_slice(b"--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"--\r\n");
}

fn part(
    body: &mut Vec<u8>,
    boundary: &str,
    name: &str,
    filename: Option<&str>,
    content_type: Option<&str>,
    data: &[u8],
) {
    body.extend_from_slice(b"--");
    body.extend_from_slice(boundary.as_bytes());
    body.extend_from_slice(b"\r\nContent-Disposition: form-data; name=\"");
    body.extend_from_slice(name.as_bytes());
    if let Some(filename) = filename {
        // Cleaned names hold no quotes or line breaks.
        body.extend_from_slice(b"\"; filename=\"");
        body.extend_from_slice(filename.as_bytes());
    }
    body.push(b'"');
    if let Some(content_type) = content_type {
        body.extend_from_slice(b"\r\nContent-Type: ");
        body.extend_from_slice(content_type.as_bytes());
    }
    body.extend_from_slice(b"\r\n\r\n");
    body.extend_from_slice(data);
    body.extend_from_slice(b"\r\n");
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned_for_attachment_references() {
        assert_eq!(
            Upload::bytes("my report (final).pdf", "x").name(),
            "my_report__final_.pdf"
        );
        assert_eq!(Upload::bytes("", "x").name(), "file");
        assert_eq!(Upload::bytes("Über.png", "x").name(), "_ber.png");
    }

    #[test]
    fn spoiler_with_a_condition_matches_the_plain_setter() {
        let upload = || Upload::bytes("a.png", "x");
        assert!(upload().spoiler_if(true) == upload().spoiler());
        assert!(upload().spoiler().spoiler_if(false) == upload());
    }

    #[test]
    fn data_with_every_boundary_is_refused_with_a_reason() {
        let all: Vec<u8> = BOUNDARIES
            .iter()
            .flat_map(|(boundary, _)| boundary.bytes())
            .collect();
        let error = multipart(b"{}", &[Upload::bytes("all.bin", all)], None).unwrap_err();
        assert_eq!(error, MultipartError::Boundary);
        assert_eq!(
            multipart(b"[1]", &[Upload::bytes("a.txt", "a")], None).unwrap_err(),
            MultipartError::NotAnObject
        );
    }

    #[test]
    fn a_body_is_read_back_as_it_was_made() {
        let files = [
            Upload::bytes("a.txt", "one\r\n--two\r\n"),
            Upload::bytes("b.bin", vec![0, 13, 10, 255]),
        ];
        let body = multipart(br#"{"content":"hi"}"#, &files, None).unwrap();
        let (json, read_files) = read(&body);
        assert_eq!(json["content"], "hi");
        assert_eq!(json["attachments"][1]["filename"], "b.bin");
        assert_eq!(read_files, files);
        let (json, none) = read(&Body::json(r#"{"content":"alone"}"#));
        assert_eq!(json["content"], "alone");
        assert!(none.is_empty());
    }

    #[test]
    fn multipart_carries_the_payload_and_each_file() {
        let files = [
            Upload::bytes("a.txt", "first").description("The first"),
            Upload::bytes("b.png", "second").spoiler(),
        ];
        let body = multipart(br#"{"content":"hi"}"#, &files, None).unwrap();
        let boundary = body.content_type.rsplit('=').next().unwrap();
        let text = String::from_utf8(body.bytes.to_vec()).unwrap();
        let parts: Vec<_> = text.split(&format!("--{boundary}")).collect();
        assert_eq!(parts.len(), 5, "empty start, payload, two files, end");
        assert!(parts[1].contains(r#"name="payload_json""#));
        assert!(parts[1].contains(
            r#"{"attachments":[{"description":"The first","filename":"a.txt","id":0},{"filename":"b.png","id":1,"is_spoiler":true}],"content":"hi"}"#
        ));
        assert!(parts[2].contains(r#"name="files[0]"; filename="a.txt""#));
        assert!(parts[2].ends_with("\r\n\r\nfirst\r\n"));
        assert!(parts[3].contains(r#"name="files[1]"; filename="b.png""#));
        assert_eq!(parts[4], "--\r\n");
    }

    #[test]
    fn a_boundary_in_the_data_is_avoided() {
        let tricky = Upload::bytes("x.bin", BOUNDARIES[0].0);
        let body = multipart(b"{}", &[tricky], None).unwrap();
        assert_eq!(body.content_type, BOUNDARIES[1].1);
    }

    #[test]
    fn callback_attachments_go_inside_data_and_encode_the_same_twice() {
        let files = [Upload::bytes("chart.png", "png")];
        let payload = br#"{"type":4,"data":{"content":"hi"}}"#;
        let body = multipart(payload, &files, Some("data")).unwrap();
        let text = String::from_utf8(body.bytes.to_vec()).unwrap();
        assert!(text.contains(
            r#"{"data":{"attachments":[{"filename":"chart.png","id":0}],"content":"hi"},"type":4}"#
        ));
        let again = multipart(payload, &files, Some("data")).unwrap();
        assert_eq!(body.bytes, again.bytes, "a retry resends the same body");

        // The kept file of an edit stays, and a file described already is
        // not listed twice.
        let kept = br#"{"attachments":[{"id":"900"},{"id":"0","description":"Mine"}]}"#;
        let body = multipart(kept, &files, None).unwrap();
        let text = String::from_utf8_lossy(&body.bytes).into_owned();
        assert_eq!(text.matches(r#""filename":""#).count(), 1, "{text}");
        assert!(text.contains(r#"{"id":"900"}"#), "{text}");
        assert!(text.contains(r#""description":"Mine""#), "{text}");

        let without_data = multipart(br#"{"type":7}"#, &files, Some("data")).unwrap();
        let text = String::from_utf8(without_data.bytes.to_vec()).unwrap();
        assert!(
            text.contains(r#"{"data":{"attachments":[{"filename":"chart.png","id":0}]},"type":7}"#)
        );
        assert!(multipart(br#"{"data":1}"#, &files, Some("data")).is_err());
    }

    #[test]
    fn a_new_file_can_be_described_by_its_number() {
        let entry = crate::api::MessageAttachmentRequest::new(0).title("A title");
        assert_eq!(
            serde_json::to_string(&entry).unwrap(),
            r#"{"id":0,"title":"A title"}"#
        );
        let files = [Upload::bytes("a.txt", "a").title("The first")];
        let body = multipart(br#"{}"#, &files, None).unwrap();
        let text = String::from_utf8_lossy(&body.bytes).into_owned();
        assert!(text.contains(r#""title":"The first""#), "{text}");
    }
}

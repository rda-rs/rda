//! The recording file format: writing ([`Writer`]) and reading
//! ([`Recording`]).

use std::fmt;
use std::io::{self, BufWriter, Write as _};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use rda_base::time::Wall;
use rda_http::route::{Method, Route};
use rda_http::transport::TransportErrorKind;
use rda_model::timestamp::Timestamp;
use serde_json::{Map, Value, json};

use super::redact::Redactor;

/// The `format` value of the header line.
const FORMAT: &str = "rda-recording";
/// The version of the format this code writes.
const VERSION: u64 = 2;
/// The oldest version this code reads. Version 1 differs only in having
/// no Reconnect and Invalid Session frames.
const OLDEST_VERSION: u64 = 1;

/// The response headers a recording keeps: what the rate limiter and the
/// body parser read. Everything else (cookies, Cloudflare IDs) is dropped.
fn is_kept_header(name: &str) -> bool {
    name.starts_with("x-ratelimit-") || matches!(name, "retry-after" | "content-type")
}

/// The headers of a response worth recording.
pub(super) fn kept_headers(headers: &http::HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter(|(name, _)| is_kept_header(name.as_str()))
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect()
}

/// An entry on its way to the writer thread, not yet redacted.
pub(super) enum Item {
    Gateway {
        at: Duration,
        shard: u32,
        frame: Bytes,
    },
    Rest {
        at: Duration,
        method: http::Method,
        path: String,
        query: Option<String>,
        request: Bytes,
        status: Option<u16>,
        headers: Vec<(String, String)>,
        response: Bytes,
        error: Option<TransportErrorKind>,
    },
}

/// Redacts items and writes them as lines.
pub(super) struct Writer {
    out: BufWriter<std::fs::File>,
    redactor: Redactor,
    written: u64,
    max_bytes: u64,
    full: Arc<AtomicBool>,
}

impl Writer {
    /// A writer that starts `file` with the header line.
    pub(super) fn new(
        file: std::fs::File,
        started_at: Wall,
        keep_content: bool,
        max_bytes: u64,
        full: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let mut writer = Self {
            out: BufWriter::new(file),
            redactor: Redactor::new(keep_content),
            written: 0,
            max_bytes,
            full,
        };
        let header = json!({
            "format": FORMAT,
            "version": VERSION,
            "started_at": started_at.as_unix_millis(),
            "keep_content": keep_content,
        });
        writer.line(&header)?;
        writer.out.flush()?;
        Ok(writer)
    }

    pub(super) fn write(&mut self, item: Item) {
        if self.full.load(Ordering::Relaxed) {
            return;
        }
        let Some(line) = self.entry(item) else { return };
        if let Err(error) = self.line(&line) {
            tracing::warn!(%error, "cannot write to the recording; recording stops");
            self.full.store(true, Ordering::Relaxed);
        }
    }

    pub(super) fn flush(&mut self) {
        let _ = self.out.flush();
    }

    fn line(&mut self, value: &Value) -> io::Result<()> {
        let mut text = value.to_string();
        text.push('\n');
        let len = text.len() as u64;
        if self.written.saturating_add(len) > self.max_bytes {
            tracing::warn!(
                max_bytes = self.max_bytes,
                "the recording reached its size limit; recording stops"
            );
            self.full.store(true, Ordering::Relaxed);
            return Ok(());
        }
        self.written += len;
        self.out.write_all(text.as_bytes())
    }

    fn entry(&mut self, item: Item) -> Option<Value> {
        match item {
            Item::Gateway { at, shard, frame } => {
                let mut frame: Value = serde_json::from_slice(&frame).ok()?;
                self.redactor.redact(&mut frame);
                Some(json!({"at": millis(at), "kind": "gateway", "shard": shard, "frame": frame}))
            }
            Item::Rest {
                at,
                method,
                path,
                query,
                request,
                status,
                headers,
                response,
                error,
            } => {
                let route = parse_method(method.as_str())
                    .and_then(|method| Route::recognize(method, &api_path(&path)))
                    .map(|route| route.template());
                let mut entry = Map::new();
                entry.insert("at".into(), millis(at).into());
                entry.insert("kind".into(), "rest".into());
                entry.insert("method".into(), method.as_str().into());
                // Never the raw path: it can hold webhook and interaction
                // tokens. An unrecognized path is recorded as unknown.
                entry.insert("route".into(), route.map_or(Value::Null, Value::from));
                if let Some(query) = query {
                    entry.insert("query".into(), self.query(&query).into());
                }
                entry.insert("request".into(), self.body(&request));
                entry.insert("status".into(), status.map_or(Value::Null, Value::from));
                if !headers.is_empty() {
                    let headers: Map<String, Value> = headers
                        .into_iter()
                        .map(|(name, value)| (name, value.into()))
                        .collect();
                    entry.insert("headers".into(), headers.into());
                }
                entry.insert("response".into(), self.body(&response));
                if let Some(error) = error {
                    entry.insert("error".into(), error_name(error).into());
                }
                Some(entry.into())
            }
        }
    }

    /// A body as JSON, redacted; a non-JSON body (an upload) as its size.
    fn body(&mut self, body: &Bytes) -> Value {
        if body.is_empty() {
            return Value::Null;
        }
        match serde_json::from_slice::<Value>(body) {
            Ok(mut value) => {
                self.redactor.redact(&mut value);
                json!({"json": value})
            }
            Err(_) => json!({"bytes": body.len()}),
        }
    }

    /// The query string with secrets and searched texts redacted and IDs
    /// remapped.
    fn query(&self, query: &str) -> String {
        query
            .split('&')
            .map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                match self.redactor.query_value(name, &decoded(value)) {
                    Some(new) => format!("{name}={}", encoded(&new)),
                    None => pair.to_owned(),
                }
            })
            .collect::<Vec<_>>()
            .join("&")
    }
}

/// The text of the query value `value`.
fn decoded(value: &str) -> String {
    let mut bytes = Vec::with_capacity(value.len());
    let mut rest = value.as_bytes();
    while let [first, tail @ ..] = rest {
        let hex = tail
            .get(..2)
            .filter(|_| *first == b'%')
            .and_then(|hex| std::str::from_utf8(hex).ok())
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        let (byte, next) = match hex {
            Some(byte) => (byte, &tail[2..]),
            None if *first == b'+' => (b' ', tail),
            None => (*first, tail),
        };
        bytes.push(byte);
        rest = next;
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `text` as the value of a query parameter.
fn encoded(text: &str) -> String {
    use std::fmt::Write as _;

    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn error_name(kind: TransportErrorKind) -> &'static str {
    match kind {
        TransportErrorKind::Connect => "connect",
        TransportErrorKind::Timeout => "timeout",
        TransportErrorKind::BodyTooLarge => "body_too_large",
        _ => "other",
    }
}

/// The kind that [`error_name`] wrote as `name`; one from a newer version is
/// [`Other`](TransportErrorKind::Other).
fn error_kind(name: &str) -> TransportErrorKind {
    match name {
        "connect" => TransportErrorKind::Connect,
        "timeout" => TransportErrorKind::Timeout,
        "body_too_large" => TransportErrorKind::BodyTooLarge,
        _ => TransportErrorKind::Other,
    }
}

/// The method named `text`, if Discord's API uses it.
pub(crate) fn parse_method(text: &str) -> Option<Method> {
    Some(match text {
        "GET" => Method::Get,
        "POST" => Method::Post,
        "PUT" => Method::Put,
        "PATCH" => Method::Patch,
        "DELETE" => Method::Delete,
        _ => return None,
    })
}

/// `path` without the `/api/v10` prefix.
fn api_path(path: &str) -> String {
    let rest = path.strip_prefix("/api").unwrap_or(path);
    if let Some(stripped) = rest.strip_prefix("/v")
        && let Some((version, tail)) = stripped.split_once('/')
        && !version.is_empty()
        && version.bytes().all(|byte| byte.is_ascii_digit())
    {
        return format!("/{tail}");
    }
    rest.to_owned()
}

/// A recording read back from its file.
///
/// # Format
///
/// A recording is [JSON Lines](https://jsonlines.org): one JSON object
/// per line, UTF-8. The first line is the header:
///
/// ```json
/// {"format":"rda-recording","version":2,"started_at":1767225600000,"keep_content":false}
/// ```
///
/// `started_at` is the wall time the recording started, in Unix
/// milliseconds. Every further line is an entry; `at` is the time since
/// `started_at` in milliseconds:
///
/// ```json
/// {"at":12,"kind":"gateway","shard":0,"frame":{"op":0,"t":"MESSAGE_CREATE","s":5,"d":{}}}
/// {"at":14,"kind":"gateway","shard":0,"frame":{"op":7,"d":null}}
/// {"at":15,"kind":"rest","method":"POST","route":"/channels/{channel_id}/messages",
///  "request":{"json":{}},"status":200,"headers":{"x-ratelimit-remaining":"4"},
///  "response":{"json":{}}}
/// ```
///
/// A gateway entry holds a whole frame: a dispatch (opcode 0), or, since
/// version 2, a Reconnect (opcode 7) or an Invalid Session (opcode 9,
/// `d` telling whether the session could be resumed); see
/// [`GatewayEntry::signal`]. A REST entry holds the
/// method, the route template (never the raw path; `null` when RDA did
/// not recognize it), the query (if any), the request and response
/// bodies (`null` when empty, `{"json": ..}` for JSON, `{"bytes": n}`
/// for anything else, such as uploads), the status (`null` with an
/// `error` of `connect`, `timeout`, `body_too_large` or `other` when no
/// response came) and the rate limit and content type headers. Request
/// headers are never recorded. All payloads are redacted (see
/// [`Redactor`]).
///
/// The version increases when the format changes; readers refuse
/// versions newer than they know and read every older one. New keys may
/// appear in a version and are ignored by older readers.
///
/// | Version | Change |
/// |---|---|
/// | 1 | Dispatches and REST exchanges |
/// | 2 | Also Reconnect (opcode 7) and Invalid Session (opcode 9) frames |
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Recording {
    /// The format version the file was written in (1 or 2); older
    /// versions lack some kinds of entries (see the table above).
    pub version: u64,
    /// When the recording started.
    pub started_at: Timestamp,
    /// Whether message content was kept.
    pub keep_content: bool,
    /// The entries, in the order they were written.
    pub entries: Vec<Entry>,
}

/// One line of a [`Recording`] after the header.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Entry {
    /// A gateway frame: a dispatch, a Reconnect or an Invalid Session.
    Gateway(GatewayEntry),
    /// A REST exchange.
    Rest(RestEntry),
}

impl Entry {
    /// The time since the recording started.
    pub fn at(&self) -> Duration {
        match self {
            Self::Gateway(entry) => entry.at,
            Self::Rest(entry) => entry.at,
        }
    }
}

/// A recorded gateway frame: a dispatch, or a Reconnect or Invalid
/// Session frame (see [`signal`](Self::signal)).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct GatewayEntry {
    /// The time since the recording started.
    pub at: Duration,
    /// The shard that received it.
    pub shard: u32,
    /// The whole frame (`op`, `t`, `s`, `d`), redacted.
    pub frame: Value,
}

/// How Discord ended a session or a connection, as recorded in a
/// [`GatewayEntry`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GatewaySignal {
    /// Opcode 7: Discord asked the shard to reconnect and resume its
    /// session. The events of the session continue after the resume.
    Reconnect,
    /// Opcode 9: Discord invalidated the session, or refused to start or
    /// resume one.
    InvalidSession {
        /// Whether the session may be resumed (`d` of the frame). When
        /// `false`, the shard starts a new session: the events between
        /// the two sessions are lost, and sequence numbers start over
        /// after the next `READY`.
        resumable: bool,
    },
}

impl GatewayEntry {
    /// The opcode (`op`): `0` for a dispatch, `7` for a Reconnect, `9` for
    /// an Invalid Session.
    pub fn op(&self) -> Option<u64> {
        self.frame.get("op")?.as_u64()
    }

    /// Whether the frame is a dispatch (opcode 0), an event for the bot.
    pub fn is_dispatch(&self) -> bool {
        self.op() == Some(0)
    }

    /// The Reconnect or Invalid Session this frame is; `None` for a
    /// dispatch.
    ///
    /// ```
    /// use rda::record::{GatewaySignal, Recording};
    ///
    /// let recording = Recording::parse(concat!(
    ///     r#"{"format":"rda-recording","version":2,"started_at":0}"#, "\n",
    ///     r#"{"at":5,"kind":"gateway","shard":0,"frame":{"op":9,"d":false}}"#, "\n",
    /// ))
    /// .unwrap();
    /// let entry = recording.gateway().next().unwrap();
    /// assert_eq!(
    ///     entry.signal(),
    ///     Some(GatewaySignal::InvalidSession { resumable: false })
    /// );
    /// ```
    pub fn signal(&self) -> Option<GatewaySignal> {
        // discord: developers/events/gateway-events.mdx, "Reconnect"
        // (`{"op": 7, "d": null}`) and "Invalid Session" (`{"op": 9,
        // "d": false}`, `d` telling whether the session may be resumed).
        match self.op()? {
            7 => Some(GatewaySignal::Reconnect),
            9 => Some(GatewaySignal::InvalidSession {
                resumable: self.frame.get("d").and_then(Value::as_bool) == Some(true),
            }),
            _ => None,
        }
    }

    /// The event name (`t`), such as `MESSAGE_CREATE`; `None` for a
    /// Reconnect or Invalid Session frame.
    pub fn event(&self) -> Option<&str> {
        self.frame.get("t")?.as_str()
    }

    /// The sequence number (`s`).
    pub fn seq(&self) -> Option<u64> {
        self.frame.get("s")?.as_u64()
    }
}

/// A recorded REST exchange.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct RestEntry {
    /// The time since the recording started, when the request was sent.
    pub at: Duration,
    /// The method.
    pub method: Method,
    /// The route template, such as `/channels/{channel_id}/messages`;
    /// `None` when the path was not recognized.
    pub route: Option<String>,
    /// The query string, redacted, if there was one.
    pub query: Option<String>,
    /// The request body.
    pub request: Body,
    /// The response status; `None` when no response came.
    pub status: Option<u16>,
    /// The recorded response headers (rate limits, content type).
    pub headers: Vec<(String, String)>,
    /// The response body.
    pub response: Body,
    /// The kind of transport failure when no response came.
    pub error: Option<TransportErrorKind>,
}

/// A recorded request or response body.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Body {
    /// No body.
    Empty,
    /// A JSON body, redacted.
    Json(Value),
    /// A body that was not JSON (such as a file upload): only its size.
    Bytes(usize),
}

/// A recording that cannot be read.
#[derive(Debug)]
pub struct RecordingError {
    line: usize,
    message: String,
}

impl RecordingError {
    fn new(line: usize, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }

    /// The line (from 1) that could not be read; 0 when the file itself
    /// could not be read.
    pub fn line(&self) -> usize {
        self.line
    }
}

impl fmt::Display for RecordingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "cannot read the recording: {}", self.message)
        } else {
            write!(f, "line {} of the recording: {}", self.line, self.message)
        }
    }
}

impl std::error::Error for RecordingError {}

impl Recording {
    /// Reads the recording file at `path`.
    ///
    /// # Errors
    ///
    /// When the file cannot be read, or as for [`parse`](Self::parse).
    pub fn read(path: impl AsRef<Path>) -> Result<Self, RecordingError> {
        let text = std::fs::read_to_string(path.as_ref())
            .map_err(|error| RecordingError::new(0, error.to_string()))?;
        Self::parse(&text)
    }

    /// Parses a recording from its text.
    ///
    /// # Errors
    ///
    /// When the header is missing or names another format or a version
    /// this RDA does not know, or a line is not a valid entry. A last
    /// line cut off mid-way (the process stopped while writing) is
    /// ignored.
    pub fn parse(text: &str) -> Result<Self, RecordingError> {
        let mut lines = text
            .lines()
            .enumerate()
            .filter(|(_, line)| !line.trim().is_empty());
        let (_, header) = lines
            .next()
            .ok_or_else(|| RecordingError::new(1, "the file is empty"))?;
        let header: Value = serde_json::from_str(header)
            .map_err(|error| RecordingError::new(1, format!("the header is not JSON: {error}")))?;
        if header.get("format").and_then(Value::as_str) != Some(FORMAT) {
            return Err(RecordingError::new(1, "this is not an RDA recording"));
        }
        let version = header.get("version").and_then(Value::as_u64).unwrap_or(0);
        if !(OLDEST_VERSION..=VERSION).contains(&version) {
            return Err(RecordingError::new(
                1,
                format!(
                    "format version {version} is not supported (this RDA reads versions \
                     {OLDEST_VERSION} to {VERSION}); read it with the RDA version that \
                     recorded it, or a newer one"
                ),
            ));
        }
        let started_at = header
            .get("started_at")
            .and_then(Value::as_i64)
            .and_then(Timestamp::from_unix_millis)
            .ok_or_else(|| RecordingError::new(1, "the header has no `started_at`"))?;
        let keep_content = header.get("keep_content").and_then(Value::as_bool) == Some(true);
        let lines: Vec<(usize, &str)> = lines.collect();
        let mut entries = Vec::with_capacity(lines.len());
        for (position, (index, line)) in lines.iter().enumerate() {
            let number = index + 1;
            let value: Value = match serde_json::from_str(line) {
                Ok(value) => value,
                // A torn last line: the process stopped while writing it.
                Err(_) if position + 1 == lines.len() => break,
                Err(error) => return Err(RecordingError::new(number, error.to_string())),
            };
            entries.push(entry(&value).map_err(|message| RecordingError::new(number, message))?);
        }
        Ok(Self {
            version,
            started_at,
            keep_content,
            entries,
        })
    }

    /// The gateway entries (dispatches, Reconnects and Invalid Sessions),
    /// in order.
    pub fn gateway(&self) -> impl Iterator<Item = &GatewayEntry> {
        self.entries.iter().filter_map(|entry| match entry {
            Entry::Gateway(entry) => Some(entry),
            Entry::Rest(_) => None,
        })
    }

    /// The REST entries, in order.
    pub fn rest(&self) -> impl Iterator<Item = &RestEntry> {
        self.entries.iter().filter_map(|entry| match entry {
            Entry::Rest(entry) => Some(entry),
            Entry::Gateway(_) => None,
        })
    }
}

fn entry(value: &Value) -> Result<Entry, String> {
    let at = Duration::from_millis(
        value
            .get("at")
            .and_then(Value::as_u64)
            .ok_or("the entry has no `at`")?,
    );
    match value.get("kind").and_then(Value::as_str) {
        Some("gateway") => Ok(Entry::Gateway(GatewayEntry {
            at,
            shard: value
                .get("shard")
                .and_then(Value::as_u64)
                .and_then(|shard| u32::try_from(shard).ok())
                .ok_or("the gateway entry has no `shard`")?,
            frame: value
                .get("frame")
                .cloned()
                .ok_or("the gateway entry has no `frame`")?,
        })),
        Some("rest") => {
            let method = value
                .get("method")
                .and_then(Value::as_str)
                .and_then(parse_method)
                .ok_or("the REST entry has no known `method`")?;
            let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
            let headers = value
                .get("headers")
                .and_then(Value::as_object)
                .map(|headers| {
                    headers
                        .iter()
                        .filter_map(|(name, value)| {
                            Some((name.clone(), value.as_str()?.to_owned()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(Entry::Rest(RestEntry {
                at,
                method,
                route: text("route"),
                query: text("query"),
                request: body(value.get("request")),
                status: value
                    .get("status")
                    .and_then(Value::as_u64)
                    .and_then(|status| u16::try_from(status).ok()),
                headers,
                response: body(value.get("response")),
                error: text("error").as_deref().map(error_kind),
            }))
        }
        _ => Err("the entry has no known `kind`".to_owned()),
    }
}

fn body(value: Option<&Value>) -> Body {
    match value {
        Some(Value::Object(map)) if map.contains_key("json") => Body::Json(map["json"].clone()),
        Some(Value::Object(map)) => map
            .get("bytes")
            .and_then(Value::as_u64)
            .map_or(Body::Empty, |bytes| {
                Body::Bytes(usize::try_from(bytes).unwrap_or(usize::MAX))
            }),
        _ => Body::Empty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_values_are_read_and_written_as_urls_have_them() {
        assert_eq!(decoded("some%40mail.example+%C3%9C"), "some@mail.example Ü");
        assert_eq!(decoded("100%"), "100%");
        assert_eq!(decoded("%zz1"), "%zz1");
        let text = "a b&c=Ü~1";
        assert_eq!(encoded(text), "a%20b%26c%3D%C3%9C~1");
        assert_eq!(decoded(&encoded(text)), text);
    }
}

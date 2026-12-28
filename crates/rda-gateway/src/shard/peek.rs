//! The peek scanner: reads a gateway message's envelope (`op`, `t`, `s` and
//! where `d` is) without parsing the payload.
//!
//! Not part of the public API: the other crates of RDA use it, and it may
//! change in any release.
//!
//! Every gateway message is a JSON object `{"op": .., "d": .., "s": .., "t":
//! ..}`. The shard needs the envelope of every message (to track the sequence
//! number, answer heartbeats and route events), but most payloads are parsed
//! later, on another task, or never (events nobody listens to). [`peek`]
//! finds the envelope in one pass over the top-level object and returns the
//! byte range of `d` for the parser.

use std::ops::Range;

/// The deepest nesting [`peek`] follows when it has to step over a value.
pub const MAX_DEPTH: usize = 64;

/// The envelope of one gateway message.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Peeked {
    /// The opcode (`op`).
    pub op: u8,
    /// The sequence number (`s`), for dispatches; `None` if absent or null.
    pub seq: Option<u64>,
    /// The byte range of the event name (`t`) without quotes, for
    /// dispatches; `None` if absent or null. Event names are plain ASCII and
    /// are compared as bytes.
    pub event: Option<Range<usize>>,
    /// The byte range of the payload (`d`); `None` if absent. A `null` payload
    /// has the range of the word `null`.
    pub data: Option<Range<usize>>,
}

impl Peeked {
    /// The event name in `message`, the buffer this envelope was read from.
    pub fn event_name<'m>(&self, message: &'m [u8]) -> Option<&'m [u8]> {
        self.event.clone().and_then(|range| message.get(range))
    }

    /// The payload bytes in `message`, the buffer this envelope was read from.
    pub fn data<'m>(&self, message: &'m [u8]) -> Option<&'m [u8]> {
        self.data.clone().and_then(|range| message.get(range))
    }
}

/// Why a message has no readable envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PeekError {
    /// The message is not a JSON object, or is cut off or malformed at this
    /// byte offset.
    Malformed(usize),
    /// The message has no `op`, or it is not a small integer.
    MissingOp,
    /// `s` is not an unsigned integer or null.
    InvalidSeq,
    /// `t` is not a string without escapes, or null.
    InvalidEvent,
    /// A value nests deeper than [`MAX_DEPTH`].
    TooDeep,
}

impl std::fmt::Display for PeekError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(at) => write!(f, "malformed gateway message at byte {at}"),
            Self::MissingOp => f.write_str("gateway message without a valid `op`"),
            Self::InvalidSeq => f.write_str("gateway message with an invalid `s`"),
            Self::InvalidEvent => f.write_str("gateway message with an invalid `t`"),
            Self::TooDeep => write!(f, "gateway message nested deeper than {MAX_DEPTH} levels"),
        }
    }
}

impl std::error::Error for PeekError {}

/// Reads the envelope of a gateway message.
///
/// Keys are matched only at the top level of the object, so a `"t"` or
/// `"op"` inside the payload is never mistaken for the envelope's, and
/// strings are skipped with escapes taken into account.
///
/// When `op`, `t` and `s` all come before `d` (the order Discord sends),
/// the payload is not scanned at all: `d` is taken to run up to the object's
/// closing brace. The parser of `d` then rejects trailing characters, which
/// catches a message where `d` was not the last key after all.
///
/// # Errors
///
/// [`PeekError`] when the message is not a well-formed object or `op` is
/// missing; such a message cannot be handled and closes the connection with
/// a decode error upstream.
///
/// # Examples
///
/// ```
/// use rda_gateway::shard::peek::peek;
///
/// let message = br#"{"t":"MESSAGE_CREATE","s":42,"op":0,"d":{"t":"nested","content":"hi"}}"#;
/// let envelope = peek(message)?;
/// assert_eq!(envelope.op, 0);
/// assert_eq!(envelope.seq, Some(42));
/// assert_eq!(envelope.event_name(message), Some(&b"MESSAGE_CREATE"[..]));
/// assert_eq!(envelope.data(message), Some(&br#"{"t":"nested","content":"hi"}"#[..]));
/// # Ok::<(), rda_gateway::shard::peek::PeekError>(())
/// ```
pub fn peek(message: &[u8]) -> Result<Peeked, PeekError> {
    let mut scan = Scanner {
        bytes: message,
        at: 0,
    };
    scan.skip_whitespace();
    scan.expect(b'{')?;
    let (mut op, mut seq, mut event, mut data) = (None, None, None, None);
    let (mut seen_seq, mut seen_event) = (false, false);
    scan.skip_whitespace();
    if scan.peek_byte() == Some(b'}') {
        return Err(PeekError::MissingOp);
    }
    loop {
        scan.skip_whitespace();
        let key = scan.string()?;
        scan.skip_whitespace();
        scan.expect(b':')?;
        scan.skip_whitespace();
        match &message[key] {
            b"op" => op = Some(scan.small_integer().ok_or(PeekError::MissingOp)?),
            b"s" => {
                seq = scan.optional_integer().ok_or(PeekError::InvalidSeq)?;
                seen_seq = true;
            }
            b"t" => {
                event = scan.optional_name().ok_or(PeekError::InvalidEvent)?;
                seen_event = true;
            }
            b"d" => {
                let start = scan.at;
                if op.is_some() && seen_seq && seen_event {
                    // Fast path: the payload is the last value.
                    let end = scan.last_value_end()?;
                    data = Some(start..end);
                    break;
                }
                scan.skip_value(0)?;
                data = Some(start..scan.at);
            }
            _ => scan.skip_value(0)?,
        }
        scan.skip_whitespace();
        match scan.next_byte() {
            Some(b',') => continue,
            Some(b'}') => break,
            _ => return Err(PeekError::Malformed(scan.at)),
        }
    }
    Ok(Peeked {
        op: op.ok_or(PeekError::MissingOp)?,
        seq,
        event,
        data,
    })
}

struct Scanner<'m> {
    bytes: &'m [u8],
    at: usize,
}

impl Scanner<'_> {
    fn peek_byte(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let byte = self.peek_byte()?;
        self.at += 1;
        Some(byte)
    }

    fn skip_whitespace(&mut self) {
        while matches!(self.peek_byte(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), PeekError> {
        if self.next_byte() == Some(byte) {
            Ok(())
        } else {
            Err(PeekError::Malformed(self.at.saturating_sub(1)))
        }
    }

    /// Reads a string and returns the range of its contents (escapes kept).
    fn string(&mut self) -> Result<Range<usize>, PeekError> {
        self.expect(b'"')?;
        let start = self.at;
        loop {
            let rest = self.bytes.get(self.at..).unwrap_or_default();
            let Some(offset) = memchr::memchr2(b'"', b'\\', rest) else {
                return Err(PeekError::Malformed(self.bytes.len()));
            };
            self.at += offset;
            if self.bytes[self.at] == b'\\' {
                // Skip the escape and the character it escapes, so `\"` and
                // `\\"` are both handled.
                self.at += 2;
                continue;
            }
            let end = self.at;
            self.at += 1;
            return Ok(start..end);
        }
    }

    fn digits(&mut self) -> Option<u64> {
        let start = self.at;
        let mut value: u64 = 0;
        while let Some(byte @ b'0'..=b'9') = self.peek_byte() {
            value = value.checked_mul(10)?.checked_add(u64::from(byte - b'0'))?;
            self.at += 1;
        }
        (self.at > start).then_some(value)
    }

    fn null(&mut self) -> bool {
        if self.bytes.get(self.at..self.at + 4) == Some(b"null") {
            self.at += 4;
            true
        } else {
            false
        }
    }

    fn small_integer(&mut self) -> Option<u8> {
        u8::try_from(self.digits()?).ok()
    }

    fn optional_integer(&mut self) -> Option<Option<u64>> {
        if self.null() {
            return Some(None);
        }
        self.digits().map(Some)
    }

    fn optional_name(&mut self) -> Option<Option<Range<usize>>> {
        if self.null() {
            return Some(None);
        }
        let range = self.string().ok()?;
        (!self.bytes[range.clone()].contains(&b'\\')).then_some(Some(range))
    }

    /// Steps over one JSON value of any kind.
    fn skip_value(&mut self, depth: usize) -> Result<(), PeekError> {
        if depth >= MAX_DEPTH {
            return Err(PeekError::TooDeep);
        }
        match self.peek_byte() {
            Some(b'"') => self.string().map(drop),
            Some(open @ (b'{' | b'[')) => {
                let close = if open == b'{' { b'}' } else { b']' };
                self.at += 1;
                self.skip_whitespace();
                if self.peek_byte() == Some(close) {
                    self.at += 1;
                    return Ok(());
                }
                loop {
                    self.skip_whitespace();
                    if open == b'{' {
                        self.string()?;
                        self.skip_whitespace();
                        self.expect(b':')?;
                        self.skip_whitespace();
                    }
                    self.skip_value(depth + 1)?;
                    self.skip_whitespace();
                    match self.next_byte() {
                        Some(b',') => continue,
                        Some(byte) if byte == close => return Ok(()),
                        _ => return Err(PeekError::Malformed(self.at.saturating_sub(1))),
                    }
                }
            }
            Some(_) => {
                // A number, true, false or null: up to the next delimiter.
                let start = self.at;
                while !matches!(
                    self.peek_byte(),
                    None | Some(b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r')
                ) {
                    self.at += 1;
                }
                if self.at == start {
                    Err(PeekError::Malformed(start))
                } else {
                    Ok(())
                }
            }
            None => Err(PeekError::Malformed(self.at)),
        }
    }

    /// The end of a value that is the last one in the top-level object: the
    /// last non-whitespace byte before the closing brace.
    fn last_value_end(&mut self) -> Result<usize, PeekError> {
        let mut end = self.bytes.len();
        while end > self.at && self.bytes[end - 1].is_ascii_whitespace() {
            end -= 1;
        }
        if end <= self.at || self.bytes[end - 1] != b'}' {
            return Err(PeekError::Malformed(end));
        }
        end -= 1;
        while end > self.at && self.bytes[end - 1].is_ascii_whitespace() {
            end -= 1;
        }
        if end == self.at {
            return Err(PeekError::Malformed(end));
        }
        Ok(end)
    }
}

/// The guild a dispatch frame `message` (a whole gateway message) belongs
/// to, for repairing the cache when the event itself is lost: it failed to
/// parse, or was too large to keep.
///
/// Reads the top-level `d.guild_id`; for `GUILD_CREATE`, `GUILD_UPDATE`
/// and `GUILD_DELETE`, whose payload is the guild itself, `d.id`. Only
/// those two fields are kept: every other value is stepped over without
/// being built, and a field of the wrong type (the likely cause of a parse
/// error) does not stop the search. `None` if the payload is not valid
/// JSON, has no such ID, or repeats one of the two keys.
pub(crate) fn guild_id(message: &[u8]) -> Option<u64> {
    let envelope = peek(message).ok()?;
    let data = envelope.data(message)?;
    // discord: developers/events/gateway-events.mdx, "Guild Create", "Guild Update"
    // and "Guild Delete": `d` is the guild (or an unavailable guild).
    let is_guild = matches!(
        envelope.event_name(message),
        Some(b"GUILD_CREATE" | b"GUILD_UPDATE" | b"GUILD_DELETE")
    );
    let ids: GuildIds = serde_json::from_slice(data).ok()?;
    let id = if is_guild { ids.id } else { ids.guild_id }?;
    // discord: reference.mdx, "Snowflakes": IDs are strings in JSON.
    id.as_str()?.parse().ok().filter(|&id| id != 0)
}

/// The two ID fields [`guild_id`] looks at, of any JSON type.
#[derive(serde::Deserialize)]
struct GuildIds {
    #[serde(default)]
    id: Option<serde_json::Value>,
    #[serde(default)]
    guild_id: Option<serde_json::Value>,
}

/// The longest string `StreamPeek` keeps: event names and snowflakes are
/// far shorter.
#[cfg_attr(
    not(any(feature = "compress-zlib", feature = "compress-zstd")),
    allow(dead_code)
)]
const CAPTURE: usize = 64;

/// Which value [`StreamPeek`] is about to read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    not(any(feature = "compress-zlib", feature = "compress-zstd")),
    allow(dead_code)
)]
enum Field {
    /// None of interest.
    #[default]
    Other,
    /// The top-level `t`.
    Event,
    /// The top-level `d`.
    Data,
    /// `d.id`.
    Id,
    /// `d.guild_id`.
    GuildId,
}

/// Reads the event name (`t`) and the guild (`d.id`, `d.guild_id`) of one
/// gateway message that arrives in pieces, without keeping the message:
/// for a message too large to keep, whose event and guild are still
/// wanted. Unlike a fixed-size prefix it finds the fields wherever they are,
/// since Discord does not promise an order of keys (a `GUILD_CREATE`'s `id`
/// may follow megabytes of members and channels).
///
/// It tracks only what it needs: whether it is inside a string, the
/// nesting depth, and keys at the first two levels. Memory stays constant
/// whatever the message's size. Input that is not valid JSON gives
/// meaningless results but never a panic; a string with escapes is never
/// taken for one of the wanted keys or values. The first occurrence of a
/// key wins.
#[derive(Clone, Debug)]
#[cfg_attr(
    not(any(feature = "compress-zlib", feature = "compress-zstd")),
    allow(dead_code)
)]
pub(crate) struct StreamPeek {
    /// The nesting depth: 1 inside the top-level object.
    depth: usize,
    /// Whether depths 1 and 2 are objects (rather than arrays).
    objects: [bool; 2],
    /// Inside a string.
    in_string: bool,
    /// The previous byte was a backslash inside a string.
    escaped: bool,
    /// The next string at this depth is a key.
    expect_key: bool,
    /// The string being read is a key.
    string_is_key: bool,
    /// The value the current key announced.
    field: Field,
    /// Inside the object that is `d`.
    in_data: bool,
    /// The string being read, while it may be wanted.
    capture: [u8; CAPTURE],
    /// Bytes in `capture`; `None` once the string can no longer be wanted
    /// (too long, escaped, or not of interest).
    captured: Option<usize>,
    event: Option<([u8; CAPTURE], usize)>,
    id: Option<u64>,
    guild_id: Option<u64>,
}

impl Default for StreamPeek {
    fn default() -> Self {
        Self {
            depth: 0,
            objects: [false; 2],
            in_string: false,
            escaped: false,
            expect_key: false,
            string_is_key: false,
            field: Field::Other,
            in_data: false,
            capture: [0; CAPTURE],
            captured: None,
            event: None,
            id: None,
            guild_id: None,
        }
    }
}

#[cfg_attr(
    not(any(feature = "compress-zlib", feature = "compress-zstd")),
    allow(dead_code)
)]
impl StreamPeek {
    /// Reads the next piece of the message.
    pub(crate) fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.byte(byte);
        }
    }

    fn byte(&mut self, byte: u8) {
        if self.in_string {
            if self.escaped {
                self.escaped = false;
            } else if byte == b'\\' {
                self.escaped = true;
                self.captured = None;
            } else if byte == b'"' {
                self.in_string = false;
                self.string_end();
            } else if let Some(len) = self.captured {
                if len < CAPTURE {
                    self.capture[len] = byte;
                    self.captured = Some(len + 1);
                } else {
                    self.captured = None;
                }
            }
            return;
        }
        let shallow = (1..=2).contains(&self.depth);
        match byte {
            b'"' => {
                self.in_string = true;
                self.string_is_key = shallow && self.expect_key;
                let wanted = self.string_is_key
                    || matches!(self.field, Field::Event | Field::Id | Field::GuildId);
                self.captured = wanted.then_some(0);
            }
            b'{' | b'[' => {
                let object = byte == b'{';
                self.depth += 1;
                if self.depth == 2 {
                    self.in_data = object && self.field == Field::Data;
                }
                if let Some(slot) = self
                    .depth
                    .checked_sub(1)
                    .and_then(|at| self.objects.get_mut(at))
                {
                    *slot = object;
                }
                self.expect_key = object;
                self.field = Field::Other;
            }
            b'}' | b']' => {
                if self.depth == 2 {
                    self.in_data = false;
                }
                self.depth = self.depth.saturating_sub(1);
                self.expect_key = false;
                self.field = Field::Other;
            }
            b':' if shallow => self.expect_key = false,
            b',' if shallow => {
                self.expect_key = self.objects[self.depth - 1];
                self.field = Field::Other;
            }
            byte if byte.is_ascii_whitespace() => {}
            // A number, `true`, `false` or `null`: never a wanted value.
            _ => self.field = Field::Other,
        }
    }

    /// Handles the end of a string at depth 1 or 2 (or deeper, ignored).
    fn string_end(&mut self) {
        let text = self.captured.map(|len| &self.capture[..len]);
        self.captured = None;
        if self.string_is_key {
            self.string_is_key = false;
            self.field = match (self.depth, self.in_data, text) {
                (1, _, Some(b"t")) => Field::Event,
                (1, _, Some(b"d")) => Field::Data,
                (2, true, Some(b"id")) => Field::Id,
                (2, true, Some(b"guild_id")) => Field::GuildId,
                _ => Field::Other,
            };
            return;
        }
        let field = std::mem::take(&mut self.field);
        let Some(text) = text else { return };
        // discord: reference.mdx, "Snowflakes": IDs are strings in JSON.
        let id = || {
            std::str::from_utf8(text)
                .ok()?
                .parse::<u64>()
                .ok()
                .filter(|&id| id != 0)
        };
        match field {
            Field::Event if self.event.is_none() => {
                self.event = Some((self.capture, text.len()));
            }
            Field::Id if self.id.is_none() => self.id = id(),
            Field::GuildId if self.guild_id.is_none() => self.guild_id = id(),
            _ => {}
        }
    }

    /// The event name (`t`), if it was read.
    pub(crate) fn event_name(&self) -> Option<&[u8]> {
        self.event.as_ref().map(|(name, len)| &name[..*len])
    }

    /// The guild the message belongs to, as [`guild_id`] reads it from a
    /// whole message: `d.id` for `GUILD_CREATE`, `GUILD_UPDATE` and
    /// `GUILD_DELETE`, `d.guild_id` otherwise.
    pub(crate) fn guild_id(&self) -> Option<u64> {
        // discord: developers/events/gateway-events.mdx, "Guild Create", "Guild Update"
        // and "Guild Delete": `d` is the guild (or an unavailable guild).
        match self.event_name()? {
            b"GUILD_CREATE" | b"GUILD_UPDATE" | b"GUILD_DELETE" => self.id,
            _ => self.guild_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guild_of_a_broken_frame_is_found_without_parsing_it() {
        let find = |frame: &str| guild_id(frame.as_bytes());
        assert_eq!(
            find(r#"{"op":0,"s":1,"t":"CHANNEL_UPDATE","d":{"id":"9","type":"x","guild_id":"5"}}"#),
            Some(5)
        );
        assert_eq!(
            find(r#"{"op":0,"s":1,"t":"GUILD_CREATE","d":{"guild_id":"5","roles":7,"id":"6"}}"#),
            Some(6)
        );
        assert_eq!(
            find(r#"{"op":0,"s":1,"t":"MESSAGE_CREATE","d":{"guild_id":null}}"#),
            None
        );
        assert_eq!(
            find(r#"{"op":0,"s":1,"t":"MESSAGE_CREATE","d":{"guild_id":5}}"#),
            None
        );
        assert_eq!(
            find(r#"{"op":0,"s":1,"t":"MESSAGE_CREATE","d":{"guild_id":"5","x":}}"#),
            None
        );
    }

    type Parts<'m> = (u8, Option<u64>, Option<&'m [u8]>, Option<&'m [u8]>);

    fn parts(message: &[u8]) -> Parts<'_> {
        let envelope = peek(message).unwrap();
        (
            envelope.op,
            envelope.seq,
            envelope.event_name(message),
            envelope.data(message),
        )
    }

    #[test]
    fn reads_discords_order_without_scanning_the_payload() {
        let message = br#"{"t":"READY","s":1,"op":0,"d":{"v":10,"x":[1,2,{"t":"no"}]} } "#;
        assert_eq!(
            parts(message),
            (
                0,
                Some(1),
                Some(&b"READY"[..]),
                Some(&br#"{"v":10,"x":[1,2,{"t":"no"}]}"#[..])
            )
        );
    }

    #[test]
    fn reads_any_order_and_ignores_nested_keys() {
        let message = br#"{ "d" : {"op": 9, "t": "FAKE", "s": 99, "q": "\"}\\"}, "op" : 0 , "s" : 7, "t" : "GUILD_CREATE" }"#;
        let (op, seq, event, data) = parts(message);
        assert_eq!((op, seq, event), (0, Some(7), Some(&b"GUILD_CREATE"[..])));
        assert_eq!(
            data,
            Some(&br#"{"op": 9, "t": "FAKE", "s": 99, "q": "\"}\\"}"#[..])
        );
    }

    #[test]
    fn non_dispatch_messages_have_null_or_missing_fields() {
        assert_eq!(
            parts(br#"{"t":null,"s":null,"op":11}"#),
            (11, None, None, None)
        );
        assert_eq!(
            parts(br#"{"op":10,"d":{"heartbeat_interval":41250}}"#),
            (
                10,
                None,
                None,
                Some(&br#"{"heartbeat_interval":41250}"#[..])
            )
        );
        assert_eq!(
            parts(br#"{"t":null,"s":null,"op":9,"d":false}"#),
            (9, None, None, Some(&b"false"[..]))
        );
    }

    #[test]
    fn rejects_broken_messages() {
        assert_eq!(peek(b"[]"), Err(PeekError::Malformed(0)));
        assert_eq!(peek(b"{}"), Err(PeekError::MissingOp));
        assert_eq!(peek(br#"{"d":1}"#), Err(PeekError::MissingOp));
        assert_eq!(peek(br#"{"op":300}"#), Err(PeekError::MissingOp));
        assert_eq!(peek(br#"{"op":0,"s":-1}"#), Err(PeekError::InvalidSeq));
        assert_eq!(
            peek(br#"{"op":0,"t":"A\u0042"}"#),
            Err(PeekError::InvalidEvent)
        );
        assert!(matches!(
            peek(br#"{"op":0,"d":{"a":"#),
            Err(PeekError::Malformed(_))
        ));
        assert!(matches!(
            peek(br#"{"t":"X","s":1,"op":0,"d":{"#),
            Err(PeekError::Malformed(_))
        ));
        let deep = format!(r#"{{"d":{}1{},"op":0}}"#, "[".repeat(70), "]".repeat(70));
        assert_eq!(peek(deep.as_bytes()), Err(PeekError::TooDeep));
    }

    #[test]
    fn every_prefix_of_a_message_is_rejected_or_complete() {
        let message = br#"{"op":0,"d":{"a":"x\"y","b":[1,{"c":null}]},"s":3,"t":"E"}"#;
        for end in 0..message.len() {
            assert!(peek(&message[..end]).is_err(), "prefix of {end} bytes");
        }
        assert!(peek(message).is_ok());
    }

    /// What a [`StreamPeek`] reads from `message`, fed at once and split at
    /// every byte (the answers must agree).
    fn stream(message: &str) -> (Option<String>, Option<u64>) {
        let read = |peek: &StreamPeek| {
            (
                peek.event_name()
                    .map(|name| String::from_utf8(name.to_vec()).unwrap()),
                peek.guild_id(),
            )
        };
        let mut whole = StreamPeek::default();
        whole.feed(message.as_bytes());
        for split in 0..message.len() {
            let mut parts = StreamPeek::default();
            parts.feed(&message.as_bytes()[..split]);
            parts.feed(&message.as_bytes()[split..]);
            assert_eq!(read(&parts), read(&whole), "split at {split}");
        }
        read(&whole)
    }

    #[test]
    fn a_streamed_message_gives_its_event_and_guild_wherever_they_are() {
        let some = |name: &str, id: u64| (Some(name.to_owned()), Some(id));
        assert_eq!(
            stream(
                r#"{"t":"GUILD_CREATE","s":2,"op":0,"d":{"channels":[{"id":"7","guild_id":"8"}],"name":"x","id":"41771983423143937"}}"#
            ),
            some("GUILD_CREATE", 41_771_983_423_143_937)
        );
        // `d` before `t`, keys and values that only look like the wanted
        // ones, escapes, whitespace and nesting.
        assert_eq!(
            stream(
                r#"{ "op" : 0 , "d" : { "nested" : { "id" : "1", "t" : "X" }, "list" : ["id", "guild_id", "t"], "id" : "2", "name" : "{\"id\":\"3\"}", "guild_id" : "5" , "id" : "6" } , "s" : 9 , "t" : "CHANNEL_UPDATE" }"#
            ),
            some("CHANNEL_UPDATE", 5)
        );
        assert_eq!(
            stream(r#"{"t":"GUILD_DELETE","op":0,"d":{"id":"6","guild_id":"5"}}"#),
            some("GUILD_DELETE", 6)
        );
        // No guild, or an ID that is not a snowflake string.
        assert_eq!(
            stream(r#"{"t":"TYPING_START","op":0,"d":{"guild_id":5}}"#),
            (Some("TYPING_START".to_owned()), None)
        );
        assert_eq!(
            stream(r#"{"t":"GUILD_CREATE","op":0,"d":{"id":"0"}}"#),
            (Some("GUILD_CREATE".to_owned()), None)
        );
        // A top-level `id` is not the guild's.
        assert_eq!(
            stream(r#"{"t":"GUILD_CREATE","id":"4","op":0,"d":[]}"#),
            (Some("GUILD_CREATE".to_owned()), None)
        );
        assert_eq!(stream(r#"{"op":11}"#), (None, None));
    }

    #[test]
    fn garbage_streamed_in_never_panics() {
        for garbage in [
            &b"}}}]]]\"\\"[..],
            b"{\"t\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"}",
            b"[[[[{\"d\":{\"id\":\"1\"}}]]]]",
            &[0xFF, b'"', 0xFE, b'"', b':', b','],
        ] {
            let mut peek = StreamPeek::default();
            peek.feed(garbage);
            assert_eq!(peek.guild_id(), None);
        }
        let mut long = StreamPeek::default();
        long.feed(format!(r#"{{"t":"{}"}}"#, "A".repeat(100)).as_bytes());
        assert_eq!(long.event_name(), None, "too long to be an event name");
    }
}

//! Transport decompression: `zlib-stream` and `zstd-stream`.
//!
//! With transport compression, the whole connection is one compressed
//! stream: the decompressor's state carries over from message to message, and
//! must be reset on every new connection (including a resume).
//!
//! - **zlib-stream:** a gateway message may arrive in several WebSocket
//!   messages; it is complete when the data ends with the zlib sync flush
//!   marker `00 00 FF FF`.
//! - **zstd-stream:** every WebSocket message holds exactly one gateway
//!   message.
//!
//! Every message is handed out in memory of its own: a small one is copied
//! out of the reused output buffer, a large one takes the buffer with it.
//! Sharing the buffer between messages would save the copy, but a small
//! message that waits for its handler would then keep a whole output chunk
//! alive, many times what it is charged to the byte budget. A
//! message that decompresses to more than the limit is still decompressed
//! (the stream state must stay valid) but its bytes are dropped and only its
//! size is reported. While they are dropped, a streaming scanner reads the
//! message's event name and guild from them, which the shard reports with
//! the drop, so a lost `GUILD_CREATE` can still be repaired.

use bytes::{Bytes, BytesMut};

use super::peek::StreamPeek;

/// How much output space is added per decompression step.
const CHUNK: usize = 32 * 1024;

/// The largest message copied out of the output buffer. A larger one fills
/// at least half of the buffer, so it can as well keep it.
const COPY_MAX: usize = CHUNK / 2;

/// The zlib sync flush marker that ends every zlib-stream gateway message.
// discord: discord-api-docs developers/events/gateway.mdx, "Transport
// Compression" (zlib-stream: messages end with 00 00 FF FF).
#[cfg(feature = "compress-zlib")]
const ZLIB_SUFFIX: [u8; 4] = [0x00, 0x00, 0xFF, 0xFF];

/// The largest zstd window accepted (2^23 = 8 MiB). Discord uses 2^18; a
/// frame asking for more is rejected rather than allocated.
#[cfg(feature = "compress-zstd")]
const ZSTD_WINDOW_LOG_MAX: u32 = 23;

/// A transport compression scheme the decompressor supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Scheme {
    /// `compress=zlib-stream`.
    #[cfg(feature = "compress-zlib")]
    Zlib,
    /// `compress=zstd-stream`.
    #[cfg(feature = "compress-zstd")]
    Zstd,
}

impl Scheme {
    /// The value of the gateway URL's `compress` query parameter.
    pub const fn query_value(self) -> &'static str {
        match self {
            #[cfg(feature = "compress-zlib")]
            Self::Zlib => "zlib-stream",
            #[cfg(feature = "compress-zstd")]
            Self::Zstd => "zstd-stream",
        }
    }
}

/// The result of feeding one WebSocket message to a [`Decompressor`].
///
/// Not part of the public API.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Inflated {
    /// The message is not complete yet (zlib-stream only).
    Partial,
    /// A complete gateway message.
    Message(Bytes),
    /// A complete gateway message larger than the limit; its contents were
    /// dropped. `size` is its decompressed size.
    #[non_exhaustive]
    Oversized {
        /// The decompressed size in bytes.
        size: usize,
    },
}

/// The compressed stream is corrupt; the connection has to be replaced and
/// the decompressor reset.
///
/// Not part of the public API.
#[doc(hidden)]
#[derive(Debug)]
pub struct DecompressError {
    source: Box<dyn std::error::Error + Send + Sync>,
}

impl std::fmt::Display for DecompressError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the gateway's compressed stream is corrupt: {}",
            self.source
        )
    }
}

impl std::error::Error for DecompressError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&*self.source)
    }
}

enum Backend {
    #[cfg(feature = "compress-zlib")]
    Zlib {
        stream: flate2::Decompress,
        /// Input of a gateway message received so far.
        pending: Vec<u8>,
    },
    #[cfg(feature = "compress-zstd")]
    Zstd(zstd::stream::raw::Decoder<'static>),
}

/// The decompressor of one connection.
///
/// Not part of the public API.
#[doc(hidden)]
pub struct Decompressor {
    backend: Backend,
    /// The output space. Its length is the part that was zeroed once, not a
    /// message: that way a small message, which leaves most of a chunk
    /// unused, does not have the whole chunk zeroed again for it.
    out: BytesMut,
    limit: usize,
    /// See [`ceiling`].
    ceiling: usize,
    /// What was read from the last message dropped as oversized.
    dropped: Option<StreamPeek>,
}

impl Decompressor {
    /// A decompressor for `scheme` that drops messages larger than `limit`
    /// bytes after decompression.
    ///
    /// # Errors
    ///
    /// Fails only if the zstd context cannot be created (out of memory).
    pub fn new(scheme: Scheme, limit: usize) -> Result<Self, DecompressError> {
        let backend = match scheme {
            #[cfg(feature = "compress-zlib")]
            Scheme::Zlib => Backend::Zlib {
                stream: flate2::Decompress::new(true),
                pending: Vec::new(),
            },
            #[cfg(feature = "compress-zstd")]
            Scheme::Zstd => {
                let mut decoder = zstd::stream::raw::Decoder::new().map_err(boxed)?;
                decoder
                    .set_parameter(zstd::stream::raw::DParameter::WindowLogMax(
                        ZSTD_WINDOW_LOG_MAX,
                    ))
                    .map_err(boxed)?;
                Backend::Zstd(decoder)
            }
        };
        Ok(Self {
            backend,
            out: BytesMut::new(),
            limit,
            ceiling: ceiling(limit),
            dropped: None,
        })
    }

    /// Feeds one WebSocket message.
    ///
    /// # Errors
    ///
    /// [`DecompressError`] when the stream is corrupt.
    pub fn push(&mut self, message: &[u8]) -> Result<Inflated, DecompressError> {
        self.dropped = None;
        // Created only once a message passes the limit.
        let mut dropped: Option<StreamPeek> = None;
        let mut scan = |bytes: &[u8]| dropped.get_or_insert_with(StreamPeek::default).feed(bytes);
        let size = match &mut self.backend {
            #[cfg(feature = "compress-zlib")]
            Backend::Zlib { stream, pending } => {
                let input: &[u8] = if pending.is_empty() && message.ends_with(&ZLIB_SUFFIX) {
                    message
                } else {
                    pending.extend_from_slice(message);
                    if pending.len() > pending_cap(self.limit) {
                        // A peer that never ends its message would grow
                        // this buffer without bound.
                        let size = pending.len();
                        pending.clear();
                        return Err(boxed(std::io::Error::other(format!(
                            "{size} compressed bytes arrived without the end of the message"
                        ))));
                    }
                    if !pending.ends_with(&ZLIB_SUFFIX) {
                        return Ok(Inflated::Partial);
                    }
                    pending
                };
                let size = drain(
                    &mut self.out,
                    self.limit,
                    self.ceiling,
                    input,
                    |input, output| {
                        let (before_in, before_out) = (stream.total_in(), stream.total_out());
                        stream
                            .decompress(input, output, flate2::FlushDecompress::Sync)
                            .map_err(boxed)?;
                        Ok((
                            delta(stream.total_in(), before_in),
                            delta(stream.total_out(), before_out),
                        ))
                    },
                    &mut scan,
                );
                pending.clear();
                size?
            }
            #[cfg(feature = "compress-zstd")]
            Backend::Zstd(decoder) => {
                use zstd::stream::raw::{InBuffer, Operation, OutBuffer};
                drain(
                    &mut self.out,
                    self.limit,
                    self.ceiling,
                    message,
                    |input, output| {
                        let mut input = InBuffer::around(input);
                        let mut output = OutBuffer::around(output);
                        decoder.run(&mut input, &mut output).map_err(boxed)?;
                        Ok((input.pos(), output.pos()))
                    },
                    &mut scan,
                )?
            }
        };
        self.dropped = dropped;
        self.finish(size)
    }

    /// The event name (`t`) and guild of the message the last
    /// [`push`](Self::push) dropped as [`Inflated::Oversized`], as far as
    /// they were read while it was decompressed; `None` after any other
    /// result.
    ///
    /// The guild is `d.id` for `GUILD_CREATE`, `GUILD_UPDATE` and
    /// `GUILD_DELETE` and `d.guild_id` otherwise, read wherever it is in the
    /// message: the whole message passes a small scanner on its way to
    /// being dropped, which keeps nothing but those two values, so a
    /// dropped message costs no memory beyond the limit.
    pub(crate) fn dropped_event(&self) -> Option<(Option<&[u8]>, Option<u64>)> {
        self.dropped
            .as_ref()
            .map(|peek| (peek.event_name(), peek.guild_id()))
    }

    /// Clears the stream state for a new connection.
    pub fn reset(&mut self) {
        self.out = BytesMut::new();
        match &mut self.backend {
            #[cfg(feature = "compress-zlib")]
            Backend::Zlib { stream, pending } => {
                stream.reset(true);
                pending.clear();
            }
            #[cfg(feature = "compress-zstd")]
            Backend::Zstd(decoder) => {
                use zstd::stream::raw::Operation;
                // Resetting a valid context only fails on a library bug; a
                // fresh one replaces it then.
                if decoder.reinit().is_err()
                    && let Ok(fresh) = zstd::stream::raw::Decoder::new()
                {
                    *decoder = fresh;
                    let _ = decoder.set_parameter(zstd::stream::raw::DParameter::WindowLogMax(
                        ZSTD_WINDOW_LOG_MAX,
                    ));
                }
            }
        }
    }

    fn finish(&mut self, size: usize) -> Result<Inflated, DecompressError> {
        if size > self.limit {
            // It may have grown up to the limit; few messages are that large.
            self.out = BytesMut::new();
            return Ok(Inflated::Oversized { size });
        }
        if size <= COPY_MAX {
            return Ok(Inflated::Message(Bytes::copy_from_slice(&self.out[..size])));
        }
        let mut message = std::mem::take(&mut self.out);
        message.truncate(size);
        Ok(Inflated::Message(message.freeze()))
    }
}

impl std::fmt::Debug for Decompressor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decompressor")
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

/// The decompressed size past which a message counts as a broken stream:
/// 16 times the limit, and at least 512 MiB. Past the limit the bytes are
/// dropped, but the stream has to be decompressed to its end to stay
/// usable; a message that expands far beyond any real one would keep the
/// shard's task busy, so the connection is replaced instead. The floor
/// keeps a large real message (a big guild's `GUILD_CREATE`) a dropped
/// message when the limit was lowered.
fn ceiling(limit: usize) -> usize {
    limit.max(32 * 1024 * 1024).saturating_mul(16)
}

/// Runs `step` until all of `input` is consumed and a step no longer fills
/// the output space it was given, writing the output to the start of `out`
/// (beyond `limit` it is counted and dropped). Returns the decompressed
/// size. What `out` held before is overwritten or left behind the output;
/// it only grows, and only new space is zeroed.
///
/// `step(input, output)` returns how many bytes it consumed and produced.
/// Once the output passes `limit`, `dropped` sees every byte of the message
/// before it is dropped, from its first byte on.
fn drain(
    out: &mut BytesMut,
    limit: usize,
    ceiling: usize,
    input: &[u8],
    mut step: impl FnMut(&[u8], &mut [u8]) -> Result<(usize, usize), DecompressError>,
    dropped: &mut dyn FnMut(&[u8]),
) -> Result<usize, DecompressError> {
    let mut consumed = 0;
    let mut size = 0;
    // How much of `out` holds output that is kept.
    let mut filled = 0;
    loop {
        if out.len() < filled + CHUNK {
            out.resize(filled + CHUNK, 0);
        }
        let (read, written) = step(&input[consumed..], &mut out[filled..filled + CHUNK])?;
        consumed += read;
        let before = size;
        size += written;
        if size > ceiling {
            return Err(boxed(std::io::Error::other(format!(
                "a message decompressed to more than {ceiling} bytes"
            ))));
        }
        if size > limit {
            // The message's bytes kept so far go too when it first passes
            // the limit; after that `out` holds only the new ones.
            let from = if before > limit { filled } else { 0 };
            dropped(&out[from..filled + written]);
        }
        // Past the limit, keep decompressing but drop the bytes.
        filled = if size > limit { 0 } else { filled + written };
        let done = consumed >= input.len() && written < CHUNK;
        if done || (read == 0 && written == 0) {
            return Ok(size);
        }
    }
}

/// The most compressed input of one zlib-stream message kept while waiting
/// for its end: the decompressed limit plus room for deflate's overhead on
/// incompressible data (a few bytes per block). Compressed input beyond it
/// can only belong to a message over the limit, or to a broken stream.
#[cfg(feature = "compress-zlib")]
fn pending_cap(limit: usize) -> usize {
    limit.saturating_add(limit / 16).saturating_add(1024)
}

#[cfg(feature = "compress-zlib")]
fn delta(after: u64, before: u64) -> usize {
    usize::try_from(after - before).unwrap_or(usize::MAX)
}

fn boxed(error: impl std::error::Error + Send + Sync + 'static) -> DecompressError {
    DecompressError {
        source: Box::new(error),
    }
}

#[cfg(all(test, feature = "compress-zlib"))]
mod tests {
    use std::io::Write as _;

    use super::*;

    /// A zlib stream holding `messages`, each ended by a sync flush.
    fn zlib_stream(messages: &[&[u8]]) -> Vec<Vec<u8>> {
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        messages
            .iter()
            .map(|message| {
                encoder.write_all(message).unwrap();
                encoder.flush().unwrap();
                std::mem::take(encoder.get_mut())
            })
            .collect()
    }

    #[test]
    fn messages_share_one_stream() {
        let parts = zlib_stream(&[br#"{"op":10}"#, br#"{"op":11}"#]);
        let mut decompressor = Decompressor::new(Scheme::Zlib, 1 << 20).unwrap();
        for (part, expected) in parts.iter().zip([br#"{"op":10}"#, br#"{"op":11}"#]) {
            assert_eq!(
                decompressor.push(part).unwrap(),
                Inflated::Message(Bytes::from_static(expected))
            );
        }
    }

    #[test]
    fn a_message_split_at_any_byte_is_reassembled() {
        let payload = br#"{"op":0,"d":{"content":"hello hello hello"}}"#;
        let compressed = zlib_stream(&[payload]).remove(0);
        for split in 1..compressed.len() {
            let mut decompressor = Decompressor::new(Scheme::Zlib, 1 << 20).unwrap();
            assert_eq!(
                decompressor.push(&compressed[..split]).unwrap(),
                Inflated::Partial,
                "split at {split}"
            );
            assert_eq!(
                decompressor.push(&compressed[split..]).unwrap(),
                Inflated::Message(Bytes::from_static(payload)),
                "split at {split}"
            );
        }
    }

    #[test]
    fn output_larger_than_a_chunk_is_drained_completely() {
        let big: Vec<u8> = (0..CHUNK * 3 + 17).map(|i| b'a' + (i % 23) as u8).collect();
        let part = zlib_stream(&[&big]).remove(0);
        let mut decompressor = Decompressor::new(Scheme::Zlib, 1 << 20).unwrap();
        assert_eq!(
            decompressor.push(&part).unwrap(),
            Inflated::Message(Bytes::from(big))
        );
    }

    #[test]
    fn a_reused_buffer_shows_nothing_of_earlier_messages() {
        let mut messages: Vec<Vec<u8>> = Vec::new();
        for (index, len) in [COPY_MAX, 1, CHUNK, 5, CHUNK + 1, COPY_MAX + 1, 3, 40_000, 2]
            .into_iter()
            .enumerate()
        {
            messages.push(vec![b'a' + index as u8; len]);
        }
        let parts = zlib_stream(&messages.iter().map(Vec::as_slice).collect::<Vec<_>>());
        // The largest message passes the limit.
        let mut decompressor = Decompressor::new(Scheme::Zlib, CHUNK + 1).unwrap();
        for (part, message) in parts.iter().zip(messages) {
            let expected = if message.len() > CHUNK + 1 {
                Inflated::Oversized {
                    size: message.len(),
                }
            } else {
                Inflated::Message(Bytes::from(message))
            };
            assert_eq!(decompressor.push(part).unwrap(), expected);
        }
    }

    #[test]
    fn a_message_far_beyond_the_limit_breaks_the_stream() {
        assert_eq!(ceiling(1000), 512 * 1024 * 1024);
        assert_eq!(ceiling(64 * 1024 * 1024), 1024 * 1024 * 1024);
        let bomb = vec![b'x'; 2001];
        let parts = zlib_stream(&[&bomb]);
        let mut decompressor = Decompressor::new(Scheme::Zlib, 100).unwrap();
        // A small ceiling stands in for the real one, which takes half a
        // gigabyte to reach.
        decompressor.ceiling = 2000;
        assert!(decompressor.push(&parts[0]).is_err());
    }

    #[test]
    fn oversized_messages_are_dropped_and_the_stream_continues() {
        let big = vec![b'x'; 5000];
        let parts = zlib_stream(&[&big, b"after"]);
        let mut decompressor = Decompressor::new(Scheme::Zlib, 1000).unwrap();
        assert_eq!(
            decompressor.push(&parts[0]).unwrap(),
            Inflated::Oversized { size: 5000 }
        );
        assert_eq!(
            decompressor.push(&parts[1]).unwrap(),
            Inflated::Message(Bytes::from_static(b"after"))
        );
    }

    #[test]
    fn a_kept_message_holds_no_more_memory_than_its_own() {
        let small = br#"{"op":0,"d":{"content":"hello"}}"#;
        let large = vec![b'x'; CHUNK * 3];
        let mut messages: Vec<&[u8]> = vec![&small[..]; 100];
        messages.push(&large);
        messages.push(&small[..]);
        let parts = zlib_stream(&messages);
        let mut decompressor = Decompressor::new(Scheme::Zlib, 1 << 20).unwrap();
        let kept: Vec<Bytes> = parts
            .iter()
            .map(|part| match decompressor.push(part).unwrap() {
                Inflated::Message(message) => message,
                other => panic!("{other:?}"),
            })
            .collect();
        for (message, expected) in kept.into_iter().zip(messages) {
            assert_eq!(message, expected);
            // Fails while another message or the decompressor shares the
            // memory.
            let own = message.try_into_mut().expect("memory of its own");
            assert!(
                own.capacity() <= 2 * expected.len() + CHUNK / 2,
                "{} bytes for a message of {}",
                own.capacity(),
                expected.len()
            );
        }
    }

    #[test]
    fn a_dropped_message_leaves_no_large_buffer_behind() {
        let big = vec![b'x'; 40 * CHUNK];
        let parts = zlib_stream(&[&big, b"after"]);
        let mut decompressor = Decompressor::new(Scheme::Zlib, 32 * CHUNK).unwrap();
        assert!(matches!(
            decompressor.push(&parts[0]).unwrap(),
            Inflated::Oversized { .. }
        ));
        assert!(
            decompressor.out.capacity() <= CHUNK,
            "{} bytes kept",
            decompressor.out.capacity()
        );
    }

    #[test]
    fn the_event_and_guild_of_a_dropped_message_are_still_read() {
        let members = "{\"user\":{\"id\":\"9\"}},".repeat(2000);
        let big = format!(
            r#"{{"t":"GUILD_CREATE","op":0,"d":{{"members":[{members}{{}}],"id":"41771983423143937"}},"s":4}}"#
        );
        let parts = zlib_stream(&[br#"{"op":11}"#, big.as_bytes(), b"after"]);
        let mut decompressor = Decompressor::new(Scheme::Zlib, 1000).unwrap();
        assert!(matches!(
            decompressor.push(&parts[0]).unwrap(),
            Inflated::Message(_)
        ));
        assert_eq!(decompressor.dropped_event(), None);
        assert_eq!(
            decompressor.push(&parts[1]).unwrap(),
            Inflated::Oversized { size: big.len() }
        );
        assert_eq!(
            decompressor.dropped_event(),
            Some((Some(&b"GUILD_CREATE"[..]), Some(41_771_983_423_143_937)))
        );
        assert!(matches!(
            decompressor.push(&parts[2]).unwrap(),
            Inflated::Message(_)
        ));
        assert_eq!(decompressor.dropped_event(), None, "only the last message");
    }

    #[test]
    fn an_unended_message_fails_once_it_passes_the_cap() {
        let mut decompressor = Decompressor::new(Scheme::Zlib, 1000).unwrap();
        let chunk = [0x42; 512];
        let mut fed = 0;
        let error = loop {
            match decompressor.push(&chunk) {
                Ok(Inflated::Partial) => fed += chunk.len(),
                Ok(other) => panic!("unexpected {other:?}"),
                Err(error) => break error,
            }
            assert!(fed <= pending_cap(1000), "the buffer grew past the cap");
        };
        assert!(error.to_string().contains("without the end"), "{error}");
        decompressor.reset();
        let part = zlib_stream(&[b"fresh"]).remove(0);
        assert_eq!(
            decompressor.push(&part).unwrap(),
            Inflated::Message(Bytes::from_static(b"fresh"))
        );
    }

    #[test]
    fn corrupt_input_fails_and_reset_starts_over() {
        let mut decompressor = Decompressor::new(Scheme::Zlib, 1 << 20).unwrap();
        assert!(decompressor.push(&[1, 2, 3, 4, 0, 0, 0xFF, 0xFF]).is_err());
        decompressor.reset();
        let part = zlib_stream(&[b"fresh"]).remove(0);
        assert_eq!(
            decompressor.push(&part).unwrap(),
            Inflated::Message(Bytes::from_static(b"fresh"))
        );
    }
}

#[cfg(all(test, feature = "compress-zstd"))]
mod zstd_tests {
    use super::*;

    #[test]
    fn zstd_messages_share_one_context() {
        let mut encoder = zstd::stream::raw::Encoder::new(3).unwrap();
        let mut decompressor = Decompressor::new(Scheme::Zstd, 1 << 20).unwrap();
        for message in [&b"first message"[..], b"second message"] {
            use zstd::stream::raw::{InBuffer, Operation, OutBuffer};
            let mut out = vec![0; 1024];
            let mut output = OutBuffer::around(&mut out[..]);
            let mut input = InBuffer::around(message);
            encoder.run(&mut input, &mut output).unwrap();
            encoder.flush(&mut output).unwrap();
            let written = output.pos();
            assert_eq!(
                decompressor.push(&out[..written]).unwrap(),
                Inflated::Message(Bytes::copy_from_slice(message))
            );
        }
    }
}

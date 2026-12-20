//! `micro-gateway`: instruction counts of the gateway's per-message hot
//! path under Valgrind's Callgrind (with gungraun): the peek scanner, the
//! transport decompressors, the parse of the most frequent events and the
//! guild finder for events that failed to parse.
//!
//! Linux only (Valgrind); elsewhere this builds to a stub. Run it through
//! the gate, `cargo xtask bench-gate` (see `benches/README.md`).

#[cfg(target_os = "linux")]
#[allow(dead_code)]
mod fixtures;

#[cfg(target_os = "linux")]
mod linux {
    use std::hint::black_box;
    use std::io::Write as _;

    use bytes::Bytes;
    use gungraun::{library_benchmark, library_benchmark_group};
    use rda_gateway::dispatch::{DispatchParseError, Payload};
    use rda_gateway::pipeline::process;
    use rda_gateway::shard::compress::{Decompressor, Inflated, Scheme};
    use rda_gateway::shard::peek::{Envelope, peek};
    use rda_model::decode::DecodeReport;
    use rda_model::gateway::{DispatchEvent, EventKind};
    use rda_model::id::GuildId;
    use rda_model::interaction::{InteractionData, InteractionDetails, InteractionType};
    use rda_model::json::FromJson;
    use rda_model::raw::RawValue;
    use serde_json::json;

    use crate::fixtures::{self, GUILD_ID, GuildSize};

    /// The largest payload of the peek benchmarks: about 5 MB, a
    /// `GUILD_CREATE` with 5,000 members.
    const LARGE_MEMBERS: usize = 5_000;

    /// The decompressor limit: far above every payload here.
    const LIMIT: usize = 64 << 20;

    fn message_1k() -> Vec<u8> {
        fixtures::dispatch("MESSAGE_CREATE", 42, &fixtures::small_message_create())
    }

    fn message_3k() -> Vec<u8> {
        fixtures::dispatch("MESSAGE_CREATE", 42, &fixtures::message_create())
    }

    fn large_guild() -> Vec<u8> {
        fixtures::guild_create(
            GUILD_ID,
            GuildSize {
                members: LARGE_MEMBERS,
                ..GuildSize::LARGE
            },
        )
    }

    fn fast(data: fn() -> Vec<u8>) -> Vec<u8> {
        fixtures::dispatch("GUILD_CREATE", 7, &data())
    }

    fn slow(data: fn() -> Vec<u8>) -> Vec<u8> {
        fixtures::dispatch_data_first("GUILD_CREATE", 7, &data())
    }

    // Envelope of a dispatch in Discord's key order: `d` is not scanned.
    #[library_benchmark]
    #[bench::message_1k(args = (), setup = message_1k)]
    #[bench::message_3k(args = (), setup = message_3k)]
    #[bench::guild_5m(args = (large_guild), setup = fast)]
    fn peek_fast(message: Vec<u8>) -> (Vec<u8>, Envelope) {
        let envelope = peek(black_box(&message)).expect("a valid message");
        (message, envelope)
    }

    fn message_1k_data_first() -> Vec<u8> {
        fixtures::dispatch_data_first("MESSAGE_CREATE", 42, &fixtures::small_message_create())
    }

    fn message_3k_data_first() -> Vec<u8> {
        fixtures::dispatch_data_first("MESSAGE_CREATE", 42, &fixtures::message_create())
    }

    // Envelope of a dispatch with `d` first: the whole payload is
    // stepped over.
    #[library_benchmark]
    #[bench::message_1k(args = (), setup = message_1k_data_first)]
    #[bench::message_3k(args = (), setup = message_3k_data_first)]
    #[bench::guild_5m(args = (large_guild), setup = slow)]
    fn peek_slow(message: Vec<u8>) -> (Vec<u8>, Envelope) {
        let envelope = peek(black_box(&message)).expect("a valid message");
        (message, envelope)
    }

    /// The stream before the measured message: a presence update, so the
    /// measured message is decompressed by a warm decompressor with some
    /// history, like on a live connection.
    fn warm_up() -> Vec<u8> {
        fixtures::dispatch("PRESENCE_UPDATE", 41, &fixtures::presence_update())
    }

    fn zlib_stream(messages: &[Vec<u8>]) -> Vec<Vec<u8>> {
        let mut encoder =
            flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        messages
            .iter()
            .map(|message| {
                encoder.write_all(message).expect("in memory");
                // Discord ends every message with a sync flush.
                encoder.flush().expect("in memory");
                std::mem::take(encoder.get_mut())
            })
            .collect()
    }

    fn zstd_stream(messages: &[Vec<u8>]) -> Vec<Vec<u8>> {
        use zstd::stream::raw::{InBuffer, Operation as _, OutBuffer};
        // discord: Discord compresses zstd-stream with level 6 (see the
        // gateway's "Transport Compression"); the level only changes the
        // input here, not the decompressor's work per byte much.
        let mut encoder = zstd::stream::raw::Encoder::new(6).expect("a zstd context");
        messages
            .iter()
            .map(|message| {
                let mut out = vec![0; message.len() + 1024];
                let mut output = OutBuffer::around(&mut out[..]);
                let mut input = InBuffer::around(message);
                encoder.run(&mut input, &mut output).expect("compresses");
                encoder.flush(&mut output).expect("flushes");
                let written = output.pos();
                out.truncate(written);
                out
            })
            .collect()
    }

    /// A decompressor that has seen [`warm_up`], and the compressed
    /// `message` that follows it.
    fn warm(scheme: Scheme, message: Vec<u8>) -> (Decompressor, Vec<u8>) {
        let messages = [warm_up(), message];
        let mut parts = match scheme {
            Scheme::Zlib => zlib_stream(&messages),
            Scheme::Zstd => zstd_stream(&messages),
            _ => unreachable!("both schemes are enabled"),
        };
        let mut decompressor = Decompressor::new(scheme, LIMIT).expect("a decompressor");
        let first = decompressor.push(&parts[0]).expect("decompresses");
        assert!(matches!(first, Inflated::Message(_)));
        (decompressor, parts.pop().expect("two parts"))
    }

    fn zlib_message() -> (Decompressor, Vec<u8>) {
        warm(Scheme::Zlib, message_3k())
    }

    fn zlib_guild() -> (Decompressor, Vec<u8>) {
        warm(
            Scheme::Zlib,
            fast(|| fixtures::guild_create(GUILD_ID, GuildSize::MEDIUM)),
        )
    }

    fn zstd_message() -> (Decompressor, Vec<u8>) {
        warm(Scheme::Zstd, message_3k())
    }

    fn zstd_guild() -> (Decompressor, Vec<u8>) {
        warm(
            Scheme::Zstd,
            fast(|| fixtures::guild_create(GUILD_ID, GuildSize::MEDIUM)),
        )
    }

    // One compressed gateway message through a warm decompressor.
    #[library_benchmark]
    #[bench::zlib_message_3k(args = (), setup = zlib_message)]
    #[bench::zlib_guild_m(args = (), setup = zlib_guild)]
    #[bench::zstd_message_3k(args = (), setup = zstd_message)]
    #[bench::zstd_guild_m(args = (), setup = zstd_guild)]
    fn decompress(input: (Decompressor, Vec<u8>)) -> (Decompressor, Inflated) {
        let (mut decompressor, compressed) = input;
        let inflated = decompressor
            .push(black_box(&compressed))
            .expect("decompresses");
        (decompressor, inflated)
    }

    fn input(kind: EventKind, data: Vec<u8>) -> (EventKind, Vec<u8>) {
        (kind, data)
    }

    fn message_create() -> (EventKind, Vec<u8>) {
        input(EventKind::MessageCreate, fixtures::message_create())
    }

    fn guild_create(size: GuildSize) -> (EventKind, Vec<u8>) {
        input(
            EventKind::GuildCreate,
            fixtures::guild_create(GUILD_ID, size),
        )
    }

    fn presence_update() -> (EventKind, Vec<u8>) {
        input(EventKind::PresenceUpdate, fixtures::presence_update())
    }

    fn interaction_create() -> (EventKind, Vec<u8>) {
        input(EventKind::InteractionCreate, fixtures::interaction_create())
    }

    fn components() -> (EventKind, Vec<u8>) {
        input(
            EventKind::MessageCreate,
            fixtures::components_message_create(),
        )
    }

    // Parse of a dispatch's `d` payload into its typed event.
    #[library_benchmark]
    #[bench::message_create(args = (), setup = message_create)]
    #[bench::guild_create_s(args = (GuildSize::SMALL), setup = guild_create)]
    #[bench::guild_create_m(args = (GuildSize::MEDIUM), setup = guild_create)]
    #[bench::guild_create_l(args = (GuildSize::LARGE), setup = guild_create)]
    #[bench::presence_update(args = (), setup = presence_update)]
    #[bench::interaction_create(args = (), setup = interaction_create)]
    #[bench::components_v2_message(args = (), setup = components)]
    fn parse(input: (EventKind, Vec<u8>)) -> (Vec<u8>, DispatchEvent) {
        let (kind, mut data) = input;
        let event =
            DispatchEvent::from_json(black_box(kind), black_box(&mut data)).expect("parses");
        // Returned, so freeing the buffer is not measured.
        (data, event)
    }

    /// The parse error of `event` with payload `data`, whose `field` has
    /// the wrong type.
    fn parse_error(event: &str, data: &[u8], field: &str) -> Box<DispatchParseError> {
        let data = fixtures::with_wrong_type(data, field, json!(true));
        let frame = fixtures::dispatch(event, 42, &data);
        match process::parse(Bytes::from(frame)) {
            Payload::ParseError(failed) => failed,
            _ => panic!("the payload parsed"),
        }
    }

    fn message_parse_error() -> Box<DispatchParseError> {
        parse_error("MESSAGE_CREATE", &fixtures::message_create(), "channel_id")
    }

    fn guild_parse_error() -> Box<DispatchParseError> {
        parse_error(
            "GUILD_CREATE",
            &fixtures::guild_create(GUILD_ID, GuildSize::MEDIUM),
            "roles",
        )
    }

    // The guild of an event that failed to parse, read from its raw frame
    // to repair the cache: the payload is stepped over except for its
    // top-level `id` and `guild_id`.
    #[library_benchmark]
    #[bench::message_3k(args = (), setup = message_parse_error)]
    #[bench::guild_m(args = (), setup = guild_parse_error)]
    fn unparsed_guild_id(
        failed: Box<DispatchParseError>,
    ) -> (Box<DispatchParseError>, Option<GuildId>) {
        let guild = black_box(&failed).guild_id();
        assert_eq!(guild.map(GuildId::get), Some(GUILD_ID));
        (failed, guild)
    }

    fn interaction_payload() -> RawValue {
        RawValue::from_json(&mut fixtures::interaction_create()).expect("a valid fixture")
    }

    // The second stage of reading an `INTERACTION_CREATE` payload (2.5 KB)
    // as the interaction worker does: its typed `data` (a subcommand with
    // four options and a resolved user and member) and the other typed
    // top-level fields, read from the payload, which stays whole.
    #[library_benchmark]
    #[bench::command(args = (), setup = interaction_payload)]
    fn interaction_read(
        payload: RawValue,
    ) -> (RawValue, InteractionData, InteractionDetails, DecodeReport) {
        let mut report = DecodeReport::new();
        let data = InteractionData::parse_borrowed(
            InteractionType::ApplicationCommand,
            black_box(&payload).get("data"),
            &mut report,
        );
        let details = InteractionDetails::parse_reported(black_box(&payload), &mut report);
        (payload, data, details, report)
    }

    library_benchmark_group!(
        name = gateway;
        benchmarks = peek_fast, peek_slow, decompress, parse, unparsed_guild_id, interaction_read
    );
}

#[cfg(target_os = "linux")]
use linux::gateway;

#[cfg(target_os = "linux")]
gungraun::main!(library_benchmark_groups = gateway);

#[cfg(not(target_os = "linux"))]
fn main() {
    // Valgrind runs on Linux only; `cargo xtask bench-gate` runs these
    // benchmarks there (WSL works).
}

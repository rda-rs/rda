//! `micro-alloc`: heap allocations of the receive path, counted by the
//! counting global allocator of `rda_bench::measure` (no Valgrind).
//!
//! Every benchmark runs twice on fresh inputs and only the second run is
//! counted, so one-time initialization (lazily built statics) does not
//! show up. Inputs are built and results dropped outside the counted
//! closure. Counts are exact and repeatable for a given build.
//!
//! Prints one JSON object per benchmark (`name`, `allocations`, `bytes`);
//! `cargo xtask bench-gate` reads them and compares them with the baseline.
//! This target is separate from the instruction-count targets on purpose:
//! the counting allocator would distort their instruction counts.

// The results go to standard output for the gate to read.
#![allow(clippy::print_stdout)]

#[allow(dead_code)]
mod fixtures;

use bytes::{Bytes, BytesMut};
use rda_bench::measure::{Heap, heap};
use rda_cache::{Cache, CachePolicy, MemberPolicy};
use rda_gateway::dispatch::Payload;
use rda_gateway::pipeline::process::parse;
use rda_model::decode::DecodeReport;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::interaction::{InteractionData, InteractionDetails, InteractionType};
use rda_model::json::FromJson;
use rda_model::message::Message;
use rda_model::raw::RawValue;

use crate::fixtures::{FIRST_MEMBER_ID, GUILD_ID, GuildSize, OTHER_GUILD_ID};

/// A frame as the shard hands it to the processing task: a frozen slice of
/// the decompression buffer, so slicing it shares the buffer.
fn frame(message: &[u8]) -> Bytes {
    BytesMut::from(message).freeze()
}

fn event(kind: EventKind, mut data: Vec<u8>) -> DispatchEvent {
    DispatchEvent::from_json(kind, &mut data).expect("a valid fixture")
}

fn parsed(frame: Bytes) -> DispatchEvent {
    match parse(frame) {
        Payload::Event(event) => event,
        _ => panic!("the fixture did not parse"),
    }
}

/// A cache with a medium guild (100 members, 50 roles, 50 channels) and
/// a small one, with `members` as its member policy.
fn cache(members: MemberPolicy) -> Cache {
    let cache = Cache::with_policy(CachePolicy::default().members(members));
    cache.apply(&event(
        EventKind::GuildCreate,
        fixtures::guild_create(GUILD_ID, GuildSize::MEDIUM),
    ));
    cache.apply(&event(
        EventKind::GuildCreate,
        fixtures::guild_create(OTHER_GUILD_ID, GuildSize::SMALL),
    ));
    cache
}

/// Runs `measured` on the input of `setup` twice and returns the heap use
/// of the second run.
fn count<I, O>(setup: impl Fn() -> I, measured: impl Fn(I) -> O) -> Heap {
    let mut last = Heap::default();
    for _ in 0..2 {
        let input = setup();
        let (output, used) = heap(|| measured(input));
        drop(output);
        last = used;
    }
    last
}

fn message_frame() -> Bytes {
    frame(&fixtures::dispatch(
        "MESSAGE_CREATE",
        42,
        &fixtures::message_create(),
    ))
}

fn main() {
    let new_user = FIRST_MEMBER_ID + 10_000;
    let benchmarks: [(&str, Heap); 9] = [
        // Peek and parse of a typical 0.9 KB `MESSAGE_CREATE` frame: short
        // text, author and member, no embeds, attachments or components.
        (
            "message_create::parse_typical",
            count(
                || {
                    frame(&fixtures::dispatch(
                        "MESSAGE_CREATE",
                        41,
                        &fixtures::typical_message_create(),
                    ))
                },
                parse,
            ),
        ),
        // Peek and parse of a rich 2.8 KB `MESSAGE_CREATE` frame (embed,
        // attachment, reaction, mention, a row of buttons).
        ("message_create::parse", count(message_frame, parse)),
        // The same frame parsed and applied to a cache with the default
        // policy: what the processing task does before dispatching it.
        (
            "message_create::receive",
            count(
                || (cache(MemberPolicy::default()), message_frame()),
                |(cache, frame)| {
                    let event = parsed(frame);
                    let applied = cache.apply(&event);
                    (cache, event, applied)
                },
            ),
        ),
        // Peek and parse of a 2.5 KB `INTERACTION_CREATE` frame.
        (
            "interaction_create::parse",
            count(
                || {
                    frame(&fixtures::dispatch(
                        "INTERACTION_CREATE",
                        43,
                        &fixtures::interaction_create(),
                    ))
                },
                parse,
            ),
        ),
        // The second stage of the same payload, parsed: its typed `data`
        // and the other typed top-level fields, read from the payload as
        // the interaction worker does (the payload stays whole).
        (
            "interaction_create::read",
            count(
                || {
                    RawValue::from_json(&mut fixtures::interaction_create())
                        .expect("a valid fixture")
                },
                |payload| {
                    let mut report = DecodeReport::new();
                    let data = InteractionData::parse_borrowed(
                        InteractionType::ApplicationCommand,
                        payload.get("data"),
                        &mut report,
                    );
                    let details = InteractionDetails::parse_reported(&payload, &mut report);
                    (payload, data, details, report)
                },
            ),
        ),
        // The 2.4 KB REST response to creating the rich message above,
        // parsed into a `Message`.
        (
            "message::from_json",
            count(fixtures::rest_message, |mut body| {
                let message = Message::from_json(&mut body).expect("a valid fixture");
                (body, message)
            }),
        ),
        // A parsed medium `GUILD_CREATE` (140 KB) applied to an empty
        // cache that keeps every member.
        (
            "guild_create::apply_m",
            count(
                || {
                    (
                        Cache::with_policy(CachePolicy::default().members(MemberPolicy::all())),
                        event(
                            EventKind::GuildCreate,
                            fixtures::guild_create(GUILD_ID, GuildSize::MEDIUM),
                        ),
                    )
                },
                |(cache, event)| {
                    let applied = cache.apply(&event);
                    (cache, event, applied)
                },
            ),
        ),
        // A parsed `GUILD_MEMBER_ADD` of a user in no other guild.
        (
            "member::insert",
            count(
                || {
                    (
                        cache(MemberPolicy::all()),
                        event(
                            EventKind::GuildMemberAdd,
                            fixtures::member_add(GUILD_ID, new_user),
                        ),
                    )
                },
                |(cache, event)| {
                    let applied = cache.apply(&event);
                    (cache, event, applied)
                },
            ),
        ),
        // A parsed `GUILD_MEMBER_ADD` whose user is cached through another
        // guild already: the user entry is shared.
        (
            "member::insert_shared_user",
            count(
                || {
                    (
                        cache(MemberPolicy::all()),
                        event(
                            EventKind::GuildMemberAdd,
                            fixtures::member_add(OTHER_GUILD_ID, FIRST_MEMBER_ID + 50),
                        ),
                    )
                },
                |(cache, event)| {
                    let applied = cache.apply(&event);
                    (cache, event, applied)
                },
            ),
        ),
    ];
    for (name, used) in benchmarks {
        println!(
            "{}",
            serde_json::json!({
                "name": format!("micro_alloc::{name}"),
                "allocations": used.allocations,
                "bytes": used.allocated,
            })
        );
    }
}

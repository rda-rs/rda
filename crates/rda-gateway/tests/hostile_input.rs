//! Damaged and made-up input: no parser may panic, hang or disagree with
//! the others. `RDA_HOSTILE_ROUNDS` runs more than the usual rounds.

mod hostile;

/// Changes `seed` in a few places, now and then with a piece of `other`.
fn damage(random: &mut fastrand::Rng, seed: &[u8], other: &[u8]) -> Vec<u8> {
    const TELLING: &[u8] = b"\0\x01\x7F\x80\xFF\"\\{}[]:,0-9eE.ntu ";
    let mut data = seed.to_vec();
    for _ in 0..random.usize(1..8) {
        let at = random.usize(..=data.len());
        let end = (at + random.usize(..16)).min(data.len());
        match random.u8(..7) {
            0 if at < data.len() => data[at] ^= 1 << random.u8(..8),
            1 if at < data.len() => data[at] = random.choice(TELLING.iter().copied()).unwrap(),
            2 => data.insert(at, random.choice(TELLING.iter().copied()).unwrap()),
            3 => drop(data.drain(at..end)),
            4 => data.truncate(at.max(1)),
            5 => {
                let piece = data[at..end].to_vec();
                data.splice(at..at, piece);
            }
            _ => {
                let from = random.usize(..=other.len());
                let to = (from + random.usize(..32)).min(other.len());
                data.splice(at..end, other[from..to].iter().copied());
            }
        }
    }
    data
}

fn rounds() -> u32 {
    let set = std::env::var("RDA_HOSTILE_ROUNDS").ok();
    set.and_then(|rounds| rounds.parse().ok()).unwrap_or(20_000)
}

fn seeds() -> Vec<Vec<u8>> {
    let frames: [&[u8]; 8] = [
        br#"{"op":0,"s":3,"t":"GUILD_DELETE","d":{"id":"81384788765712384"}}"#,
        br#"{"t":null,"s":null,"op":10,"d":{"heartbeat_interval":41250,"_trace":["a"]}}"#,
        br#"{"op":11}"#,
        br#"{"op":9,"d":false,"s":null,"t":null}"#,
        br#"{"d":{"t":"x","op":1},"op":0,"t":"BRAND_NEW","s":4}"#,
        br#"{"op":0,"s":5,"t":"TYPING_START","d":{"channel_id":"1","user_id":"2","timestamp":1700000000}}"#,
        br#"{"op":0,"s":6,"t":"MESSAGE_CREATE","d":{"id":"3","channel_id":"1","author":{"id":"2","username":"a","discriminator":"0","avatar":null},"content":"\u00dcber \ud83d\ude00 \"x\"","timestamp":"2026-01-01T00:00:00.000000+00:00","edited_timestamp":null,"tts":false,"mention_everyone":false,"mentions":[],"mention_roles":[],"attachments":[],"embeds":[{"title":"t","fields":[{"name":"n","value":"v"}]}],"pinned":false,"type":0,"components":[{"type":1,"components":[{"type":2,"style":1,"custom_id":"c"}]}]}}"#,
        br#"{"op":0,"s":7,"t":"INTERACTION_CREATE","d":{"id":"1","application_id":"2","type":2,"token":"t","version":1,"data":{"id":"3","name":"n","type":1,"options":[{"name":"o","type":4,"value":5}]},"user":{"id":"2","username":"a","discriminator":"0","avatar":null}}}"#,
    ];
    let mut seeds: Vec<Vec<u8>> = frames.iter().map(|frame| frame.to_vec()).collect();
    broker_seeds(&mut seeds);
    seeds
}

#[cfg(not(feature = "unstable-event-source"))]
fn broker_seeds(_: &mut Vec<Vec<u8>>) {}

/// What a broker delivers.
#[cfg(feature = "unstable-event-source")]
fn broker_seeds(seeds: &mut Vec<Vec<u8>>) {
    use bytes::Bytes;
    use rda_base::time::Wall;
    use rda_gateway::source::command::ShardCommand;
    use rda_gateway::source::{EventEnvelope, codec, command};

    let raw = Bytes::copy_from_slice(&seeds[0]);
    let mut event = EventEnvelope::new(
        1,
        "session",
        2,
        3,
        4,
        "GUILD_DELETE",
        raw,
        Wall::from_unix_millis(5),
    );
    event.traceparent = Some("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01".into());
    seeds.push(codec::encode(&event, None));
    let payload = Bytes::from_static(br#"{"op":3,"d":{"since":null}}"#);
    let command = ShardCommand::new(1, payload, Wall::from_unix_millis(5)).unwrap();
    seeds.push(command::encode(&command.reply_partition(7), None));
}

#[test]
fn damaged_messages_are_read_without_trouble() {
    let seeds = seeds();
    for seed in &seeds {
        hostile::check(seed);
    }
    let mut random = fastrand::Rng::with_seed(11);
    for _ in 0..rounds() {
        let seed = random.choice(&seeds).unwrap();
        let other = random.choice(&seeds).unwrap();
        hostile::check(&damage(&mut random, seed, other));
    }
}

/// A damaged stream ends in an error or in messages within the limit, never
/// in more memory than that.
#[cfg(feature = "compress-zlib")]
#[test]
fn damaged_compressed_streams_stay_within_the_limit() {
    use rda_gateway::shard::compress::{Decompressor, Inflated, Scheme};
    use std::io::Write as _;

    const LIMIT: usize = 64 * 1024;
    let seeds = seeds();
    let mut stream = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    let mut messages = Vec::new();
    for seed in &seeds {
        stream.write_all(&seed.repeat(20)).unwrap();
        stream.flush().unwrap();
        messages.push(std::mem::take(stream.get_mut()));
    }
    let mut random = fastrand::Rng::with_seed(12);
    for _ in 0..rounds() / 20 {
        let mut decompressor = Decompressor::new(Scheme::Zlib, LIMIT).unwrap();
        for (index, message) in messages.iter().enumerate() {
            let message = if random.u8(..4) == 0 {
                damage(
                    &mut random,
                    message,
                    &messages[(index + 1) % messages.len()],
                )
            } else {
                message.clone()
            };
            // In pieces, as a server may split it.
            let (start, end) = message.split_at(random.usize(..=message.len()));
            let read = [start, end].map(|piece| decompressor.push(piece));
            for result in &read {
                if let Ok(Inflated::Message(message)) = result {
                    assert!(message.len() <= LIMIT);
                    hostile::check(message);
                }
            }
            if read.iter().any(Result::is_err) {
                break;
            }
        }
    }
}

//! What must hold for any bytes from a voice server, from the other members
//! of a call and from audio files. Used by the tests here and, in a build for
//! fuzzing, by the fuzz targets of the repository; not part of the API.

use crate::gateway::payload;
#[cfg(feature = "mixer")]
use crate::input::PcmSource;
use crate::input::{Input, InputKind, OggOpus, OpusSource};

/// Messages of the voice gateway and the answer to the IP discovery.
pub fn server(data: &[u8]) {
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = payload::parse_text(text);
    }
    let _ = payload::parse_binary(data);
    let _ = crate::udp::parse_discovery(data);
    #[cfg(feature = "dave")]
    crate::dave::exhaust(data);
}

/// Packets of a member: `data` holds several, each after a byte with its
/// length. They are encrypted here, since anything else is dropped before it
/// is read.
#[cfg(feature = "receive")]
pub fn packets(mut data: &[u8]) {
    use crate::crypto::{Cipher, Mode};
    use crate::receive::jitter::{JitterBuffer, Released};
    use crate::rtp;

    let Some(cipher) = Cipher::new(Mode::XChaCha20Poly1305, &[7; 32]) else {
        return;
    };
    let mut decoder = crate::codec::Decoder::new().ok();
    let mut pcm = vec![0.0; crate::codec::MAX_PACKET_LEN];
    let (mut waiting, mut out) = (JitterBuffer::default(), Vec::new());
    let (mut pushed, mut released) = (0, 0);
    while let Some((length, rest)) = data.split_first() {
        let (packet, rest) = rest.split_at(rest.len().min(usize::from(*length)));
        data = rest;
        // As it arrives, not encrypted.
        let _ = rtp::open(&cipher, &mut packet.to_vec());
        let Some(first) = packet.first() else {
            continue;
        };
        let extension = if first & 0x10 == 0 { 0 } else { 4 };
        let header = 12 + 4 * usize::from(first & 0x0F) + extension;
        let mut sealed = packet.to_vec();
        if cipher.seal(&mut sealed, header, 1).is_err() {
            continue;
        }
        let Some(received) = rtp::open(&cipher, &mut sealed) else {
            continue;
        };
        if let Some(decoder) = &mut decoder {
            let _ = decoder.decode(received.payload, &mut pcm);
        }
        waiting.push(
            received.sequence,
            received.timestamp,
            received.payload.to_vec(),
            &mut out,
        );
        pushed += 1;
    }
    waiting.flush(&mut out);
    // Every packet comes out at most once, and few are made up for the lost.
    released += out
        .iter()
        .filter(|released| matches!(released, Released::Frame { .. }))
        .count();
    assert!(released <= pushed, "{released} of {pushed} packets");
    assert!(
        out.len() <= pushed * 6,
        "{} for {pushed} packets",
        out.len()
    );
}

/// An audio file.
pub fn file(data: &[u8]) {
    if let Ok(mut source) = OggOpus::new(data) {
        let _ = source.duration();
        frames(&mut source);
        let _ = source.seek(std::time::Duration::from_millis(100));
        frames(&mut source);
    }
    #[cfg(feature = "mixer")]
    if let Ok(mut source) = crate::input::Wav::new(data) {
        let _ = source.duration();
        let mut samples = [0.0; 1_920];
        while source.read(&mut samples).is_ok_and(|count| count > 0) {}
        let _ = source.seek(std::time::Duration::MAX);
        assert_eq!(source.read(&mut samples), Ok(0));
    }
    #[cfg(feature = "decode")]
    {
        let _ = crate::input::Metadata::read(data.to_vec());
        crate::input::exhaust(data);
        #[cfg(feature = "url")]
        crate::input::exhaust_hls(data);
    }
    // The choice between them.
    if let Ok(Input {
        kind: InputKind::Opus(mut source),
    }) = Input::bytes(data)
    {
        frames(&mut source);
    }
}

/// Reads to the end, which must come: every frame takes bytes of the file.
fn frames(source: &mut impl OpusSource) {
    let mut frame = Vec::new();
    while source.next_frame(&mut frame).is_ok_and(|more| more) {
        frame.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Changes `seed` in a few places, now and then with a piece of `other`.
    fn damage(random: &mut fastrand::Rng, seed: &[u8], other: &[u8], area: usize) -> Vec<u8> {
        let mut data = seed.to_vec();
        for _ in 0..random.usize(1..8) {
            let at = random.usize(..=data.len().min(area));
            let end = (at + random.usize(..16)).min(data.len());
            let any = random.u8(..);
            let telling = random.choice([0, 1, 0x7F, 0x80, 0xFF, any]).unwrap();
            match random.u8(..7) {
                0 if at < data.len() => data[at] ^= 1 << random.u8(..8),
                1 | 2 if at < data.len() => data[at] = telling,
                3 => data.insert(at, telling),
                4 => drop(data.drain(at..end)),
                5 => data.truncate(at.max(1)),
                _ => {
                    let from = random.usize(..=other.len());
                    let to = (from + random.usize(..32)).min(other.len());
                    data.splice(at..end, other[from..to].iter().copied());
                }
            }
        }
        data
    }

    /// Damages `seeds` again and again; `RDA_HOSTILE_ROUNDS` multiplies the
    /// usual rounds.
    fn run(seeds: &[&[u8]], rounds: u32, area: usize, check: impl Fn(&[u8])) {
        let more = std::env::var("RDA_HOSTILE_ROUNDS").ok();
        let more: u32 = more.and_then(|more| more.parse().ok()).unwrap_or(1);
        for seed in seeds {
            check(seed);
        }
        let mut random = fastrand::Rng::with_seed(17);
        for _ in 0..rounds * more {
            let seed = random.choice(seeds).unwrap();
            let other = random.choice(seeds).unwrap();
            check(&damage(&mut random, seed, other, area));
        }
    }

    #[test]
    fn damaged_server_messages() {
        let mut discovery = vec![0, 2, 0, 70, 0, 0, 0, 1];
        discovery.extend(b"203.0.113.7");
        discovery.resize(74, 0);
        let seeds: [&[u8]; 9] = [
            &discovery,
            br#"{"op":8,"d":{"v":8,"heartbeat_interval":41250.5}}"#,
            br#"{"op":2,"s":1,"d":{"ssrc":1,"ip":"203.0.113.7","port":1234,"modes":["aead_aes256_gcm_rtpsize"],"experiments":[]}}"#,
            br#"{"op":4,"seq":2,"d":{"mode":"aead_aes256_gcm_rtpsize","secret_key":[1,2,3],"dave_protocol_version":1}}"#,
            br#"{"op":5,"seq":3,"d":{"user_id":"81384788765712384","ssrc":4,"speaking":1}}"#,
            br#"{"op":11,"seq":4,"d":{"user_ids":["1","x"]}}"#,
            br#"{"op":21,"seq":5,"d":{"transition_id":65535,"protocol_version":1}}"#,
            br#"{"op":24,"seq":5,"d":{"transition_id":0,"protocol_version":1,"epoch":1}}"#,
            &[0, 1, 25, 0, 1, 2, 3, 4, 5, 6, 7, 8],
        ];
        run(&seeds, 1_000, usize::MAX, server);
    }

    #[cfg(feature = "receive")]
    #[test]
    fn damaged_packets() {
        let mut seed = Vec::new();
        for (sequence, first) in [(1u8, 0x80u8), (2, 0x90), (4, 0xA0), (3, 0x82), (9, 0xB1)] {
            let mut packet = vec![first, 0x78, 0, sequence, 0, 0, sequence, 0, 0, 0, 0, 1];
            packet.extend([
                0xBE, 0xDE, 0, 1, 1, 2, 3, 4, 0xFC, 0xFF, 0xFE, 1, 2, 3, 4, 2,
            ]);
            seed.push(u8::try_from(packet.len()).unwrap());
            seed.extend(packet);
        }
        run(&[&seed, &seed.repeat(4)], 3_000, usize::MAX, packets);
    }

    #[test]
    fn damaged_files() {
        let frames: Vec<Vec<u8>> = (1..20).map(|length| vec![0xFC; length * 20]).collect();
        let ogg = crate::input::tests::ogg(&frames);
        let mut wav = b"RIFF\x24\x01\0\0WAVEfmt \x10\0\0\0\x01\0\x02\0\x80\xBB\0\0\0\xEE\x02\0\x04\0\x10\0data\0\x01\0\0".to_vec();
        wav.resize(300, 5);
        // Floating-point samples: silence, no number, infinity, very loud.
        let mut float = b"RIFF\x24\x01\0\0WAVEfmt \x10\0\0\0\x03\0\x02\0\x44\xAC\0\0\x20\x62\x05\0\x08\0\x20\0data\0\x01\0\0".to_vec();
        for sample in [0.0, f32::NAN, f32::INFINITY, f32::MAX].repeat(16) {
            float.extend(sample.to_le_bytes());
        }
        run(&[&ogg, &wav, &float], 2_000, 300, file);
        #[cfg(feature = "decode")]
        run(
            &[
                include_bytes!("input/testdata/tagged.mp3"),
                include_bytes!("input/testdata/tagged.m4a"),
                include_bytes!("input/testdata/tagged.flac"),
                include_bytes!("input/testdata/tagged.ogg"),
                include_bytes!("input/testdata/tagged.opus"),
                include_bytes!("input/testdata/tone.aac"),
            ],
            60,
            1_200,
            file,
        );
        #[cfg(all(feature = "decode", feature = "url"))]
        run(
            &[
                include_bytes!("input/testdata/hls/t0.ts"),
                b"#EXTM3U\n#EXT-X-MEDIA-SEQUENCE:7\n#EXT-X-MAP:URI=\"a,b\"\n#EXTINF:4.5,\n/a.ts\n#EXTINF:4,\nb.ts\n",
                b"#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",URI=\"s\"\n#EXT-X-STREAM-INF:BANDWIDTH=1,AUDIO=\"a\"\n//a/b\n",
            ],
            2_000,
            600,
            crate::input::exhaust_hls,
        );
    }
}

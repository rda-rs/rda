//! What must hold for any bytes a gateway connection or a broker delivers.
//! Shared by `hostile_input.rs` and the fuzz target `gateway`.

use bytes::Bytes;
use rda_gateway::pipeline::process::parse;
use rda_gateway::shard::peek::{PeekError, peek};
#[cfg(feature = "unstable-event-source")]
use rda_gateway::source::{codec, command};
use serde_json::Value;

/// Reads `data` with every parser of the crate.
pub(crate) fn check(data: &[u8]) {
    envelope(data);
    let _ = parse(Bytes::copy_from_slice(data));
    #[cfg(feature = "unstable-event-source")]
    broker(data);
}

/// What was read must survive being written and read again.
#[cfg(feature = "unstable-event-source")]
fn broker(data: &[u8]) {
    if let Ok(event) = codec::decode(data, None) {
        let written = codec::encode(&event, None);
        assert_eq!(codec::decode(&written, None).as_ref(), Ok(&event));
    }
    if let Ok(read) = command::decode(data, None) {
        let written = command::encode(&read, None);
        assert_eq!(command::decode(&written, None).as_ref(), Ok(&read));
    }
}

/// The quick look at a message agrees with the full JSON parser.
fn envelope(data: &[u8]) {
    let whole = serde_json::from_slice::<Value>(data).ok();
    let quick = peek(data);
    let Some(Value::Object(whole)) = whole else {
        // The quick look reads less, so it may accept a broken message.
        return;
    };
    // `d` in front of other keys, or twice, is told apart by its parser.
    if data.windows(3).filter(|key| key == b"\"d\"").count() > 1 {
        return;
    }
    let quick = match quick {
        Ok(quick) => quick,
        Err(PeekError::TooDeep) => return,
        Err(error) => {
            let valid = whole
                .get("op")
                .and_then(Value::as_u64)
                .is_some_and(|op| op < 256)
                && whole.get("s").is_none_or(|s| s.is_null() || s.is_u64())
                && whole.get("t").is_none_or(|t| t.is_null() || t.is_string());
            // Refused, though JSON allows them: escapes in keys or in the
            // event name, and a key that comes twice and is wrong once.
            assert!(
                !valid || data.contains(&b'\\') || repeats(data),
                "{error} for {}",
                String::from_utf8_lossy(data)
            );
            return;
        }
    };
    let payload = quick.data(data).map(serde_json::from_slice::<Value>);
    if data.contains(&b'\\') || matches!(payload, Some(Err(_))) {
        return;
    }
    let text = || String::from_utf8_lossy(data);
    assert_eq!(
        whole["op"].as_u64(),
        Some(u64::from(quick.op)),
        "{}",
        text()
    );
    assert_eq!(
        whole.get("s").and_then(Value::as_u64),
        quick.seq,
        "{}",
        text()
    );
    assert_eq!(
        whole.get("t").and_then(Value::as_str).map(str::as_bytes),
        quick.event_name(data),
        "{}",
        text()
    );
    assert_eq!(
        whole.get("d"),
        payload.and_then(Result::ok).as_ref(),
        "{}",
        text()
    );
}

/// Whether a key of the envelope appears twice, at any depth.
fn repeats(data: &[u8]) -> bool {
    let count = |key: &[u8]| data.windows(key.len()).filter(|part| *part == key).count();
    [&b"\"op\""[..], b"\"s\"", b"\"t\""]
        .iter()
        .any(|key| count(key) > 1)
}

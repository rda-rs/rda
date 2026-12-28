//! Writing and reading the saved form of a job.

pub(super) fn encode(name: &str, version: u32, partition: Option<u64>, payload: &[u8]) -> Vec<u8> {
    let head = match partition {
        Some(partition) => format!(r#"{{"k":"{name}","v":{version},"p":{partition},"a":"#),
        None => format!(r#"{{"k":"{name}","v":{version},"a":"#),
    };
    let mut bytes = Vec::with_capacity(head.len() + payload.len() + 1);
    bytes.extend_from_slice(head.as_bytes());
    bytes.extend_from_slice(payload);
    bytes.push(b'}');
    bytes
}

/// The name, payload version and payload of a saved job, `None` when
/// it is not in the form [`encode`] writes.
pub(super) fn decode(bytes: &mut [u8]) -> Option<(String, u32, &mut [u8])> {
    let (name, version, _, rest) = head(bytes)?;
    let name = name.to_owned();
    if version == 0 || rest.last() != Some(&b'}') {
        return None;
    }
    let start = bytes.len() - rest.len();
    let end = bytes.len() - 1;
    Some((name, version, &mut bytes[start..end]))
}

/// The partition of a saved job, `None` when it has none or is not in
/// the form [`encode`] writes.
pub(super) fn partition(bytes: &[u8]) -> Option<u64> {
    head(bytes).and_then(|(_, _, partition, _)| partition)
}

/// The name, payload version and partition of a saved job, and the
/// bytes after `"a":`.
fn head(bytes: &[u8]) -> Option<(&str, u32, Option<u64>, &[u8])> {
    let rest = bytes.strip_prefix(br#"{"k":""#)?;
    let end = rest.iter().position(|&b| b == b'"')?;
    let name = std::str::from_utf8(&rest[..end]).ok()?;
    let rest = rest[end..].strip_prefix(br#"","v":"#)?;
    let (version, rest) = number(rest)?;
    let version = u32::try_from(version).ok()?;
    let (partition, rest) = match rest.strip_prefix(br#","p":"#) {
        Some(rest) => {
            let (partition, rest) = number(rest)?;
            (Some(partition), rest)
        }
        None => (None, rest),
    };
    let rest = rest.strip_prefix(br#","a":"#)?;
    Some((name, version, partition, rest))
}

/// The decimal number at the start of `bytes`, and what follows it.
fn number(bytes: &[u8]) -> Option<(u64, &[u8])> {
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    let value = std::str::from_utf8(&bytes[..digits]).ok()?.parse().ok()?;
    Some((value, &bytes[digits..]))
}

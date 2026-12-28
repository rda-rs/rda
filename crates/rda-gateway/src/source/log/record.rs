//! The records the log broker keeps in the `Kv` store: a consumer group's
//! progress in a partition and its member list.

/// The first byte of every record, for a later format change.
const VERSION: u8 = 1;
/// The first byte of a [`Commit`] with [`done`](Commit::done) ranges after
/// what version 1 holds. Written only when there are any: releases up to
/// 0.1.1 do not read it.
const WITH_RANGES: u8 = 2;

/// A consumer group's progress in one partition.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Commit {
    /// Every event below this offset was handled (or skipped).
    pub(super) next: u64,
    /// Events below this offset were handed to a consumer at least once.
    pub(super) delivered_to: u64,
    /// The offset whose delivery count [`attempts`](Self::attempts) is.
    pub(super) attempts_at: u64,
    /// How often the event at [`attempts_at`](Self::attempts_at) was handed
    /// out without being finished.
    pub(super) attempts: u32,
    /// Offsets above [`next`](Self::next) that were handled already, in
    /// ascending order.
    pub(super) above: Vec<u64>,
    /// More of them, as ranges from a first to a last offset, in ascending
    /// order: every event the log holds between the two was handled. For a
    /// partition with one event that takes long and many after it.
    pub(super) done: Vec<(u64, u64)>,
}

impl Commit {
    pub(super) fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(33 + self.above.len() * 8 + self.done.len() * 16);
        out.push(if self.done.is_empty() {
            VERSION
        } else {
            WITH_RANGES
        });
        out.extend_from_slice(&self.next.to_be_bytes());
        out.extend_from_slice(&self.delivered_to.to_be_bytes());
        out.extend_from_slice(&self.attempts_at.to_be_bytes());
        out.extend_from_slice(&self.attempts.to_be_bytes());
        let count = u32::try_from(self.above.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&count.to_be_bytes());
        for offset in self.above.iter().take(count as usize) {
            out.extend_from_slice(&offset.to_be_bytes());
        }
        // Up to the end of the record.
        for (first, last) in &self.done {
            out.extend_from_slice(&first.to_be_bytes());
            out.extend_from_slice(&last.to_be_bytes());
        }
        out
    }

    pub(super) fn decode(bytes: &[u8]) -> Option<Self> {
        let mut reader = Bytes(bytes);
        let version = reader.u8()?;
        if !matches!(version, VERSION | WITH_RANGES) {
            return None;
        }
        let next = reader.u64()?;
        let delivered_to = reader.u64()?;
        let attempts_at = reader.u64()?;
        let attempts = reader.u32()?;
        let count = reader.u32()? as usize;
        if count > reader.0.len() / 8 {
            return None;
        }
        let above = (0..count).map(|_| reader.u64()).collect::<Option<_>>()?;
        let mut done = Vec::new();
        while version == WITH_RANGES && !reader.0.is_empty() {
            done.push((reader.u64()?, reader.u64()?));
        }
        reader.0.is_empty().then_some(Self {
            next,
            delivered_to,
            attempts_at,
            attempts,
            above,
            done,
        })
    }
}

/// The live members of a consumer group: name and expiry (store time, Unix
/// milliseconds).
pub(super) fn encode_members(members: &[(String, u64)]) -> Vec<u8> {
    let mut out = vec![VERSION];
    for (name, expires) in members {
        let length = u16::try_from(name.len()).unwrap_or(u16::MAX);
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(&name.as_bytes()[..usize::from(length)]);
        out.extend_from_slice(&expires.to_be_bytes());
    }
    out
}

pub(super) fn decode_members(bytes: &[u8]) -> Option<Vec<(String, u64)>> {
    let mut reader = Bytes(bytes);
    if reader.u8()? != VERSION {
        return None;
    }
    let mut members = Vec::new();
    while !reader.0.is_empty() {
        let length = usize::from(reader.u16()?);
        let name = reader.take(length)?;
        let name = std::str::from_utf8(name).ok()?.to_owned();
        members.push((name, reader.u64()?));
    }
    Some(members)
}

/// A big-endian reader.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        if self.0.len() < count {
            return None;
        }
        let (head, rest) = self.0.split_at(count);
        self.0 = rest;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_and_reject_garbage() {
        let commit = Commit {
            next: 7,
            delivered_to: 12,
            attempts_at: 7,
            attempts: 2,
            above: vec![9, 11],
            done: Vec::new(),
        };
        assert_eq!(Commit::decode(&commit.encode()), Some(commit.clone()));
        let mut long = commit.encode();
        long.push(0);
        assert_eq!(Commit::decode(&long), None);
        assert_eq!(Commit::decode(&[2]), None);

        let ranges = Commit {
            done: vec![(20, 900), (902, 902)],
            ..commit
        };
        let mut encoded = ranges.encode();
        assert_eq!(Commit::decode(&encoded), Some(ranges));
        encoded.pop();
        assert_eq!(Commit::decode(&encoded), None);

        let members = vec![("a".to_owned(), 5), ("worker-b".to_owned(), 9)];
        assert_eq!(decode_members(&encode_members(&members)), Some(members));
        assert_eq!(decode_members(&[1, 0]), None);
    }

    /// What RDA 0.1.1 stored for the values in the test below. When the
    /// test fails, a consumer group would lose its place at an update: give
    /// the new format its own version, and go on reading this one.
    const RELEASED_COMMIT: &[u8] = b"\
        \x01\
        \0\0\0\0\0\0\x02\xbc\
        \0\0\0\0\0\0\x02\xc8\
        \0\0\0\0\0\0\x02\xbc\
        \0\0\0\x02\
        \0\0\0\x02\
        \0\0\0\0\0\0\x02\xbf\
        \0\0\0\0\0\0\x02\xc7";
    const RELEASED_MEMBERS: &[u8] = b"\
        \x01\
        \0\x05bot-a\
        \0\0\x01\x9bv\xda\xa8\0\
        \0\x08worker-b\
        \0\0\x01\x9bv\xda\xbc\x82";

    #[test]
    fn records_of_the_released_version_are_read_and_written() {
        let commit = Commit {
            next: 700,
            delivered_to: 712,
            attempts_at: 700,
            attempts: 2,
            above: vec![703, 711],
            done: Vec::new(),
        };
        let members = vec![
            ("bot-a".to_owned(), 1_767_225_600_000),
            ("worker-b".to_owned(), 1_767_225_605_250),
        ];
        assert_eq!(commit.encode(), RELEASED_COMMIT);
        assert_eq!(encode_members(&members), RELEASED_MEMBERS);
        assert_eq!(Commit::decode(RELEASED_COMMIT), Some(commit));
        assert_eq!(decode_members(RELEASED_MEMBERS), Some(members));
    }
}

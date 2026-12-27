//! The byte format of a snapshot: header, checksum, compression and the
//! field encoding of the body.

use rda_model::json::{self, DeserializeOwned, Serialize};

use super::SnapshotError;

/// The first bytes of every snapshot.
pub(super) const MAGIC: &[u8; 8] = b"RDACACHE";
/// The body format this version writes and reads.
pub(super) const FORMAT_VERSION: u16 = 1;
/// The body is stored as is.
const CODEC_NONE: u8 = 0;
/// The body is one LZ4 block.
const CODEC_LZ4: u8 = 1;
/// The snapshot holds the guilds of one shard.
pub(super) const SCOPE_SHARD: u8 = 0;
/// The snapshot holds the guilds of one broker partition.
pub(super) const SCOPE_PARTITION: u8 = 1;
/// The header: magic, format, codec, scope, shard (or partition), total
/// (or partition count), body length, checksum. Snapshots written before
/// partition snapshots existed have 0 (a shard) in the scope byte.
const HEADER_LEN: usize = 8 + 2 + 1 + 1 + 4 + 4 + 8 + 8;
/// Bodies smaller than this are stored uncompressed.
const COMPRESS_FROM: usize = 512;
/// How many times larger than its compressed form an LZ4 block can be at
/// most: a match token of one byte followed by 255-byte length bytes
/// copies at most 255 bytes per input byte, plus a short literal tail.
const LZ4_MAX_RATIO: usize = 255;
/// The most items a decoder reserves room for up front. A count comes from
/// the snapshot itself, so a damaged one must not reserve memory for items
/// that are not there; larger lists grow as their items are read.
const MAX_PREALLOCATED: usize = 1024;

/// The capacity to reserve for a list of `count` decoded items.
pub(super) fn capacity(count: usize) -> usize {
    count.min(MAX_PREALLOCATED)
}

/// FNV-1a over `bytes`: detects a damaged or truncated file. It is not
/// meant to resist deliberate tampering.
pub(crate) fn checksum(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// Wraps `body` in the header, compressing it when that pays. `scope` says
/// whether `shard` and `total` are a shard and the shard count or a
/// partition and the partition count.
pub(super) fn seal(body: &[u8], scope: u8, shard: u32, total: u32) -> Vec<u8> {
    let (codec, stored) = if body.len() >= COMPRESS_FROM {
        (CODEC_LZ4, lz4_flex::block::compress(body))
    } else {
        (CODEC_NONE, body.to_vec())
    };
    let mut out = Vec::with_capacity(HEADER_LEN + stored.len());
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.push(codec);
    out.push(scope);
    out.extend_from_slice(&shard.to_le_bytes());
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&(body.len() as u64).to_le_bytes());
    out.extend_from_slice(&checksum(&stored).to_le_bytes());
    out.extend_from_slice(&stored);
    out
}

/// Checks the header of `bytes`, which must be a snapshot of `scope` for
/// `shard` of `total`, and returns the decompressed body.
pub(super) fn open(
    bytes: &[u8],
    scope: u8,
    shard: u32,
    total: u32,
) -> Result<Vec<u8>, SnapshotError> {
    let mut header = Reader::new(bytes);
    if header.take(8)? != MAGIC {
        return Err(SnapshotError::UnknownFormat(
            "this is not an RDA cache snapshot".into(),
        ));
    }
    let version = u16::from_le_bytes(header.array()?);
    if version != FORMAT_VERSION {
        return Err(SnapshotError::UnknownFormat(format!(
            "format version {version}; this version of RDA reads {FORMAT_VERSION}"
        )));
    }
    let codec = header.u8()?;
    let found_scope = header.u8()?;
    let (found_shard, found_total) = (header.u32()?, header.u32()?);
    match (found_scope, scope) {
        (SCOPE_SHARD, SCOPE_SHARD) | (SCOPE_PARTITION, SCOPE_PARTITION) => {}
        (SCOPE_SHARD, _) => {
            return Err(SnapshotError::UnknownFormat(
                "a snapshot of a shard, where one of a partition was expected".into(),
            ));
        }
        (SCOPE_PARTITION, _) => {
            return Err(SnapshotError::UnknownFormat(
                "a snapshot of a partition, where one of a shard was expected".into(),
            ));
        }
        (other, _) => {
            return Err(SnapshotError::UnknownFormat(format!(
                "snapshot scope {other}"
            )));
        }
    }
    if (found_shard, found_total) != (shard, total) {
        return Err(if scope == SCOPE_PARTITION {
            SnapshotError::WrongPartition {
                partition: found_shard,
                partitions: found_total,
            }
        } else {
            SnapshotError::WrongShard {
                shard: found_shard,
                total: found_total,
            }
        });
    }
    let len = usize::try_from(header.u64()?)
        .map_err(|_| SnapshotError::Corrupt("the body length is too large".into()))?;
    let expected = header.u64()?;
    let stored = header.rest();
    if checksum(stored) != expected {
        return Err(SnapshotError::Checksum);
    }
    // The length is outside the checksum: check it against what the stored
    // bytes can hold before anything is allocated for it.
    let most = match codec {
        CODEC_LZ4 => stored
            .len()
            .saturating_mul(LZ4_MAX_RATIO)
            .saturating_add(16),
        _ => stored.len(),
    };
    if len > most {
        return Err(SnapshotError::Corrupt(
            "the body length is larger than the stored body can hold".into(),
        ));
    }
    let body = match codec {
        CODEC_NONE => stored.to_vec(),
        CODEC_LZ4 => lz4_flex::block::decompress(stored, len)
            .map_err(|error| SnapshotError::Corrupt(format!("decompressing: {error}")))?,
        other => {
            return Err(SnapshotError::UnknownFormat(format!(
                "compression codec {other}"
            )));
        }
    };
    if body.len() != len {
        return Err(SnapshotError::Corrupt(
            "the body length does not match".into(),
        ));
    }
    Ok(body)
}

/// Appends little-endian fields to a body.
#[derive(Default)]
pub(super) struct Writer(pub(super) Vec<u8>);

impl Writer {
    pub(super) fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    pub(super) fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn u64(&mut self, value: u64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    pub(super) fn i64(&mut self, value: i64) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    /// A count of the items that follow.
    pub(super) fn len(&mut self, len: usize) {
        self.u32(u32::try_from(len).unwrap_or(u32::MAX));
    }

    pub(super) fn bytes(&mut self, value: &[u8]) {
        self.len(value.len());
        self.0.extend_from_slice(value);
    }

    /// `value` as JSON, in Discord's shape: the model types' own encoding,
    /// read back with the same parser that reads gateway events.
    pub(super) fn json<T: Serialize + ?Sized>(&mut self, value: &T) {
        // A model value always serializes; an empty field would fail the
        // restore loudly rather than load wrong data.
        self.bytes(&json::to_vec(value).unwrap_or_default());
    }

    pub(super) fn opt_json<T: Serialize>(&mut self, value: Option<&T>) {
        match value {
            Some(value) => {
                self.u8(1);
                self.json(value);
            }
            None => self.u8(0),
        }
    }
}

/// Reads fields written by [`Writer`]; a short read is a corrupt snapshot.
pub(super) struct Reader<'a> {
    rest: &'a [u8],
    /// Where JSON values are parsed, since some parsers write to their
    /// input: one buffer for all of them.
    scratch: Vec<u8>,
}

impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self {
            rest: bytes,
            scratch: Vec::new(),
        }
    }

    pub(super) fn take(&mut self, n: usize) -> Result<&'a [u8], SnapshotError> {
        if self.rest.len() < n {
            return Err(SnapshotError::Corrupt("the snapshot is truncated".into()));
        }
        let (head, tail) = self.rest.split_at(n);
        self.rest = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], SnapshotError> {
        let mut out = [0; N];
        out.copy_from_slice(self.take(N)?);
        Ok(out)
    }

    pub(super) fn rest(self) -> &'a [u8] {
        self.rest
    }

    pub(super) fn is_empty(&self) -> bool {
        self.rest.is_empty()
    }

    pub(super) fn u8(&mut self) -> Result<u8, SnapshotError> {
        Ok(self.take(1)?[0])
    }

    pub(super) fn bool(&mut self) -> Result<bool, SnapshotError> {
        Ok(self.u8()? != 0)
    }

    pub(super) fn u32(&mut self) -> Result<u32, SnapshotError> {
        self.array().map(u32::from_le_bytes)
    }

    pub(super) fn u64(&mut self) -> Result<u64, SnapshotError> {
        self.array().map(u64::from_le_bytes)
    }

    pub(super) fn i64(&mut self) -> Result<i64, SnapshotError> {
        self.array().map(i64::from_le_bytes)
    }

    /// A count written by [`Writer::len`], bounded by the bytes left so a
    /// damaged count cannot allocate without limit.
    pub(super) fn len(&mut self) -> Result<usize, SnapshotError> {
        let len = self.u32()? as usize;
        if len > self.rest.len() {
            return Err(SnapshotError::Corrupt(
                "a count is larger than the snapshot".into(),
            ));
        }
        Ok(len)
    }

    pub(super) fn bytes(&mut self) -> Result<&'a [u8], SnapshotError> {
        let len = self.len()?;
        self.take(len)
    }

    pub(super) fn json<T: DeserializeOwned>(&mut self) -> Result<T, SnapshotError> {
        let bytes = self.bytes()?;
        self.scratch.clear();
        self.scratch.extend_from_slice(bytes);
        parse(&mut self.scratch)
    }

    pub(super) fn opt_json<T: DeserializeOwned>(&mut self) -> Result<Option<T>, SnapshotError> {
        match self.u8()? {
            0 => Ok(None),
            _ => self.json().map(Some),
        }
    }
}

/// Reads a value written by [`Writer::json`].
pub(super) fn from_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, SnapshotError> {
    parse(&mut bytes.to_vec())
}

fn parse<T: DeserializeOwned>(bytes: &mut [u8]) -> Result<T, SnapshotError> {
    json::from_slice(bytes).map_err(|error| {
        SnapshotError::Corrupt(format!("decoding a {}: {error}", short_name::<T>()))
    })
}

/// The last path segment of `T`'s name, for error messages.
fn short_name<T>() -> &'static str {
    let name = std::any::type_name::<T>();
    name.rsplit("::").next().unwrap_or(name)
}

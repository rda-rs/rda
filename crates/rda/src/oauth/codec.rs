//! The small binary format of the records this module stores: length
//! prefixed fields behind a version byte, so a record can gain fields in
//! a later version and old records stay readable.

/// Appends fields to a record.
#[derive(Default)]
pub(super) struct Writer(pub(super) Vec<u8>);

impl Writer {
    /// A record that starts with `version`.
    pub(super) fn new(version: u8) -> Self {
        Self(vec![version])
    }

    pub(super) fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    pub(super) fn i64(&mut self, value: i64) {
        self.0.extend_from_slice(&value.to_be_bytes());
    }

    /// Writes `bytes` behind a 4-byte length.
    pub(super) fn bytes(&mut self, bytes: &[u8]) {
        // Records hold tokens and URLs, far below 4 GiB.
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        self.0.extend_from_slice(&len.to_be_bytes());
        self.0.extend_from_slice(&bytes[..len as usize]);
    }

    /// Writes a presence byte and, when present, the bytes.
    pub(super) fn optional(&mut self, bytes: Option<&[u8]>) {
        match bytes {
            Some(bytes) => {
                self.u8(1);
                self.bytes(bytes);
            }
            None => self.u8(0),
        }
    }
}

/// Reads the fields of a record; every read returns `None` on a record
/// that ends too early or is malformed.
pub(super) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub(super) fn new(bytes: &'a [u8]) -> Self {
        Self(bytes)
    }

    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        if self.0.len() < len {
            return None;
        }
        let (head, rest) = self.0.split_at(len);
        self.0 = rest;
        Some(head)
    }

    pub(super) fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|bytes| bytes[0])
    }

    pub(super) fn i64(&mut self) -> Option<i64> {
        let mut out = [0; 8];
        out.copy_from_slice(self.take(8)?);
        Some(i64::from_be_bytes(out))
    }

    pub(super) fn bytes(&mut self) -> Option<&'a [u8]> {
        let mut len = [0; 4];
        len.copy_from_slice(self.take(4)?);
        self.take(u32::from_be_bytes(len) as usize)
    }

    pub(super) fn string(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }

    pub(super) fn optional(&mut self) -> Option<Option<&'a [u8]>> {
        match self.u8()? {
            0 => Some(None),
            1 => Some(Some(self.bytes()?)),
            _ => None,
        }
    }

    pub(super) fn optional_string(&mut self) -> Option<Option<String>> {
        match self.optional()? {
            Some(bytes) => Some(Some(String::from_utf8(bytes.to_vec()).ok()?)),
            None => Some(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_round_trip_and_short_records_fail() {
        let mut writer = Writer::new(1);
        writer.bytes(b"abc");
        writer.optional(None);
        writer.optional(Some(b"x"));
        writer.i64(-5);
        let record = writer.0;

        let mut reader = Reader::new(&record);
        assert_eq!(reader.u8(), Some(1));
        assert_eq!(reader.string().as_deref(), Some("abc"));
        assert_eq!(reader.optional(), Some(None));
        assert_eq!(reader.optional(), Some(Some(&b"x"[..])));
        assert_eq!(reader.i64(), Some(-5));
        assert_eq!(reader.u8(), None);

        let mut short = Reader::new(&record[..4]);
        short.u8();
        assert_eq!(short.bytes(), None);
        assert_eq!(Reader::new(&[7]).optional(), None);
    }
}

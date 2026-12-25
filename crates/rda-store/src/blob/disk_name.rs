//! How a blob name becomes a path on disk that every operating system can
//! hold.
//!
//! Each segment becomes one file or directory name:
//!
//! - `a-z`, `0-9`, `-`, `_` and `.` stay; every other byte becomes `%` and
//!   two lowercase hex digits. Upper case is written this way too, since
//!   Windows and macOS take `A` and `a` for the same file.
//! - The last `.` of a segment that ends with one, and the first letter of a
//!   name that Windows keeps for devices (`con`, `nul.txt`), are written as
//!   hex as well.
//! - The blob `a` and the blob `a/b` may both exist, but a file and a
//!   directory cannot share a name. So a file whose segment has no `.`, and
//!   a directory whose segment has one, get a `%` at the end. The usual
//!   `transcripts/12.html` needs neither and looks the same on disk.
//!
//! Two segments never get the same name on disk, and [`decode`] turns only
//! names made this way back, so other files in the directory are ignored.
//! The longest name on disk is three bytes for each of the
//! [`MAX_SEGMENT_LEN`](super::MAX_SEGMENT_LEN) bytes and the `%`: below the
//! 255 that file systems allow.

use std::fmt::Write as _;
use std::path::PathBuf;

/// Names Windows keeps for devices, alone or before a `.`.
/// <https://learn.microsoft.com/windows/win32/fileio/naming-a-file>
const DEVICES: [&str; 4] = ["con", "prn", "aux", "nul"];

/// The path of the blob `name`, relative to the root. `name` must have
/// passed [`check_name`](super::check_name).
pub(super) fn path(name: &str) -> PathBuf {
    let mut path = PathBuf::new();
    let mut segments = name.split('/').peekable();
    while let Some(segment) = segments.next() {
        path.push(encode(segment, segments.peek().is_some()));
    }
    path
}

/// The name on disk of `segment`, for a directory or a file.
fn encode(segment: &str, directory: bool) -> String {
    let bytes = segment.as_bytes();
    let device = is_device(segment);
    let mut name = String::with_capacity(bytes.len() + 1);
    for (index, &byte) in bytes.iter().enumerate() {
        let plain = match byte {
            b'a'..=b'z' => !(device && index == 0),
            b'0'..=b'9' | b'-' | b'_' => true,
            // Windows drops a `.` at the end of a name.
            b'.' => index + 1 < bytes.len(),
            _ => false,
        };
        if plain {
            name.push(char::from(byte));
        } else {
            // Writing to a `String` cannot fail.
            let _ = write!(name, "%{byte:02x}");
        }
    }
    if segment.contains('.') == directory {
        name.push('%');
    }
    name
}

/// The segment that [`encode`] writes as `name`, or `None` when it writes
/// none that way.
pub(super) fn decode(name: &str, directory: bool) -> Option<String> {
    let text = name.strip_suffix('%').unwrap_or(name);
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        if first == b'%' {
            let (digits, tail) = tail.split_at_checked(2)?;
            let digits = std::str::from_utf8(digits).ok()?;
            bytes.push(u8::from_str_radix(digits, 16).ok()?);
            rest = tail;
        } else {
            bytes.push(first);
            rest = tail;
        }
    }
    let segment = String::from_utf8(bytes).ok()?;
    // Encoding it again checks every rule at once, such as lowercase digits
    // and the `%` at the end.
    (encode(&segment, directory) == name).then_some(segment)
}

fn is_device(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or_default();
    // Windows also ignores spaces after the stem, but those are written as
    // hex and so are no spaces on disk.
    DEVICES.contains(&stem)
        || ["com", "lpt"].iter().any(|port| {
            stem.strip_prefix(port)
                .is_some_and(|digit| matches!(digit.as_bytes(), [b'0'..=b'9']))
        })
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::path::Path;

    use super::{decode, encode, path};
    use crate::blob::MAX_SEGMENT_LEN;

    #[test]
    fn usual_names_look_the_same_on_disk() {
        let expected: std::path::PathBuf =
            ["transcripts", "123", "ticket_4-a.html"].iter().collect();
        assert_eq!(path("transcripts/123/ticket_4-a.html"), expected);
    }

    #[test]
    fn names_an_operating_system_cannot_hold_are_written_differently() {
        for (segment, file) in [
            ("C:", "%43%3a%"),
            ("a b.txt", "a%20b.txt"),
            ("con", "%63on%"),
            ("nul.txt", "%6eul.txt"),
            ("com1.a.b", "%63om1.a.b"),
            ("com10.txt", "com10.txt"),
            ("console.log", "console.log"),
            ("ends.", "ends%2e"),
            ("...", "..%2e"),
            ("backup", "backup%"),
            ("Über.txt", "%c3%9cber.txt"),
            ("50%.txt", "50%25.txt"),
        ] {
            assert_eq!(encode(segment, false), file, "{segment}");
        }
        assert_eq!(encode("v1.2", true), "v1.2%");
        assert_eq!(encode("aux", true), "%61ux");
    }

    #[test]
    fn every_segment_has_its_own_name_and_comes_back() {
        let segments = [
            "a",
            "A",
            "a.",
            "a.b",
            "a%",
            "a%2e",
            "%",
            "%25",
            ".a",
            "...",
            "con",
            "CON",
            "con.",
            "nul.txt",
            "a b",
            "a\u{e9}",
            "ae\u{301}",
            "\u{1f600}",
            "*?<>|\":",
            "~1",
            "-",
            "_",
        ];
        let mut seen = HashSet::new();
        for segment in segments {
            for directory in [false, true] {
                let name = encode(segment, directory);
                assert_eq!(decode(&name, directory).as_deref(), Some(segment), "{name}");
                assert_eq!(decode(&name, !directory), None, "{name}");
                assert!(seen.insert(name.to_lowercase()), "{name} is there twice");
                assert_eq!(Path::new(&name).components().count(), 1, "{name}");
            }
        }
    }

    #[test]
    fn other_files_are_ignored() {
        for name in [
            ".DS_Store",
            "%partial",
            "a%2E",
            "a%2",
            "a%zz.txt",
            "a%+1.txt",
            "x y.txt",
        ] {
            assert_eq!(decode(name, false), None, "{name}");
            assert_eq!(decode(name, true), None, "{name}");
        }
    }

    #[test]
    fn the_longest_segment_fits() {
        let segment = "\u{1f600}".repeat(MAX_SEGMENT_LEN / 4);
        assert!(encode(&segment, false).len() <= 255);
        assert!(encode(&segment, true).len() <= 255);
    }
}

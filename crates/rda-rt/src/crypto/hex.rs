//! Strict hexadecimal decoding for keys and signatures.
//!
//! Only the digits `0-9`, `a-f` and `A-F` are accepted, in pairs, with
//! nothing around them. Lenient parsers elsewhere accept a sign (`+f` parses
//! as a byte with `u8::from_str_radix`) or stop at the first bad digit and
//! return a shorter value; both would let a malformed header reach the
//! signature check looking well formed.

/// The value of one hex digit, or `None` for any other byte.
fn digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decodes exactly `N` bytes from `2 * N` hex digits.
pub(super) fn decode<const N: usize>(text: &str) -> Option<[u8; N]> {
    let text = text.as_bytes();
    if text.len() != N * 2 {
        return None;
    }
    let mut out = [0; N];
    let (pairs, _) = text.as_chunks::<2>();
    for (byte, &[high, low]) in out.iter_mut().zip(pairs) {
        *byte = (digit(high)? << 4) | digit(low)?;
    }
    Some(out)
}

/// Decodes any even number of hex digits (tests only).
#[cfg(test)]
pub(super) fn decode_vec(text: &str) -> Option<Vec<u8>> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let (pairs, _) = text.as_chunks::<2>();
    pairs
        .iter()
        .map(|&[high, low]| Some((digit(high)? << 4) | digit(low)?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_both_cases() {
        assert_eq!(decode::<4>("bf7DEA78"), Some([0xbf, 0x7d, 0xea, 0x78]));
        assert_eq!(decode::<0>(""), Some([]));
    }

    #[test]
    fn rejects_wrong_length_signs_spaces_and_non_ascii() {
        assert_eq!(decode::<2>("abc"), None);
        assert_eq!(decode::<2>("abcdef"), None);
        assert_eq!(decode::<2>("+fab"), None);
        assert_eq!(decode::<2>(" fab"), None);
        assert_eq!(decode::<2>("0xab"), None);
        assert_eq!(decode::<2>("ab\u{e9}"), None);
        assert_eq!(decode_vec("abc"), None);
    }
}

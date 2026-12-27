//! Reading short decimal numbers from text.
//!
//! IDs are most of what Discord sends: a `GUILD_CREATE` holds thousands of
//! them, each a string of 17 to 19 digits. Reading eight digits at once
//! takes a third of the instructions of a digit-by-digit loop.

/// The most digits that always fit in a `u64`.
const MAX_DIGITS: usize = 19;

/// The value of `text` if it is 1 to 19 ASCII digits and nothing else.
///
/// `None` says only that the text is not of that form: a longer number may
/// still fit in a `u64`, so callers then parse it the long way.
pub(crate) fn short_decimal(text: &str) -> Option<u64> {
    let bytes = text.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_DIGITS {
        return None;
    }
    let (blocks, rest) = bytes.as_chunks::<8>();
    let mut value = 0;
    for block in blocks {
        value = value * 100_000_000 + eight_digits(*block)?;
    }
    for byte in rest {
        let digit = byte.wrapping_sub(b'0');
        if digit > 9 {
            return None;
        }
        value = value * 10 + u64::from(digit);
    }
    Some(value)
}

/// The value of eight ASCII digits, the first the most significant; `None`
/// if one of the bytes is not a digit.
fn eight_digits(text: [u8; 8]) -> Option<u64> {
    // Every byte is a lane; the first digit is in the lowest one.
    let digits = u64::from_le_bytes(text) ^ 0x3030_3030_3030_3030;
    // A digit is 0 to 9 now: its high half is zero, and stays zero when 6
    // is added. (A lane that overflows has a high half to begin with.)
    if (digits | digits.wrapping_add(0x0606_0606_0606_0606)) & 0xF0F0_F0F0_F0F0_F0F0 != 0 {
        return None;
    }
    // Join neighbours: digits to pairs, pairs to fours, fours to the value.
    let pairs = (digits * 10 + (digits >> 8)) & 0x00FF_00FF_00FF_00FF;
    let fours = (pairs * 100 + (pairs >> 16)) & 0x0000_FFFF_0000_FFFF;
    Some((fours * 10_000 + (fours >> 32)) & 0xFFFF_FFFF)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn reads_every_length() {
        let digits = "9876543210987654321";
        for length in 1..=digits.len() {
            let text = &digits[..length];
            assert_eq!(short_decimal(text), Some(text.parse().unwrap()), "{text}");
        }
        for text in [
            "0",
            "00000000",
            "0000000000000000007",
            "9999999999999999999",
        ] {
            assert_eq!(short_decimal(text), Some(text.parse().unwrap()), "{text}");
        }
    }

    #[test]
    fn rejects_every_other_byte_at_every_position() {
        for length in [1, 7, 8, 9, 16, 19] {
            for at in 0..length {
                for byte in (0..128_u8).filter(|byte| !byte.is_ascii_digit()) {
                    let mut text = vec![b'9'; length];
                    text[at] = byte;
                    let text = String::from_utf8(text).unwrap();
                    assert_eq!(short_decimal(&text), None, "{text:?}");
                }
            }
        }
        // Bytes above the ASCII range.
        assert_eq!(short_decimal("1234567ü"), None);
        assert_eq!(short_decimal("ÿÿÿÿ"), None);
    }

    #[test]
    fn leaves_empty_and_long_text_to_the_caller() {
        assert_eq!(short_decimal(""), None);
        assert_eq!(short_decimal("18446744073709551615"), None);
        assert_eq!(short_decimal("00000000000000000001"), None);
    }

    /// Digits of every length around the limits, with leading zeros, and
    /// text with something else in it.
    pub(crate) const NUMBER_LIKE: &str =
        r"[0-9]{0,42}|0{0,24}[0-9]{0,20}|[0-9]{0,20}[^0-9][0-9]{0,20}|[+-][0-9]{1,20}|\PC{0,24}";

    proptest::proptest! {
        #[test]
        fn agrees_with_the_standard_parser(text in NUMBER_LIKE) {
            let digits = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
            let expected = (digits && text.len() <= MAX_DIGITS).then(|| text.parse().unwrap());
            proptest::prop_assert_eq!(short_decimal(&text), expected);
        }
    }
}

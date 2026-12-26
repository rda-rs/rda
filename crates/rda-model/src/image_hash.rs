//! Image hashes: the identifiers of avatars, icons, banners and other CDN images.

use std::fmt;

use crate::str::Str;

/// The prefix Discord puts in front of the hash of an animated image.
// discord: developers/reference.mdx, "Image Formatting" (hashes beginning with `a_`)
const ANIMATED_PREFIX: &str = "a_";

/// The hash of an image on Discord's CDN, such as an avatar or a guild icon.
///
/// Discord's hashes are 32 lowercase hex digits, prefixed with `a_` when an
/// animated version exists (`a_1269e74af4df7417b13759eae50c83dc`). Those are
/// stored compactly as [`Hex`](Self::Hex). Any other value, which Discord does
/// send for a few special images, becomes [`Other`](Self::Other) instead of an
/// error, so one unusual hash never makes a whole event or response unreadable.
///
/// Both forms convert back to exactly the text Discord sent.
///
/// # Examples
///
/// ```
/// use rda_model::image_hash::ImageHash;
///
/// let hash = ImageHash::parse("a_1269e74af4df7417b13759eae50c83dc");
/// assert!(hash.is_animated());
/// assert!(matches!(hash, ImageHash::Hex { .. }));
/// assert_eq!(hash.to_string(), "a_1269e74af4df7417b13759eae50c83dc");
///
/// let unusual = ImageHash::parse("not-a-hash");
/// assert!(matches!(unusual, ImageHash::Other(_)));
/// assert_eq!(unusual.to_string(), "not-a-hash");
/// ```
#[derive(Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ImageHash {
    /// A standard hash: 16 bytes, written as 32 lowercase hex digits.
    Hex {
        /// The hash bytes.
        bytes: [u8; 16],
        /// Whether the hash had the `a_` prefix (an animated version exists).
        animated: bool,
    },
    /// Any other value, kept verbatim.
    Other(Str),
}

impl ImageHash {
    /// Reads a hash. Never fails: values that are not a standard hash become
    /// [`Other`](Self::Other).
    pub fn parse(text: &str) -> Self {
        let (digits, animated) = match text.strip_prefix(ANIMATED_PREFIX) {
            Some(rest) => (rest, true),
            None => (text, false),
        };
        match parse_hex(digits.as_bytes()) {
            Some(bytes) => Self::Hex { bytes, animated },
            None => Self::Other(Str::new(text)),
        }
    }

    /// Whether an animated version of the image exists (the hash starts with `a_`).
    pub fn is_animated(&self) -> bool {
        match self {
            Self::Hex { animated, .. } => *animated,
            Self::Other(text) => text.starts_with(ANIMATED_PREFIX),
        }
    }
}

/// Decodes exactly 32 lowercase hex digits. Uppercase digits are rejected so that
/// the value is written back exactly as received.
fn parse_hex(digits: &[u8]) -> Option<[u8; 16]> {
    if digits.len() != 32 {
        return None;
    }
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    };
    let mut bytes = [0; 16];
    for (byte, pair) in bytes.iter_mut().zip(digits.as_chunks::<2>().0) {
        *byte = nibble(pair[0])? << 4 | nibble(pair[1])?;
    }
    Some(bytes)
}

/// Writes the hash exactly as Discord sent it.
impl fmt::Display for ImageHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hex { bytes, animated } => {
                if *animated {
                    f.write_str(ANIMATED_PREFIX)?;
                }
                bytes.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
            }
            Self::Other(text) => f.write_str(text),
        }
    }
}

impl fmt::Debug for ImageHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ImageHash({self})")
    }
}

impl serde_core::Serialize for ImageHash {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde_core::Deserialize<'de> for ImageHash {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(ImageHashVisitor)
    }
}

struct ImageHashVisitor;

impl serde_core::de::Visitor<'_> for ImageHashVisitor {
    type Value = ImageHash;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an image hash string")
    }

    fn visit_str<E: serde_core::de::Error>(self, value: &str) -> Result<ImageHash, E> {
        Ok(ImageHash::parse(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_hashes_are_compact_and_round_trip() {
        for text in [
            "1269e74af4df7417b13759eae50c83dc",
            "a_1269e74af4df7417b13759eae50c83dc",
        ] {
            let hash = ImageHash::parse(text);
            assert!(matches!(hash, ImageHash::Hex { .. }), "{text}");
            assert_eq!(hash.to_string(), text);
        }
        assert!(!ImageHash::parse("1269e74af4df7417b13759eae50c83dc").is_animated());
    }

    #[test]
    fn unusual_values_are_kept_verbatim() {
        for text in [
            "",
            "a_",
            "1269E74AF4DF7417B13759EAE50C83DC", // uppercase
            "1269e74af4df7417b13759eae50c83d",  // 31 digits
            "a_a_1269e74af4df7417b13759eae50c83dc",
            "clyde",
        ] {
            let hash = ImageHash::parse(text);
            assert!(matches!(hash, ImageHash::Other(_)), "{text}");
            assert_eq!(hash.to_string(), text);
        }
        assert!(ImageHash::parse("a_custom").is_animated());
    }

    #[test]
    fn serde_never_fails_on_strings() {
        let hash: ImageHash = serde_json::from_str("\"weird value\"").unwrap();
        assert_eq!(serde_json::to_string(&hash).unwrap(), "\"weird value\"");
        assert!(serde_json::from_str::<ImageHash>("12").is_err());
    }
}

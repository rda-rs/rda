//! [`Color`]: an RGB color for embeds, containers and roles.

use core::fmt;

/// An RGB color, such as the stripe of an embed or the accent of a
/// container.
///
/// Discord sends and takes colors as one integer, `0xRRGGBB`; this type
/// keeps the lower 24 bits of it. Build one from that integer
/// ([`Color::new`], or `From<u32>`), from its parts ([`Color::from_rgb`]),
/// from hex text ([`Color::from_hex`]),
/// or take one of the constants.
///
/// # Examples
///
/// ```
/// use rda_model::color::Color;
///
/// assert_eq!(Color::new(0x5865F2), Color::BLURPLE);
/// assert_eq!(Color::from_rgb(88, 101, 242), Color::BLURPLE);
/// assert_eq!(Color::BLURPLE.red(), 88);
/// assert_eq!(Color::BLURPLE.to_string(), "#5865F2");
/// ```
// discord: developers/components/reference.mdx, "Container": accent_color
// is RGB from 0x000000 to 0xFFFFFF; developers/resources/message.mdx,
// "Embed Object": color is an integer color code.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Color(u32);

// The brand colors, as discord.js (`Colors`) and discord.py (`Colour`)
// list them.
impl Color {
    /// Black, `0x000000`.
    pub const BLACK: Self = Self(0x00_0000);
    /// Discord's blurple, `0x5865F2`.
    pub const BLURPLE: Self = Self(0x58_65F2);
    /// Discord's fuchsia, `0xEB459E`.
    pub const FUCHSIA: Self = Self(0xEB_459E);
    /// Discord's green, `0x57F287`.
    pub const GREEN: Self = Self(0x57_F287);
    /// Discord's red, `0xED4245`.
    pub const RED: Self = Self(0xED_4245);
    /// White, `0xFFFFFF`.
    pub const WHITE: Self = Self(0xFF_FFFF);
    /// Discord's yellow, `0xFEE75C`.
    pub const YELLOW: Self = Self(0xFE_E75C);

    /// The color `0xRRGGBB`. Bits above the lowest 24 are dropped.
    pub const fn new(rgb: u32) -> Self {
        Self(rgb & 0xFF_FFFF)
    }

    /// The color with the red, green and blue parts `red`, `green` and
    /// `blue`.
    pub const fn from_rgb(red: u8, green: u8, blue: u8) -> Self {
        Self(((red as u32) << 16) | ((green as u32) << 8) | blue as u32)
    }

    /// The color written as six hexadecimal digits, `RRGGBB`, with or
    /// without a leading `#`, as design tools and CSS show it. Upper and
    /// lower case digits both work. Returns `None` for anything else, such
    /// as the three-digit CSS shorthand (`#FFF`), an alpha part
    /// (`#RRGGBBAA`) or surrounding spaces.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::color::Color;
    ///
    /// assert_eq!(Color::from_hex("#5865F2"), Some(Color::BLURPLE));
    /// assert_eq!(Color::from_hex("5865f2"), Some(Color::BLURPLE));
    /// assert_eq!(Color::from_hex("#FFF"), None);
    /// assert_eq!(Color::from_hex("blurple"), None);
    /// ```
    pub fn from_hex(text: &str) -> Option<Self> {
        let digits = text.strip_prefix('#').unwrap_or(text);
        // `from_str_radix` takes a leading sign, so check the digits first.
        if digits.len() != 6 || !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        u32::from_str_radix(digits, 16).ok().map(Self)
    }

    /// The color as the integer Discord uses, `0xRRGGBB`.
    pub const fn get(self) -> u32 {
        self.0
    }

    /// The red part.
    pub const fn red(self) -> u8 {
        (self.0 >> 16) as u8
    }

    /// The green part.
    pub const fn green(self) -> u8 {
        (self.0 >> 8) as u8
    }

    /// The blue part.
    pub const fn blue(self) -> u8 {
        self.0 as u8
    }
}

impl From<u32> for Color {
    /// The color `0xRRGGBB`; see [`Color::new`].
    fn from(rgb: u32) -> Self {
        Self::new(rgb)
    }
}

impl From<Color> for u32 {
    fn from(color: Color) -> Self {
        color.0
    }
}

impl From<Color> for i64 {
    fn from(color: Color) -> Self {
        i64::from(color.0)
    }
}

impl fmt::Display for Color {
    /// Writes the color as `#RRGGBB`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{:06X}", self.0)
    }
}

impl serde_core::Serialize for Color {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u32(self.0)
    }
}

impl<'de> serde_core::Deserialize<'de> for Color {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        u32::deserialize(deserializer).map(Self::new)
    }
}

#[cfg(test)]
mod tests {
    use super::Color;

    #[test]
    fn parts_and_integer_agree() {
        let color = Color::from_rgb(0x12, 0x34, 0x56);
        assert_eq!(color.get(), 0x12_3456);
        assert_eq!(
            (color.red(), color.green(), color.blue()),
            (0x12, 0x34, 0x56)
        );
        assert_eq!(Color::new(0xFF12_3456), color, "high bits are dropped");
        assert_eq!(color.to_string(), "#123456");
    }

    #[test]
    fn hex_text_parses_only_six_digits() {
        assert_eq!(Color::from_hex("#123456"), Some(Color::new(0x12_3456)));
        assert_eq!(Color::from_hex("abcdef"), Some(Color::new(0xAB_CDEF)));
        assert_eq!(
            Color::from_hex(&Color::FUCHSIA.to_string()),
            Some(Color::FUCHSIA),
            "the Display form parses back"
        );
        for bad in [
            "", "#", "#12345", "#1234567", "+12345", "#+12345", "0x1234", " 123456", "##123456",
            "#12345g",
        ] {
            assert_eq!(Color::from_hex(bad), None, "{bad:?}");
        }
    }
}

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

    // The named shades that discord.py (`Colour`), serenity (`Colour`)
    // and discord.js (`Colors`) share, plus a few greys. Names follow
    // discord.py and serenity where the libraries differ (discord.js
    // calls 0x979C9F `DarkGrey`), except the classic green and red,
    // which are named after their shades so `GREEN` and `RED` stay the
    // brand colors.

    /// Teal, `0x1ABC9C`.
    pub const TEAL: Self = Self(0x1A_BC9C);
    /// Dark teal, `0x11806A`.
    pub const DARK_TEAL: Self = Self(0x11_806A);
    /// Emerald, the green of the classic palette (discord.py's `Colour.green`; [`GREEN`](Self::GREEN) is the brand green), `0x2ECC71`.
    pub const EMERALD: Self = Self(0x2E_CC71);
    /// Dark green, `0x1F8B4C`.
    pub const DARK_GREEN: Self = Self(0x1F_8B4C);
    /// Blue, `0x3498DB`.
    pub const BLUE: Self = Self(0x34_98DB);
    /// Dark blue, `0x206694`.
    pub const DARK_BLUE: Self = Self(0x20_6694);
    /// Purple, `0x9B59B6`.
    pub const PURPLE: Self = Self(0x9B_59B6);
    /// Dark purple, `0x71368A`.
    pub const DARK_PURPLE: Self = Self(0x71_368A);
    /// Magenta, `0xE91E63`.
    pub const MAGENTA: Self = Self(0xE9_1E63);
    /// Dark magenta, `0xAD1457`.
    pub const DARK_MAGENTA: Self = Self(0xAD_1457);
    /// Gold, `0xF1C40F`.
    pub const GOLD: Self = Self(0xF1_C40F);
    /// Dark gold, `0xC27C0E`.
    pub const DARK_GOLD: Self = Self(0xC2_7C0E);
    /// Orange, `0xE67E22`.
    pub const ORANGE: Self = Self(0xE6_7E22);
    /// Dark orange, `0xA84300`.
    pub const DARK_ORANGE: Self = Self(0xA8_4300);
    /// Alizarin, the red of the classic palette (discord.py's `Colour.red`; [`RED`](Self::RED) is the brand red), `0xE74C3C`.
    pub const ALIZARIN: Self = Self(0xE7_4C3C);
    /// Dark red, `0x992D22`.
    pub const DARK_RED: Self = Self(0x99_2D22);
    /// Lighter grey, `0x95A5A6`.
    pub const LIGHTER_GREY: Self = Self(0x95_A5A6);
    /// Light grey, `0x979C9F`.
    pub const LIGHT_GREY: Self = Self(0x97_9C9F);
    /// Dark grey, `0x607D8B`.
    pub const DARK_GREY: Self = Self(0x60_7D8B);
    /// Darker grey, `0x546E7A`.
    pub const DARKER_GREY: Self = Self(0x54_6E7A);
    /// Greyple, Discord's grey-purple, `0x99AAB5`.
    pub const GREYPLE: Self = Self(0x99_AAB5);
    /// The original blurple (discord.py's `og_blurple`; [`BLURPLE`](Self::BLURPLE) is the current one), `0x7289DA`.
    pub const OLD_BLURPLE: Self = Self(0x72_89DA);
    /// Not quite black, a near-black grey (discord.js's `NotQuiteBlack`), `0x23272A`.
    pub const NOT_QUITE_BLACK: Self = Self(0x23_272A);
    /// Dark but not black, a dark grey (discord.js's `DarkButNotBlack`), `0x2C2F33`.
    pub const DARK_BUT_NOT_BLACK: Self = Self(0x2C_2F33);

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

    /// The color a user typed: hexadecimal with `#`, `0x` or neither in
    /// front, of six digits or the three of the CSS shorthand (`#F80` is
    /// `#FF8800`), or the name of one of the constants, in any case and with
    /// spaces, `-` or `_` between its words (`dark blue`). `None` for
    /// anything else.
    ///
    /// This is what a `Color` option of a command reads. For a color from a
    /// file or a website, [`from_hex`](Self::from_hex) is stricter.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::color::Color;
    ///
    /// assert_eq!(Color::parse("#5865f2"), Some(Color::BLURPLE));
    /// assert_eq!(Color::parse("0x5865F2"), Some(Color::BLURPLE));
    /// assert_eq!(Color::parse("#fff"), Some(Color::WHITE));
    /// assert_eq!(Color::parse("Dark blue"), Some(Color::DARK_BLUE));
    /// assert_eq!(Color::parse("sky"), None);
    /// ```
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let digits = text
            .strip_prefix('#')
            .or_else(|| text.strip_prefix("0x"))
            .or_else(|| text.strip_prefix("0X"))
            .unwrap_or(text);
        if digits.len() == 3 && digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            let short = u32::from_str_radix(digits, 16).ok()?;
            let (red, green, blue) = (short >> 8, short >> 4 & 0xF, short & 0xF);
            return Some(Self(red * 0x11_0000 + green * 0x1100 + blue * 0x11));
        }
        if !digits.starts_with('#')
            && let Some(color) = Self::from_hex(digits)
        {
            return Some(color);
        }
        let words = |name: &str| -> String {
            let kept = name.chars().filter(|c| !matches!(c, ' ' | '-' | '_'));
            kept.map(|c| c.to_ascii_lowercase()).collect()
        };
        let typed = words(text);
        let named = NAMES.iter().find(|(name, _)| words(name) == typed);
        named.map(|(_, color)| *color)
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

/// The names [`Color::parse`] reads.
const NAMES: &[(&str, Color)] = &[
    ("black", Color::BLACK),
    ("blurple", Color::BLURPLE),
    ("fuchsia", Color::FUCHSIA),
    ("green", Color::GREEN),
    ("red", Color::RED),
    ("white", Color::WHITE),
    ("yellow", Color::YELLOW),
    ("teal", Color::TEAL),
    ("dark teal", Color::DARK_TEAL),
    ("emerald", Color::EMERALD),
    ("dark green", Color::DARK_GREEN),
    ("blue", Color::BLUE),
    ("dark blue", Color::DARK_BLUE),
    ("purple", Color::PURPLE),
    ("dark purple", Color::DARK_PURPLE),
    ("magenta", Color::MAGENTA),
    ("dark magenta", Color::DARK_MAGENTA),
    ("gold", Color::GOLD),
    ("dark gold", Color::DARK_GOLD),
    ("orange", Color::ORANGE),
    ("dark orange", Color::DARK_ORANGE),
    ("alizarin", Color::ALIZARIN),
    ("dark red", Color::DARK_RED),
    ("lighter grey", Color::LIGHTER_GREY),
    ("light grey", Color::LIGHT_GREY),
    ("dark grey", Color::DARK_GREY),
    ("darker grey", Color::DARKER_GREY),
    ("greyple", Color::GREYPLE),
    ("old blurple", Color::OLD_BLURPLE),
    ("not quite black", Color::NOT_QUITE_BLACK),
    ("dark but not black", Color::DARK_BUT_NOT_BLACK),
];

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

/// The color Discord sent as a number; `None` for one that is no 24-bit color.
fn from_number(number: i64) -> Option<Color> {
    u32::try_from(number)
        .ok()
        .filter(|rgb| *rgb <= 0xFF_FFFF)
        .map(Color::new)
}

/// Typed reading of the number fields several types share: `accent_color`
/// (`a`) and the `color` of a role (`r`).
macro_rules! accessors {
    ($($kind:ident $($module:ident::$type:ident),+;)+) => {
        $($(accessors!(@$kind $module::$type);)+)+
    };
    (@a $module:ident::$type:ident) => {
        impl crate::$module::$type {
            /// The [`accent_color`](Self::accent_color) as a
            /// [`Color`](crate::color::Color); `None` when none is set.
            pub fn accent_color_value(&self) -> Option<Color> {
                self.accent_color.and_then(from_number)
            }
        }
    };
    (@r $module:ident::$type:ident) => {
        impl crate::$module::$type {
            /// The role's (primary) [`color`](Self::color) as a
            /// [`Color`](crate::color::Color); `None` when the role has none,
            /// which Discord sends as 0: names then keep the default color
            /// of the client.
            // discord: developers/topics/permissions.mdx, "Role Object": a
            // color of 0 is a role without one, which does not count
            // towards the color shown in the user list.
            pub fn color_value(&self) -> Option<Color> {
                from_number(self.color).filter(|color| *color != Color::BLACK)
            }
        }
    };
}

accessors! {
    a component::ContainerComponent, user::User, user::UserPii, gateway::UserWithMember;
    r guild::GuildRole, guild::GuildTemplateRole, invite::InviteGuildRole;
}

/// The colors of a list of hex texts, without those that are none.
fn from_texts(texts: &[crate::str::Str]) -> Vec<Color> {
    texts
        .iter()
        .filter_map(|text| Color::from_hex(text))
        .collect()
}

impl crate::message::MessageEmbed {
    /// The [`color`](Self::color) of the embed's stripe as a
    /// [`Color`](crate::color::Color); `None` when the embed has none.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::color::Color;
    /// use rda_model::message::MessageEmbed;
    ///
    /// let embed: MessageEmbed = serde_json::from_str(r#"{"type": "rich", "color": 5793266}"#)?;
    /// assert_eq!(embed.color_value(), Some(Color::BLURPLE));
    /// # Ok::<(), serde_json::Error>(())
    /// ```
    pub fn color_value(&self) -> Option<Color> {
        self.color.and_then(from_number)
    }
}

// discord: developers/resources/message.mdx, "Reaction Structure": "HEX colors
// used for super reaction".
impl crate::message::MessageReaction {
    /// The [`burst_colors`](Self::burst_colors) of super reactions as
    /// [`Color`](crate::color::Color)s; empty when there are none. Text that
    /// is no hex color is left out.
    pub fn burst_color_values(&self) -> Vec<Color> {
        from_texts(&self.burst_colors)
    }
}

impl crate::gateway::MessageReactionAdd {
    /// The [`burst_colors`](Self::burst_colors) of a super reaction as
    /// [`Color`](crate::color::Color)s; empty for an ordinary reaction. Text
    /// that is no hex color is left out.
    pub fn burst_color_values(&self) -> Vec<Color> {
        from_texts(self.burst_colors.as_deref().unwrap_or_default())
    }
}

// discord: developers/resources/message.mdx, "Shared Client Theme Object":
// "The hexadecimal-encoded colors of the theme (max of 5)".
impl crate::message::CustomClientTheme {
    /// The [`colors`](Self::colors) of the theme as
    /// [`Color`](crate::color::Color)s, up to five. Text that is no hex color
    /// is left out.
    pub fn color_values(&self) -> Vec<Color> {
        from_texts(&self.colors)
    }
}

#[cfg(test)]
mod tests {
    use super::Color;

    fn read<T: crate::json::DeserializeOwned>(json: &str) -> T {
        serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}: {json}"))
    }

    #[test]
    fn number_fields_read_as_colors() {
        use crate::message::MessageEmbed;
        use crate::user::User;

        let color = |json| read::<MessageEmbed>(json).color_value();
        assert_eq!(color(r#"{"type": "rich"}"#), None);
        // An embed may be black; a role of color 0 has none.
        assert_eq!(color(r#"{"type": "rich", "color": 0}"#), Some(Color::BLACK));
        assert_eq!(color(r#"{"type": "rich", "color": 16777216}"#), None);
        assert_eq!(color(r#"{"type": "rich", "color": -1}"#), None);
        let user: User =
            read(r#"{"id": "1", "username": "a", "discriminator": "0", "accent_color": 5793266}"#);
        assert_eq!(user.accent_color_value(), Some(Color::BLURPLE));

        let mut role: crate::guild::GuildRole = read(
            r#"{"id": "1", "name": "a", "color": 0,
                "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null}}"#,
        );
        assert_eq!(role.color_value(), None);
        role.color = 0x58_65F2;
        assert_eq!(role.color_value(), Some(Color::BLURPLE));
    }

    #[test]
    fn hex_texts_read_as_colors() {
        let mut reaction: crate::gateway::MessageReactionAdd = read(
            r##"{"user_id": "1", "channel_id": "2", "message_id": "3", "burst": true, "type": 1,
                "emoji": {"id": null, "name": "a"}, "burst_colors": ["#5865F2", "odd"]}"##,
        );
        assert_eq!(reaction.burst_color_values(), [Color::BLURPLE]);
        reaction.burst_colors = None;
        assert!(reaction.burst_color_values().is_empty());
        let theme: crate::message::CustomClientTheme =
            read(r#"{"colors": ["5865F2"], "gradient_angle": 0, "base_mix": 1, "base_theme": 1}"#);
        assert_eq!(theme.color_values(), [Color::BLURPLE]);
    }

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

    #[test]
    fn typed_colors_parse() {
        for (text, color) in [
            ("#123456", 0x12_3456),
            (" 0X123456 ", 0x12_3456),
            ("abcdef", 0xAB_CDEF),
            ("#1aF", 0x11_AAFF),
            ("000", 0),
            ("DARK_GREY", Color::DARK_GREY.get()),
            ("dark-but-not-black", Color::DARK_BUT_NOT_BLACK.get()),
        ] {
            assert_eq!(Color::parse(text), Some(Color::new(color)), "{text:?}");
        }
        for bad in [
            "",
            "#",
            "##123456",
            "0x#123456",
            "#1234",
            "+12",
            "+12345",
            "ünf",
            "#red x",
        ] {
            assert_eq!(Color::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn palette_values_match_their_hex() {
        assert_eq!(Color::TEAL.to_string(), "#1ABC9C");
        assert_eq!(Color::DARK_MAGENTA, Color::from_rgb(173, 20, 87));
        assert_eq!(Color::LIGHT_GREY.get(), 0x97_9C9F);
        assert_eq!(Color::DARKER_GREY.to_string(), "#546E7A");
        assert_ne!(Color::EMERALD, Color::GREEN);
        assert_ne!(Color::ALIZARIN, Color::RED);
    }
}

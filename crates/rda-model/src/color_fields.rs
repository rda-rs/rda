//! Typed reading of the fields that hold colors as numbers or hex text, for
//! the types of every area.

use crate::color::Color;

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
    use crate::color::Color;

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
}

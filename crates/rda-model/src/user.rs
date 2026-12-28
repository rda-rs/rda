//! Users: users, their profiles and connected accounts, and locales.
//!
//! The types here are generated from Discord's OpenAPI schema.

pub use crate::generated::user::*;

use std::borrow::Cow;

use crate::cdn::{CdnUrl, default_avatar_index};
use crate::format::{Mention, Mentionable};
use crate::id::UserId;

crate::flags::all_user_flags!(User, UserPii);

/// Sorted by the language tag, like the keys of the translations Discord
/// sends.
impl Ord for Locale {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.value().cmp(other.value())
    }
}

impl PartialOrd for Locale {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Reads the tag, such as `de`; one RDA does not know is kept in
/// [`Unknown`](Locale::Unknown).
impl From<&str> for Locale {
    fn from(tag: &str) -> Self {
        Self::from_value(tag)
    }
}

/// Reads the tag, as from a `&str`.
impl From<String> for Locale {
    fn from(tag: String) -> Self {
        Self::from_value(&tag)
    }
}

/// A copy.
impl From<&Locale> for Locale {
    fn from(locale: &Locale) -> Self {
        locale.clone()
    }
}

impl Locale {
    /// Whether the locale is in the list of languages Discord documents for
    /// its apps. Commands can be translated into these, and a user's language
    /// is one of them.
    ///
    /// `false` for a tag RDA does not know, and for one that Discord knows
    /// but does not offer as a language, such as Arabic.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::user::Locale;
    ///
    /// assert!(Locale::from("de").is_supported());
    /// assert!(!Locale::from("german").is_supported());
    /// ```
    // discord: developers/reference.mdx, "Locales".
    pub const fn is_supported(&self) -> bool {
        !matches!(self, Self::Ar | Self::He | Self::Unknown(_))
    }

    /// The language's name in English, such as "German", for a log, a list or
    /// a menu; `None` for a locale this version of RDA does not know, whose tag
    /// [`value`](Self::value) has.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::user::Locale;
    ///
    /// assert_eq!(Locale::De.language_name(), Some("German"));
    /// assert_eq!(Locale::from_value("xx").language_name(), None);
    /// ```
    // discord: developers/reference.mdx, "Locales" (names as in the table).
    pub const fn language_name(&self) -> Option<&'static str> {
        Some(match self {
            Self::Ar => "Arabic",
            Self::Id => "Indonesian",
            Self::Da => "Danish",
            Self::De => "German",
            Self::EnGb => "English, UK",
            Self::EnUs => "English, US",
            Self::EsEs => "Spanish",
            Self::Es419 => "Spanish, LATAM",
            Self::Fr => "French",
            Self::Hr => "Croatian",
            Self::It => "Italian",
            Self::Lt => "Lithuanian",
            Self::Hu => "Hungarian",
            Self::Nl => "Dutch",
            Self::No => "Norwegian",
            Self::Pl => "Polish",
            Self::PtBr => "Portuguese, Brazilian",
            Self::Ro => "Romanian, Romania",
            Self::Fi => "Finnish",
            Self::SvSe => "Swedish",
            Self::Vi => "Vietnamese",
            Self::Tr => "Turkish",
            Self::Cs => "Czech",
            Self::El => "Greek",
            Self::Bg => "Bulgarian",
            Self::Ru => "Russian",
            Self::Uk => "Ukrainian",
            Self::He => "Hebrew",
            Self::Hi => "Hindi",
            Self::Th => "Thai",
            Self::ZhCn => "Chinese, China",
            Self::Ja => "Japanese",
            Self::ZhTw => "Chinese, Taiwan",
            Self::Ko => "Korean",
            Self::Unknown(_) => return None,
        })
    }
}

/// What a server may have at its boost level.
///
/// These are the limits of the level alone. Discord gives some servers more
/// through features of their own, so treat a full server as a reason to warn,
/// not to refuse. A level this version does not know counts as level 3.
///
/// # Examples
///
/// ```
/// use rda_model::guild::Guild;
///
/// fn free_emoji_slots(guild: &Guild) -> usize {
///     let used = guild.emojis.iter().filter(|emoji| !emoji.animated).count();
///     guild.premium_tier.max_emojis().saturating_sub(used)
/// }
/// ```
// discord: support.discord.com, "Discord Account Caps, Server Caps, and More"
// and "Server Boosting" (emojis, stickers, upload size);
// developers/resources/channel.mdx, "Modify Channel" (bitrate);
// developers/reference.mdx, "Uploading Files" (20 MiB by default).
impl PremiumGuildTier {
    /// The value for this level out of those of level 0 to 3.
    const fn pick<T: Copy>(self, levels: [T; 4]) -> T {
        match self {
            Self::None => levels[0],
            Self::Tier1 => levels[1],
            Self::Tier2 => levels[2],
            _ => levels[3],
        }
    }

    /// How many custom emojis the server can have. Static and animated ones
    /// are counted apart: this many of each.
    pub const fn max_emojis(self) -> usize {
        self.pick([50, 100, 150, 250])
    }

    /// How many custom stickers the server can have.
    pub const fn max_stickers(self) -> usize {
        self.pick([5, 15, 30, 60])
    }

    /// The highest bitrate of a voice channel, in bits per second. A stage
    /// channel has at most 64 000 at every level.
    /// [`Guild::max_bitrate`](crate::guild::Guild::max_bitrate) also looks at
    /// the server's features.
    pub const fn max_bitrate(self) -> u32 {
        self.pick([96_000, 128_000, 256_000, 384_000])
    }

    /// The largest file everybody can upload in the server, in bytes. A
    /// request of a bot has at most 25 MiB in all, whatever this says.
    pub const fn max_upload_bytes(self) -> usize {
        const MIB: usize = 1024 * 1024;
        self.pick([20 * MIB, 20 * MIB, 50 * MIB, 100 * MIB])
    }
}

impl User {
    /// Whether the user is a bot (an application's bot user). Discord
    /// leaves the `bot` flag out for people, so `false` also stands for
    /// "not sent".
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::user::User;
    ///
    /// let user: User = serde_json::from_str(
    ///     r#"{"id": "80351110224678912", "username": "nelly", "discriminator": "0",
    ///         "global_name": null, "avatar": null, "bot": true}"#,
    /// )
    /// .unwrap();
    /// assert!(user.is_bot());
    /// ```
    // discord: developers/resources/user.mdx, "User Structure" (`bot?`).
    pub fn is_bot(&self) -> bool {
        self.bot == Some(true)
    }

    /// The name Discord shows for the user outside a server: their
    /// display name (`global_name`) if they set one, otherwise their
    /// username. In a server, a member's nickname comes first (the
    /// members of `rda` have a `display_name` that takes it into account).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::user::User;
    ///
    /// let user: User = serde_json::from_str(
    ///     r#"{"id": "80351110224678912", "username": "nelly", "discriminator": "0",
    ///         "global_name": "Nelly", "avatar": null}"#,
    /// )
    /// .unwrap();
    /// assert_eq!(user.display_name(), "Nelly");
    /// ```
    // discord: developers/resources/user.mdx, "User Structure"
    // (`global_name`: the user's display name, if it is set).
    pub fn display_name(&self) -> &str {
        self.global_name.as_deref().unwrap_or(&self.username)
    }

    /// The name that tells the user from every other: the username, and for
    /// those who still have a discriminator, such as bots, the username with it
    /// (`rda#1234`). For logs and lists of bans, where a display name could be
    /// anyone.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::user::User;
    ///
    /// let read = |json: &str| serde_json::from_str::<User>(json).unwrap();
    /// let user = read(r#"{"id": "7", "username": "nelly", "discriminator": "0"}"#);
    /// assert_eq!(user.tag(), "nelly");
    /// let bot = read(r#"{"id": "8", "username": "rda", "discriminator": "0042", "bot": true}"#);
    /// assert_eq!(bot.tag(), "rda#0042");
    /// ```
    // discord: developers/change-log.mdx, "Unique usernames on Discord": a
    // discriminator of "0" means that the user has a unique username. "0000"
    // is no real one either: developers/resources/guild.mdx has it for the
    // members of a widget, and discord.js leaves it out as well.
    pub fn tag(&self) -> Cow<'_, str> {
        match self.discriminator.as_str() {
            "" | "0" | "0000" => Cow::Borrowed(&self.username),
            discriminator => Cow::Owned(format!("{}#{discriminator}", self.username)),
        }
    }

    /// The URL of the user's avatar, or `None` if they have not set one (see
    /// [`display_avatar_url`](Self::display_avatar_url) for a URL that always
    /// exists).
    ///
    /// The returned [`CdnUrl`] still takes a size and a format; format it for
    /// the URL text.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::cdn::ImageFormat;
    /// use rda_model::user::User;
    ///
    /// fn avatar(user: &User) -> String {
    ///     user.display_avatar_url()
    ///         .size(256)
    ///         .format(ImageFormat::Png)
    ///         .to_string()
    /// }
    /// ```
    pub fn avatar_url(&self) -> Option<CdnUrl> {
        let hash = self.avatar.as_ref()?;
        Some(CdnUrl::user_avatar(self.id, hash))
    }

    /// The URL of the default avatar Discord shows when the user has no avatar,
    /// chosen by the user's ID (or, on the legacy username system, by their
    /// discriminator).
    pub fn default_avatar_url(&self) -> CdnUrl {
        CdnUrl::default_user_avatar(default_avatar_index(self.id, &self.discriminator))
    }

    /// The URL of the avatar Discord displays for the user: their avatar if
    /// set, otherwise their default avatar.
    pub fn display_avatar_url(&self) -> CdnUrl {
        self.avatar_url()
            .unwrap_or_else(|| self.default_avatar_url())
    }

    /// The URL of the user's profile banner, or `None` if they have none.
    ///
    /// Discord sends the banner only when fetching a user directly, so `None`
    /// may also mean it is unknown.
    pub fn banner_url(&self) -> Option<CdnUrl> {
        let hash = self.banner.as_ref()?;
        Some(CdnUrl::user_banner(self.id, hash))
    }

    /// The URL of the user's avatar decoration, or `None` if they have none.
    pub fn avatar_decoration_url(&self) -> Option<CdnUrl> {
        let decoration = self.avatar_decoration_data.as_ref()?;
        Some(CdnUrl::avatar_decoration(&decoration.asset))
    }
}

impl UserPrimaryGuild {
    /// The URL of the guild tag badge the user displays, or `None` if the
    /// badge or its guild is missing.
    pub fn badge_url(&self) -> Option<CdnUrl> {
        let guild = self.identity_guild_id?;
        let hash = self.badge.as_ref()?;
        Some(CdnUrl::guild_tag_badge(guild, hash))
    }
}

impl User {
    /// The user's mention, `<@id>`: the same as
    /// [`UserId::mention`](crate::id::UserId::mention) on [`id`](Self::id).
    ///
    /// A mention in a message's text pings no one by default: messages sent
    /// by RDA allow no mentions unless their `mentions` setting says
    /// otherwise.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::user::User;
    ///
    /// fn greeting(user: &User) -> String {
    ///     format!("Welcome, {}!", user.mention())
    /// }
    /// # let _ = greeting;
    /// ```
    pub fn mention(&self) -> Mention {
        self.id.mention()
    }
}

impl From<&User> for UserId {
    /// The user's ID, so a user can stand where an ID is asked for.
    fn from(user: &User) -> Self {
        user.id
    }
}

impl Mentionable for User {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}

impl From<UserPii> for User {
    /// The user without the settings only they can read: their language,
    /// whether they use two-factor authentication, and their Nitro
    /// subscription.
    fn from(user: UserPii) -> Self {
        Self {
            accent_color: user.accent_color,
            avatar: user.avatar,
            avatar_decoration_data: user.avatar_decoration_data,
            banner: user.banner,
            bot: user.bot,
            collectibles: user.collectibles,
            discriminator: user.discriminator,
            flags: user.flags,
            global_name: user.global_name,
            id: user.id,
            primary_guild: user.primary_guild,
            public_flags: user.public_flags,
            system: user.system,
            username: user.username,
            email: user.email,
            verified: user.verified,
            extra: user.extra,
        }
    }
}

impl UserPii {
    /// Whether the user is a bot; see [`User::is_bot`].
    pub fn is_bot(&self) -> bool {
        self.bot == Some(true)
    }

    /// The name Discord shows for the user: their display name if they set
    /// one, otherwise their username.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_model::user::UserPii;
    ///
    /// let me: UserPii = serde_json::from_str(
    ///     r#"{"id": "80351110224678912", "username": "nelly", "discriminator": "0",
    ///         "global_name": "Nelly", "avatar": null, "flags": 0, "mfa_enabled": true,
    ///         "locale": "en-US", "public_flags": 0}"#,
    /// )
    /// .unwrap();
    /// assert_eq!(me.display_name(), "Nelly");
    /// ```
    pub fn display_name(&self) -> &str {
        self.global_name.as_deref().unwrap_or(&self.username)
    }

    /// The URL of the user's avatar, or `None` if they have not set one; see
    /// [`User::avatar_url`].
    pub fn avatar_url(&self) -> Option<CdnUrl> {
        let hash = self.avatar.as_ref()?;
        Some(CdnUrl::user_avatar(self.id, hash))
    }

    /// The URL of the avatar Discord displays for the user: their avatar if
    /// set, otherwise their default avatar.
    pub fn display_avatar_url(&self) -> CdnUrl {
        self.avatar_url().unwrap_or_else(|| {
            CdnUrl::default_user_avatar(default_avatar_index(self.id, &self.discriminator))
        })
    }

    /// The URL of the user's profile banner, or `None` if they have none.
    pub fn banner_url(&self) -> Option<CdnUrl> {
        let hash = self.banner.as_ref()?;
        Some(CdnUrl::user_banner(self.id, hash))
    }

    /// The user's mention, `<@id>`; see [`User::mention`].
    pub fn mention(&self) -> Mention {
        self.id.mention()
    }
}

impl From<&UserPii> for UserId {
    /// The user's ID, so a user can stand where an ID is asked for.
    fn from(user: &UserPii) -> Self {
        user.id
    }
}

impl Mentionable for UserPii {
    fn to_mention(&self) -> Mention {
        self.mention()
    }
}

#[cfg(test)]
mod tests {
    use super::{Locale, PremiumGuildTier, User};

    #[test]
    fn a_locale_reads_from_text_and_knows_whether_discord_takes_it() {
        let german = Locale::from("de");
        assert_eq!(german, Locale::De);
        assert_eq!(Locale::from(&german), Locale::from("de".to_owned()));
        assert_eq!(Locale::from("pt-BR").to_string(), "pt-BR");
        assert!(german.is_supported());
        // In the API description, but not in Discord's list of locales.
        assert!(!Locale::Ar.is_supported());
        assert!(!Locale::He.is_supported());
        // Discord's tags are exact.
        let short = Locale::from("en");
        assert_eq!(short.value(), "en");
        assert!(!short.is_supported());
    }

    #[test]
    fn a_boost_level_never_has_less_than_the_one_before() {
        let levels = [0, 1, 2, 3, 9].map(PremiumGuildTier::from_value);
        for pair in levels.windows(2) {
            assert!(pair[0].max_emojis() <= pair[1].max_emojis());
            assert!(pair[0].max_stickers() <= pair[1].max_stickers());
            assert!(pair[0].max_bitrate() <= pair[1].max_bitrate());
            assert!(pair[0].max_upload_bytes() <= pair[1].max_upload_bytes());
        }
        assert_eq!(PremiumGuildTier::Tier2.max_emojis(), 150);
    }

    #[test]
    fn text_that_is_not_utf8_is_an_error() {
        let valid = "{\"id\": \"80351110224678912\", \"username\": \"\u{fc}ber\"}".as_bytes();
        let user = crate::json::decode::<User>(&mut valid.to_vec(), "User").unwrap();
        assert_eq!(user.username, "\u{fc}ber");
        // The first byte of the two that make up the letter is gone.
        let mut cut = valid.to_vec();
        cut.remove(valid.iter().position(|byte| !byte.is_ascii()).unwrap());
        let error = crate::json::decode::<User>(&mut cut, "User").unwrap_err();
        assert_eq!(error.target(), "User");
        #[cfg(not(any(feature = "json-simd", feature = "json-sonic")))]
        assert!(error.to_string().contains("not valid UTF-8"), "{error}");
    }

    #[cfg(not(any(
        feature = "json-simd",
        feature = "json-sonic",
        feature = "retain-unknown"
    )))]
    #[test]
    fn a_skipped_value_need_not_be_utf8() {
        let mut json = b"{\"id\": \"7\", \"username\": \"a\", \"not a field\": \"\xFF\"}".to_vec();
        let user = crate::json::decode::<User>(&mut json, "User").unwrap();
        assert_eq!(user.id.get(), 7);
    }

    #[cfg(not(any(feature = "json-simd", feature = "json-sonic")))]
    proptest::proptest! {
        /// `serde_json::from_slice` checks the encoding string by string.
        #[test]
        fn accepts_and_refuses_what_a_check_of_every_string_does(
            changes in proptest::collection::vec(
                (
                    0_usize..1000,
                    proptest::prop_oneof![
                        proptest::prelude::any::<u8>(),
                        0x80..=0xFF_u8,
                        proptest::prelude::Just(b'\\'),
                    ],
                ),
                0..4,
            ),
        ) {
            use crate::de::{Decode, In};
            use crate::decode::Context;

            let mut json = "{\"id\": \"80351110224678912\", \"username\": \"\u{fc}ber\\n\", \
                 \"global_name\": null, \"flags\": 64, \
                 \"new\": [\"\u{e9}\\ud83d\\ude00\", {\"\u{e8}\\\\\": 1.5}]}"
                .as_bytes()
                .to_vec();
            for (at, byte) in changes {
                let at = at % json.len();
                json[at] = byte;
            }
            let mut by_string = serde_json::Deserializer::from_slice(&json);
            let mut cx = Context::new(false);
            let expected = User::decode(&mut by_string, &mut cx)
                .and_then(|user| by_string.end().map(|()| user));
            let mut cx = Context::new(false);
            let found = crate::json::parse_seed(&json, "User", In::<User>::new(&mut cx));
            match (found, expected) {
                (Ok(found), Ok(expected)) => proptest::prop_assert_eq!(found, expected),
                (Err(_), Err(_)) => {}
                (found, expected) => {
                    proptest::prop_assert!(false, "{:?} instead of {:?}", found, expected);
                }
            }
        }
    }
}

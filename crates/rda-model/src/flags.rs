//! The named bits of the `flags` fields: [`ChannelFlags`], [`MemberFlags`],
//! [`UserFlags`] and others.
//!
//! A check names the flag:
//!
//! ```
//! use rda_model::flags::MemberFlags;
//! use rda_model::guild::GuildMember;
//!
//! fn came_back(member: &GuildMember) -> bool {
//!     member.flags.contains(MemberFlags::DID_REJOIN)
//! }
//! ```
//!
//! Bits this version of RDA has no name for are kept, so a set can be sent
//! back without losing them.
//!
//! Message flags are `rda_model::message::MessageFlags` and SKU flags
//! `rda_model::monetization::SkuFlags`.

/// Defines a flag set with the conversions of the wire's plain numbers.
macro_rules! flag_set {
    ($(#[$meta:meta])* $name:ident { $($body:tt)* }) => {
        bitflags::bitflags! {
            $(#[$meta])*
            #[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
            pub struct $name: u64 {
                $($body)*
            }
        }

        impl From<i64> for $name {
            /// The set a `flags` field holds; unknown bits are kept.
            fn from(bits: i64) -> Self {
                Self::from_bits_retain(bits.cast_unsigned())
            }
        }

        impl From<$name> for i64 {
            /// The number Discord's API uses for the set.
            fn from(flags: $name) -> Self {
                flags.bits().cast_signed()
            }
        }

        impl serde_core::Serialize for $name {
            fn serialize<S: serde_core::Serializer>(
                &self,
                serializer: S,
            ) -> Result<S::Ok, S::Error> {
                serializer.serialize_i64((*self).into())
            }
        }

        impl<'de> serde_core::Deserialize<'de> for $name {
            fn deserialize<D: serde_core::Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Self, D::Error> {
                crate::de::int(deserializer).map(Self::from)
            }
        }

        // Parsed by its `Deserialize` impl inside generated types.
        crate::de::plain!($name);
    };
}

flag_set! {
    /// The flags of a channel or thread.
    // discord: discord-api-docs developers/resources/channel.mdx, "Channel Flags".
    ChannelFlags {
        /// The thread is pinned to the top of its forum or media channel.
        const PINNED = 1 << 1;
        /// A new post in this forum or media channel needs a tag.
        const REQUIRE_TAG = 1 << 4;
        /// The media channel hides the download options of its media.
        const HIDE_MEDIA_DOWNLOAD_OPTIONS = 1 << 15;
        /// The bot cannot view the channel, so Discord hid its name and
        /// other details. Only set on channels received over the gateway.
        const CHANNEL_OBFUSCATED = 1 << 17;
        /// Users must opt in before they see what the channel contains.
        const IS_SPOILER_CHANNEL = 1 << 21;
    }
}

flag_set! {
    /// The flags of a guild member.
    // discord: discord-api-docs developers/resources/guild.mdx, "Guild Member Flags".
    MemberFlags {
        /// The member left the guild and joined it again.
        const DID_REJOIN = 1 << 0;
        /// The member completed onboarding.
        const COMPLETED_ONBOARDING = 1 << 1;
        /// The member is exempt from the guild's verification requirements.
        /// The only flag a bot can change.
        const BYPASSES_VERIFICATION = 1 << 2;
        /// The member started onboarding.
        const STARTED_ONBOARDING = 1 << 3;
        /// The member is a guest who can only access the voice channel they
        /// were invited to.
        const IS_GUEST = 1 << 4;
        /// The member started the new member actions of the Server Guide.
        const STARTED_HOME_ACTIONS = 1 << 5;
        /// The member completed the new member actions of the Server Guide.
        const COMPLETED_HOME_ACTIONS = 1 << 6;
        /// AutoMod blocks the member's username, display name or nickname.
        const AUTOMOD_QUARANTINED_USERNAME = 1 << 7;
        /// The member dismissed the hint about the direct message settings.
        const DM_SETTINGS_UPSELL_ACKNOWLEDGED = 1 << 9;
        /// AutoMod blocks the member's guild tag.
        const AUTOMOD_QUARANTINED_GUILD_TAG = 1 << 10;
    }
}

flag_set! {
    /// The flags of a user account: mostly the badges on the profile.
    // discord: discord-api-docs developers/resources/user.mdx, "User Flags".
    UserFlags {
        /// A Discord employee.
        const STAFF = 1 << 0;
        /// The owner of a partnered server.
        const PARTNER = 1 << 1;
        /// A HypeSquad Events member.
        const HYPESQUAD = 1 << 2;
        /// Bug Hunter level 1.
        const BUG_HUNTER_LEVEL_1 = 1 << 3;
        /// A member of House Bravery.
        const HYPESQUAD_ONLINE_HOUSE_1 = 1 << 6;
        /// A member of House Brilliance.
        const HYPESQUAD_ONLINE_HOUSE_2 = 1 << 7;
        /// A member of House Balance.
        const HYPESQUAD_ONLINE_HOUSE_3 = 1 << 8;
        /// An early Nitro supporter.
        const PREMIUM_EARLY_SUPPORTER = 1 << 9;
        /// The account stands for a developer team.
        const TEAM_PSEUDO_USER = 1 << 10;
        /// Bug Hunter level 2.
        const BUG_HUNTER_LEVEL_2 = 1 << 14;
        /// A verified bot.
        const VERIFIED_BOT = 1 << 16;
        /// An early verified bot developer.
        const VERIFIED_DEVELOPER = 1 << 17;
        /// An alumnus of the moderator programs.
        const CERTIFIED_MODERATOR = 1 << 18;
        /// A bot that only receives interactions over HTTP and is shown in
        /// the online member list.
        const BOT_HTTP_INTERACTIONS = 1 << 19;
    }
}

flag_set! {
    /// The flags of an attachment.
    // discord: discord-api-docs developers/resources/message.mdx, "Attachment Flags".
    AttachmentFlags {
        /// A clip from a stream.
        const IS_CLIP = 1 << 0;
        /// The thumbnail of a thread in a media channel, shown in the grid
        /// but not on the message.
        const IS_THUMBNAIL = 1 << 1;
        /// Edited with the remix feature on mobile (deprecated by Discord).
        const IS_REMIX = 1 << 2;
        /// Marked as a spoiler: blurred until the user clicks it.
        const IS_SPOILER = 1 << 3;
        /// Discord's content scanning flagged it as explicit.
        const CONTAINS_EXPLICIT_CONTENT = 1 << 4;
        /// An animated image.
        const IS_ANIMATED = 1 << 5;
        /// Discord's content scanning flagged it as gore.
        const CONTAINS_GORE_CONTENT = 1 << 6;
        /// Discord's content scanning flagged it as self-harm.
        const CONTAINS_SELF_HARM_CONTENT = 1 << 7;
    }
}

flag_set! {
    /// The flags of a role.
    // discord: discord-api-docs developers/topics/permissions.mdx, "Role Flags".
    RoleFlags {
        /// Members can select the role in an onboarding prompt.
        const IN_PROMPT = 1 << 0;
    }
}

flag_set! {
    /// The flags of an application.
    // discord: discord-api-docs developers/resources/application.mdx, "Application Flags";
    // who needs the review: developers/events/gateway.mdx, "Privileged
    // Intent Access Review".
    ApplicationFlags {
        /// The app uses the Auto Moderation API.
        const APPLICATION_AUTO_MODERATION_RULE_CREATE_BADGE = 1 << 6;
        /// Discord reviewed the app and approved it for the presence
        /// intent.
        const GATEWAY_PRESENCE = 1 << 12;
        /// The presence intent is enabled in the Developer Portal, without
        /// a review: enough while the app has few users.
        const GATEWAY_PRESENCE_LIMITED = 1 << 13;
        /// Discord reviewed the app and approved it for the server members
        /// intent.
        const GATEWAY_GUILD_MEMBERS = 1 << 14;
        /// The server members intent is enabled in the Developer Portal,
        /// without a review: enough while the app has few users.
        const GATEWAY_GUILD_MEMBERS_LIMITED = 1 << 15;
        /// Unusual growth of the app prevents its verification.
        const VERIFICATION_PENDING_GUILD_LIMIT = 1 << 16;
        /// The app is embedded in the Discord client.
        const EMBEDDED = 1 << 17;
        /// Discord reviewed the app and approved it for the message content
        /// intent.
        const GATEWAY_MESSAGE_CONTENT = 1 << 18;
        /// The message content intent is enabled in the Developer Portal,
        /// without a review: enough while the app has few users.
        const GATEWAY_MESSAGE_CONTENT_LIMITED = 1 << 19;
        /// The app has registered global commands.
        const APPLICATION_COMMAND_BADGE = 1 << 23;
    }
}

flag_set! {
    /// The flags of an embed.
    // discord: discord-api-docs developers/resources/message.mdx, "Embed Flags".
    EmbedFlags {
        /// Discord's content scanning flagged the embed's media as
        /// explicit.
        const CONTAINS_EXPLICIT_CONTENT = 1 << 4;
        /// A fallback for a reply to an activity card.
        const IS_CONTENT_INVENTORY_ENTRY = 1 << 5;
        /// Discord's content scanning flagged the embed's media as gore.
        const CONTAINS_GORE_CONTENT = 1 << 6;
        /// Discord's content scanning flagged the embed's media as self-
        /// harm.
        const CONTAINS_SELF_HARM_CONTENT = 1 << 7;
    }
}

flag_set! {
    /// The flags of an image or video of an embed.
    // discord: discord-api-docs developers/resources/message.mdx, "Embed Media Flags".
    EmbedMediaFlags {
        /// The image is animated.
        const IS_ANIMATED = 1 << 5;
    }
}

flag_set! {
    /// The flags of a guild's system channel: which system messages are
    /// turned off.
    // discord: discord-api-docs developers/resources/guild.mdx, "System Channel Flags".
    SystemChannelFlags {
        /// No messages about new members.
        const SUPPRESS_JOIN_NOTIFICATIONS = 1 << 0;
        /// No messages about server boosts.
        const SUPPRESS_PREMIUM_SUBSCRIPTIONS = 1 << 1;
        /// No server setup tips.
        const SUPPRESS_GUILD_REMINDER_NOTIFICATIONS = 1 << 2;
        /// No sticker reply buttons on messages about new members.
        const SUPPRESS_JOIN_NOTIFICATION_REPLIES = 1 << 3;
        /// No messages about role subscription purchases and renewals.
        const SUPPRESS_ROLE_SUBSCRIPTION_PURCHASE_NOTIFICATIONS = 1 << 4;
        /// No sticker reply buttons on messages about role subscriptions.
        const SUPPRESS_ROLE_SUBSCRIPTION_PURCHASE_NOTIFICATION_REPLIES = 1 << 5;
    }
}

flag_set! {
    /// The flags of an activity: what it offers.
    // discord: discord-api-docs developers/events/gateway-events.mdx, "Activity Flags".
    ActivityFlags {
        /// The activity is an instanced game session.
        const INSTANCE = 1 << 0;
        /// Others can join it.
        const JOIN = 1 << 1;
        /// Others can watch it.
        const SPECTATE = 1 << 2;
        /// Others can ask to join it.
        const JOIN_REQUEST = 1 << 3;
        /// It can be synchronized.
        const SYNC = 1 << 4;
        /// It can be played.
        const PLAY = 1 << 5;
        /// Friends can join the party.
        const PARTY_PRIVACY_FRIENDS = 1 << 6;
        /// Members of the voice channel can join the party.
        const PARTY_PRIVACY_VOICE_CHANNEL = 1 << 7;
        /// It runs embedded in Discord.
        const EMBEDDED = 1 << 8;
    }
}

flag_set! {
    /// The flags of an invite.
    // discord: discord-api-docs developers/resources/invite.mdx, "Guild Invite Flags".
    InviteFlags {
        /// A guest invite for a voice channel.
        const IS_GUEST_INVITE = 1 << 0;
    }
}

flag_set! {
    /// What Discord's content scanning found in a media item.
    ///
    /// The bits stand at other places than those of [`AttachmentFlags`] and
    /// [`EmbedFlags`] that mean the same.
    // discord: discord-api-docs developers/components/reference.mdx, "Content Scan Metadata Flags".
    ContentScanFlags {
        /// The media was flagged as explicit.
        const IS_EXPLICIT_CONTENT = 1 << 0;
        /// The media was flagged as gore.
        const IS_GORE_CONTENT = 1 << 1;
        /// The media was flagged as self-harm.
        const IS_SELF_HARM_CONTENT = 1 << 2;
    }
}

flag_set! {
    /// The flags of a media item of a message component.
    // discord: discord-api-docs developers/components/reference.mdx, "Unfurled Media Item Flags".
    UnfurledMediaFlags {
        /// The image is animated.
        const IS_ANIMATED = 1 << 0;
    }
}

flag_set! {
    /// The flags of a member of a lobby.
    // discord: discord-api-docs developers/resources/lobby.mdx, "Lobby Member Flags".
    LobbyMemberFlags {
        /// The member can link a text channel to the lobby.
        const CAN_LINK_LOBBY = 1 << 0;
    }
}

impl ApplicationFlags {
    /// The flags of an application, from the number that stops at bit 30 and
    /// the text that has all of them. A text that is not a number adds
    /// nothing, and neither does a negative number.
    // discord: discord-api-docs developers/resources/application.mdx,
    // "Application Object" (`flags_new`).
    pub(crate) fn joined(flags: Option<Self>, all: Option<&str>) -> Self {
        let all = all.and_then(|text| text.parse::<u64>().ok()).unwrap_or(0);
        let flags = flags.filter(|flags| i64::from(*flags) >= 0);
        flags.unwrap_or_default() | Self::from_bits_retain(all)
    }
}

/// `all_flags()` for an application, whose bits above 30 are in a second
/// field.
macro_rules! all_application_flags {
    ($($type:ident),+) => {$(
        impl $type {
            /// All flags of the application: [`flags`](Self::flags) and
            /// [`flags_new`](Self::flags_new) together, as only the second
            /// one has the bits above 30. Empty when Discord sent neither.
            pub fn all_flags(&self) -> crate::flags::ApplicationFlags {
                crate::flags::ApplicationFlags::joined(self.flags, self.flags_new.as_deref())
            }
        }
    )+};
}
pub(crate) use all_application_flags;

/// `all_flags()` for a user, whose flags come in two fields.
macro_rules! all_user_flags {
    ($($type:ident),+) => {$(
        impl $type {
            /// All flags of the user: [`flags`](Self::flags) and
            /// [`public_flags`](Self::public_flags) together, as Discord
            /// fills one or the other. Empty when it sent neither.
            pub fn all_flags(&self) -> crate::flags::UserFlags {
                self.flags.unwrap_or_default() | self.public_flags.unwrap_or_default()
            }
        }
    )+};
}
pub(crate) use all_user_flags;

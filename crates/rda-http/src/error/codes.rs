//! Named JSON error codes: the `code` Discord sends in the body of a
//! failed request, as [`HttpError::code`](super::HttpError::code) returns
//! it.
//!
//! Compare a code against these constants rather than against bare
//! numbers, so the intent is visible where the error is handled. Every code
//! of Discord's list (`opcodes-and-status-codes`, "JSON Error Codes") has a
//! name here. Discord adds codes, and sends some it does not list, so always
//! keep a branch for the rest: a code without a name still arrives as a
//! number.
//!
//! # Examples
//!
//! ```
//! use rda_http::error::HttpError;
//! use rda_http::error::codes;
//!
//! /// Whether a failed direct message was refused by the user's settings.
//! fn dms_closed(error: &HttpError) -> bool {
//!     matches!(
//!         error.code(),
//!         Some(codes::CANNOT_SEND_TO_USER | codes::NO_MUTUAL_GUILDS)
//!     )
//! }
//! # let _ = dms_closed;
//! ```

// discord: developers/topics/opcodes-and-status-codes.mdx, "JSON Error
// Codes" (every value below).

/// 0: a general error, such as a malformed request body.
pub const GENERAL_ERROR: u32 = 0;

/// 10001: the account does not exist.
pub const UNKNOWN_ACCOUNT: u32 = 10001;

/// 10002: the application does not exist.
pub const UNKNOWN_APPLICATION: u32 = 10002;

/// 10003: the channel does not exist, or the bot cannot see it.
pub const UNKNOWN_CHANNEL: u32 = 10003;

/// 10004: the guild does not exist, or the bot is not in it.
pub const UNKNOWN_GUILD: u32 = 10004;

/// 10005: the integration does not exist in the guild.
pub const UNKNOWN_INTEGRATION: u32 = 10005;

/// 10006: the invite does not exist or has expired.
pub const UNKNOWN_INVITE: u32 = 10006;

/// 10007: the user is not a member of the guild.
pub const UNKNOWN_MEMBER: u32 = 10007;

/// 10008: the message does not exist, for example because it was
/// deleted.
pub const UNKNOWN_MESSAGE: u32 = 10008;

/// 10009: the channel has no permission overwrite for that role or
/// member.
pub const UNKNOWN_PERMISSION_OVERWRITE: u32 = 10009;

/// 10010: the provider does not exist.
pub const UNKNOWN_PROVIDER: u32 = 10010;

/// 10011: the role does not exist in the guild.
pub const UNKNOWN_ROLE: u32 = 10011;

/// 10012: the token does not exist.
pub const UNKNOWN_TOKEN: u32 = 10012;

/// 10013: the user does not exist.
pub const UNKNOWN_USER: u32 = 10013;

/// 10014: the emoji does not exist, or the bot cannot use it.
pub const UNKNOWN_EMOJI: u32 = 10014;

/// 10015: the webhook does not exist, for example because it was
/// deleted.
pub const UNKNOWN_WEBHOOK: u32 = 10015;

/// 10016: the webhook service does not exist.
pub const UNKNOWN_WEBHOOK_SERVICE: u32 = 10016;

/// 10020: the session does not exist.
pub const UNKNOWN_SESSION: u32 = 10020;

/// 10021: the asset does not exist.
pub const UNKNOWN_ASSET: u32 = 10021;

/// 10026: the user is not banned from the guild.
pub const UNKNOWN_BAN: u32 = 10026;

/// 10027: the SKU does not exist.
pub const UNKNOWN_SKU: u32 = 10027;

/// 10028: the store listing does not exist.
pub const UNKNOWN_STORE_LISTING: u32 = 10028;

/// 10029: the entitlement does not exist.
pub const UNKNOWN_ENTITLEMENT: u32 = 10029;

/// 10030: the build does not exist.
pub const UNKNOWN_BUILD: u32 = 10030;

/// 10031: the lobby does not exist, for example because it was idle for too
/// long.
pub const UNKNOWN_LOBBY: u32 = 10031;

/// 10032: the branch does not exist.
pub const UNKNOWN_BRANCH: u32 = 10032;

/// 10033: the store directory layout does not exist.
pub const UNKNOWN_STORE_DIRECTORY_LAYOUT: u32 = 10033;

/// 10036: the redistributable does not exist.
pub const UNKNOWN_REDISTRIBUTABLE: u32 = 10036;

/// 10038: the gift code does not exist.
pub const UNKNOWN_GIFT_CODE: u32 = 10038;

/// 10049: the stream does not exist.
pub const UNKNOWN_STREAM: u32 = 10049;

/// 10050: there is no such cooldown for boosting a server.
pub const UNKNOWN_PREMIUM_SUBSCRIBE_COOLDOWN: u32 = 10050;

/// 10057: the guild template does not exist.
pub const UNKNOWN_GUILD_TEMPLATE: u32 = 10057;

/// 10059: the category of discoverable servers does not exist.
pub const UNKNOWN_DISCOVERABLE_CATEGORY: u32 = 10059;

/// 10060: the sticker does not exist.
pub const UNKNOWN_STICKER: u32 = 10060;

/// 10061: the sticker pack does not exist.
pub const UNKNOWN_STICKER_PACK: u32 = 10061;

/// 10062: the interaction is unknown, usually because it was not
/// acknowledged within 3 seconds or its token expired.
pub const UNKNOWN_INTERACTION: u32 = 10062;

/// 10063: the application command does not exist.
pub const UNKNOWN_APPLICATION_COMMAND: u32 = 10063;

/// 10065: the user is not connected to voice in the guild.
pub const UNKNOWN_VOICE_STATE: u32 = 10065;

/// 10066: the command has no permissions of its own in the guild.
pub const UNKNOWN_COMMAND_PERMISSIONS: u32 = 10066;

/// 10067: the stage channel has no running stage.
pub const UNKNOWN_STAGE_INSTANCE: u32 = 10067;

/// 10068: the guild has no form for new members.
pub const UNKNOWN_MEMBER_VERIFICATION_FORM: u32 = 10068;

/// 10069: the guild has no welcome screen.
pub const UNKNOWN_WELCOME_SCREEN: u32 = 10069;

/// 10070: the scheduled event does not exist.
pub const UNKNOWN_GUILD_SCHEDULED_EVENT: u32 = 10070;

/// 10071: the user is not interested in the scheduled event.
pub const UNKNOWN_GUILD_SCHEDULED_EVENT_USER: u32 = 10071;

/// 10087: the forum tag does not exist.
pub const UNKNOWN_TAG: u32 = 10087;

/// 10097: the soundboard sound does not exist.
pub const UNKNOWN_SOUND: u32 = 10097;

/// 10124: the invite exists but has no target users, so there is no job
/// that reads them.
pub const UNKNOWN_INVITE_TARGET_USERS_JOB: u32 = 10124;

/// 10129: the invite exists but has no target users.
pub const UNKNOWN_INVITE_TARGET_USERS: u32 = 10129;

/// 20001: bots cannot use this endpoint.
pub const BOTS_CANNOT_USE_ENDPOINT: u32 = 20001;

/// 20002: only bots can use this endpoint; the request had the token of a
/// user.
pub const ONLY_BOTS_CAN_USE_ENDPOINT: u32 = 20002;

/// 20009: explicit content cannot be sent to the recipient.
pub const EXPLICIT_CONTENT_BLOCKED: u32 = 20009;

/// 20012: the action is not allowed on this application.
pub const NOT_AUTHORIZED_FOR_APPLICATION: u32 = 20012;

/// 20015: the action needs a premium subscription.
pub const PREMIUM_SUBSCRIPTION_REQUIRED: u32 = 20015;

/// 20016: the channel's slowmode rate limit blocked the action.
pub const SLOWMODE_RATE_LIMIT: u32 = 20016;

/// 20018: only the owner of the account can do this.
pub const ONLY_OWNER_CAN_PERFORM_ACTION: u32 = 20018;

/// 20022: a published message of an announcement channel was edited too
/// often; edit it later or send a new one.
pub const ANNOUNCEMENT_EDIT_RATE_LIMIT: u32 = 20022;

/// 20024: the user is below the minimum age.
pub const UNDER_MINIMUM_AGE: u32 = 20024;

/// 20028: the channel's write rate limit was hit.
pub const CHANNEL_WRITE_RATE_LIMIT: u32 = 20028;

/// 20029: too many write actions in the whole server; slow down there, not
/// only in one channel. See also [`CHANNEL_WRITE_RATE_LIMIT`].
pub const GUILD_WRITE_RATE_LIMIT: u32 = 20029;

/// 20031: a stage topic, server name, server description or channel name
/// contains words that are not allowed. Ask for another text.
pub const FORBIDDEN_WORDS: u32 = 20031;

/// 20035: the guild's boost level is too low. See also
/// [`GUILD_NEEDS_MORE_BOOSTS`].
pub const GUILD_PREMIUM_LEVEL_TOO_LOW: u32 = 20035;

/// 30001: the user is in the maximum number of guilds (100).
pub const MAX_GUILDS: u32 = 30001;

/// 30002: the user has the maximum number of friends (1000).
pub const MAX_FRIENDS: u32 = 30002;

/// 30003: the channel has the maximum number of pinned messages.
pub const MAX_PINS: u32 = 30003;

/// 30004: the group has the maximum number of recipients (10).
pub const MAX_RECIPIENTS: u32 = 30004;

/// 30005: the guild has the maximum number of roles.
pub const MAX_GUILD_ROLES: u32 = 30005;

/// 30007: the channel has the maximum number of webhooks.
pub const MAX_WEBHOOKS: u32 = 30007;

/// 30008: the guild has no free slot for an emoji that is not animated.
pub const MAX_EMOJIS: u32 = 30008;

/// 30010: the message has the maximum number of reactions.
pub const MAX_REACTIONS: u32 = 30010;

/// 30011: the maximum number of group DMs is reached (10).
pub const MAX_GROUP_DMS: u32 = 30011;

/// 30013: the guild has the maximum number of channels.
pub const MAX_GUILD_CHANNELS: u32 = 30013;

/// 30015: the message has more than the maximum number of attachments (10).
pub const MAX_ATTACHMENTS: u32 = 30015;

/// 30016: the guild has the maximum number of invites (1000).
pub const MAX_INVITES: u32 = 30016;

/// 30018: the guild has no free slot for an animated emoji.
pub const MAX_ANIMATED_EMOJIS: u32 = 30018;

/// 30019: the guild has the maximum number of members.
pub const MAX_GUILD_MEMBERS: u32 = 30019;

/// 30030: the guild has the maximum number of server discovery categories
/// (5).
pub const MAX_GUILD_CATEGORIES: u32 = 30030;

/// 30031: the guild already has a template; change that one.
pub const GUILD_ALREADY_HAS_TEMPLATE: u32 = 30031;

/// 30032: the application has the maximum number of commands.
pub const MAX_APPLICATION_COMMANDS: u32 = 30032;

/// 30033: the thread is full (1000 members).
pub const MAX_THREAD_PARTICIPANTS: u32 = 30033;

/// 30034: the application created too many commands today (200 per
/// guild and day).
pub const MAX_DAILY_COMMAND_CREATES: u32 = 30034;

/// 30035: too many bans of users who are not in the guild. A bot that
/// imports a ban list has to stop here and go on much later.
pub const MAX_NON_MEMBER_BANS: u32 = 30035;

/// 30037: the bans were fetched too often; keep them instead of asking
/// again.
pub const MAX_BAN_FETCHES: u32 = 30037;

/// 30038: the guild has the maximum number of scheduled events that are not
/// over (100).
pub const MAX_SCHEDULED_EVENTS: u32 = 30038;

/// 30039: the guild has no free slot for a sticker.
pub const MAX_STICKERS: u32 = 30039;

/// 30040: too many prune requests; try again later.
pub const MAX_PRUNE_REQUESTS: u32 = 30040;

/// 30042: the widget settings were changed too often; try again later.
pub const MAX_WIDGET_UPDATES: u32 = 30042;

/// 30045: the guild has no free slot for a soundboard sound.
pub const MAX_SOUNDBOARD_SOUNDS: u32 = 30045;

/// 30046: too many edits of messages older than one hour; try again
/// later.
pub const MAX_OLD_MESSAGE_EDITS: u32 = 30046;

/// 30047: the forum has the maximum number of pinned posts; unpin one
/// first.
pub const MAX_PINNED_FORUM_THREADS: u32 = 30047;

/// 30048: the forum has the maximum number of tags (20).
pub const MAX_FORUM_TAGS: u32 = 30048;

/// 30052: the bitrate is too high for this type of channel.
pub const BITRATE_TOO_HIGH: u32 = 30052;

/// 30056: the guild has the maximum number of emoji that need a role
/// subscription (25).
pub const MAX_PREMIUM_EMOJIS: u32 = 30056;

/// 30058: the whole guild has the maximum number of webhooks (1000).
/// [`MAX_WEBHOOKS`] is the limit of one channel.
pub const MAX_GUILD_WEBHOOKS: u32 = 30058;

/// 30060: the channel has the maximum number of permission overwrites
/// (1000); give the permission to a role instead of to each member.
pub const MAX_PERMISSION_OVERWRITES: u32 = 30060;

/// 30061: the channels of the guild are too large together.
pub const GUILD_CHANNELS_TOO_LARGE: u32 = 30061;

/// 30084: the guild reached its limit of target users of invites.
pub const MAX_INVITE_TARGET_USERS: u32 = 30084;

/// 40001: unauthorized; the token is not valid.
pub const UNAUTHORIZED: u32 = 40001;

/// 40002: the account has to be verified first.
pub const ACCOUNT_VERIFICATION_REQUIRED: u32 = 40002;

/// 40003: direct messages are opened too fast. Stop for a while: Discord
/// can block a bot that opens many of them from opening more.
pub const OPENING_DMS_TOO_FAST: u32 = 40003;

/// 40004: Discord has turned off sending messages for the moment.
pub const SENDING_MESSAGES_DISABLED: u32 = 40004;

/// 40005: the request body is too large, usually an attachment.
pub const REQUEST_ENTITY_TOO_LARGE: u32 = 40005;

/// 40006: Discord has turned this feature off for the moment.
pub const FEATURE_DISABLED: u32 = 40006;

/// 40007: the user is banned from the guild.
pub const USER_BANNED: u32 = 40007;

/// 40009: only one channel at a time can be moved to another category.
pub const ONE_PARENT_CHANGE_AT_A_TIME: u32 = 40009;

/// 40012: the connection was revoked.
pub const CONNECTION_REVOKED: u32 = 40012;

/// 40018: only entitlements for a consumable SKU can be consumed.
pub const ONLY_CONSUMABLE_SKUS: u32 = 40018;

/// 40019: only test entitlements can be deleted.
pub const ONLY_SANDBOX_ENTITLEMENTS: u32 = 40019;

/// 40032: the member is not connected to voice, so they cannot be moved or
/// disconnected.
pub const TARGET_NOT_IN_VOICE: u32 = 40032;

/// 40033: the message has already been published; nothing is left to do.
pub const ALREADY_CROSSPOSTED: u32 = 40033;

/// 40041: the application already has a command with that name.
pub const COMMAND_NAME_EXISTS: u32 = 40041;

/// 40043: the interaction could not be sent.
pub const INTERACTION_FAILED_TO_SEND: u32 = 40043;

/// 40058: a forum channel takes no messages; create a post in it.
pub const CANNOT_SEND_IN_FORUM: u32 = 40058;

/// 40060: the interaction has already been acknowledged.
pub const INTERACTION_ALREADY_ACKNOWLEDGED: u32 = 40060;

/// 40061: two tags of the forum have the same name.
pub const TAG_NAMES_MUST_BE_UNIQUE: u32 = 40061;

/// 40062: the service behind the endpoint is rate limited; try again later.
pub const SERVICE_RATE_LIMITED: u32 = 40062;

/// 40066: the forum needs a tag on each post but has none that members who
/// are not moderators can set.
pub const NO_TAGS_FOR_NON_MODERATORS: u32 = 40066;

/// 40067: the forum needs a tag on each post; create the post with one of
/// the channel's tags.
pub const TAG_REQUIRED: u32 = 40067;

/// 40074: an entitlement was already granted for this resource.
pub const ENTITLEMENT_ALREADY_GRANTED: u32 = 40074;

/// 40094: the interaction has the maximum number of followup messages: five
/// when only the user installed the app. Edit an earlier answer instead of
/// sending another one.
pub const MAX_FOLLOWUPS: u32 = 40094;

/// 40114: the target users of the invite are still being processed; try
/// again later.
pub const INVITE_TARGET_USERS_IN_PROGRESS: u32 = 40114;

/// 40115: the file with the target users has not been processed yet.
pub const INVITE_TARGET_USERS_NOT_PROCESSED: u32 = 40115;

/// 40333: Cloudflare blocks the request, often because of a wrong User
/// Agent, for example one set by a proxy.
pub const CLOUDFLARE_BLOCKED: u32 = 40333;

/// 50001: missing access; the bot cannot see the channel or resource at
/// all (often the View Channel permission is missing).
pub const MISSING_ACCESS: u32 = 50001;

/// 50002: the account is of the wrong type for this.
pub const INVALID_ACCOUNT_TYPE: u32 = 50002;

/// 50003: the action cannot be done in a DM channel.
pub const CANNOT_EXECUTE_IN_DM: u32 = 50003;

/// 50004: the guild has its widget turned off.
pub const GUILD_WIDGET_DISABLED: u32 = 50004;

/// 50005: a message written by another user cannot be edited.
pub const CANNOT_EDIT_OTHERS_MESSAGE: u32 = 50005;

/// 50006: a message cannot be empty.
pub const CANNOT_SEND_EMPTY_MESSAGE: u32 = 50006;

/// 50007: the user does not accept direct messages from the bot (for
/// example because of their privacy settings, or they blocked it).
pub const CANNOT_SEND_TO_USER: u32 = 50007;

/// 50008: messages cannot be sent in a channel that is not a text
/// channel.
pub const CANNOT_SEND_IN_NON_TEXT_CHANNEL: u32 = 50008;

/// 50009: the verification level of the channel's guild is too high for the
/// account.
pub const VERIFICATION_LEVEL_TOO_HIGH: u32 = 50009;

/// 50010: the application does not have a bot.
pub const APPLICATION_HAS_NO_BOT: u32 = 50010;

/// 50011: the maximum number of applications is reached.
pub const APPLICATION_LIMIT: u32 = 50011;

/// 50012: the OAuth2 state is not valid.
pub const INVALID_OAUTH2_STATE: u32 = 50012;

/// 50013: the bot lacks a permission the action needs, or the target
/// is at or above the bot's highest role.
pub const MISSING_PERMISSIONS: u32 = 50013;

/// 50014: the token is not valid.
pub const INVALID_AUTHENTICATION_TOKEN: u32 = 50014;

/// 50015: the note is too long.
pub const NOTE_TOO_LONG: u32 = 50015;

/// 50016: too few or too many messages for a bulk delete, which takes 2 to
/// 100.
pub const BULK_DELETE_COUNT: u32 = 50016;

/// 50017: the MFA level is not valid.
pub const INVALID_MFA_LEVEL: u32 = 50017;

/// 50019: a message can only be pinned in the channel it was sent in.
pub const PIN_IN_OTHER_CHANNEL: u32 = 50019;

/// 50020: the invite code is not valid or already taken.
pub const INVALID_INVITE_CODE: u32 = 50020;

/// 50021: the action cannot be done on a system message.
pub const CANNOT_EXECUTE_ON_SYSTEM_MESSAGE: u32 = 50021;

/// 50024: the action cannot be done on this channel type.
pub const CANNOT_EXECUTE_ON_CHANNEL_TYPE: u32 = 50024;

/// 50025: the OAuth2 access token is not valid; refresh it or ask the user
/// to log in again.
pub const INVALID_ACCESS_TOKEN: u32 = 50025;

/// 50026: the access token does not have the scope the request needs; ask
/// the user to log in again with it.
pub const MISSING_OAUTH2_SCOPE: u32 = 50026;

/// 50027: the webhook token is not valid.
pub const INVALID_WEBHOOK_TOKEN: u32 = 50027;

/// 50028: the role is not valid.
pub const INVALID_ROLE: u32 = 50028;

/// 50033: a recipient is not valid.
pub const INVALID_RECIPIENTS: u32 = 50033;

/// 50034: a message is too old to be bulk deleted (older than two
/// weeks).
pub const MESSAGE_TOO_OLD_TO_BULK_DELETE: u32 = 50034;

/// 50035: the form body is not valid; the response lists the fields.
pub const INVALID_FORM_BODY: u32 = 50035;

/// 50036: an invite was accepted to a guild the application's bot is not
/// in.
pub const INVITE_TO_GUILD_WITHOUT_BOT: u32 = 50036;

/// 50039: the activity action is not valid.
pub const INVALID_ACTIVITY_ACTION: u32 = 50039;

/// 50041: the version of the API is not valid.
pub const INVALID_API_VERSION: u32 = 50041;

/// 50045: an uploaded file is larger than the guild's or the default
/// limit.
pub const FILE_TOO_LARGE: u32 = 50045;

/// 50046: the uploaded file is not valid.
pub const INVALID_FILE: u32 = 50046;

/// 50054: the user cannot redeem their own gift.
pub const CANNOT_REDEEM_OWN_GIFT: u32 = 50054;

/// 50055: the guild is not valid for this.
pub const INVALID_GUILD: u32 = 50055;

/// 50057: the SKU is not valid.
pub const INVALID_SKU: u32 = 50057;

/// 50067: the origin of the request is not valid.
pub const INVALID_REQUEST_ORIGIN: u32 = 50067;

/// 50068: the message is of the wrong type for this.
pub const INVALID_MESSAGE_TYPE: u32 = 50068;

/// 50070: the gift can only be redeemed with a payment source.
pub const PAYMENT_SOURCE_REQUIRED: u32 = 50070;

/// 50073: a webhook of the system cannot be changed.
pub const CANNOT_MODIFY_SYSTEM_WEBHOOK: u32 = 50073;

/// 50074: the channel is one that a Community server must have (the rules
/// channel or the one for updates), so it cannot be deleted. Choose another
/// channel for that in the server settings first.
pub const COMMUNITY_CHANNEL_REQUIRED: u32 = 50074;

/// 50080: the stickers of a message cannot be changed.
pub const CANNOT_EDIT_STICKERS: u32 = 50080;

/// 50081: the sticker is not valid here.
pub const INVALID_STICKER: u32 = 50081;

/// 50083: the thread is archived.
pub const THREAD_ARCHIVED: u32 = 50083;

/// 50084: the notification settings of the thread are not valid.
pub const INVALID_THREAD_NOTIFICATIONS: u32 = 50084;

/// 50085: `before` is earlier than the creation of the thread.
pub const BEFORE_THREAD_CREATION: u32 = 50085;

/// 50086: the channels of a Community server must be text channels.
pub const COMMUNITY_CHANNEL_MUST_BE_TEXT: u32 = 50086;

/// 50091: the scheduled event takes place somewhere else than what is being
/// started for it.
pub const EVENT_ENTITY_TYPE_MISMATCH: u32 = 50091;

/// 50095: the server is not available in the user's location.
pub const NOT_AVAILABLE_IN_LOCATION: u32 = 50095;

/// 50097: the server needs monetization turned on for this.
pub const MONETIZATION_REQUIRED: u32 = 50097;

/// 50101: the guild needs more boosts for this.
pub const GUILD_NEEDS_MORE_BOOSTS: u32 = 50101;

/// 50109: the body of the request is not valid JSON.
pub const INVALID_JSON: u32 = 50109;

/// 50110: the provided file is not valid.
pub const INVALID_PROVIDED_FILE: u32 = 50110;

/// 50123: the type of the provided file is not valid.
pub const INVALID_FILE_TYPE: u32 = 50123;

/// 50124: the provided file is longer than 5.2 seconds, the maximum for a
/// soundboard sound.
pub const FILE_DURATION_TOO_LONG: u32 = 50124;

/// 50131: the owner cannot be a member who has not passed the member
/// screening.
pub const OWNER_CANNOT_BE_PENDING: u32 = 50131;

/// 50132: a bot cannot become the owner.
pub const CANNOT_TRANSFER_OWNERSHIP_TO_BOT: u32 = 50132;

/// 50138: the image could not be made smaller than the maximum of 256 KiB;
/// use a smaller one.
pub const CANNOT_RESIZE_ASSET: u32 = 50138;

/// 50144: the roles of an emoji are either all subscription roles or none.
pub const CANNOT_MIX_SUBSCRIPTION_ROLES: u32 = 50144;

/// 50145: a premium emoji cannot become a normal one, nor the other way
/// round.
pub const CANNOT_CONVERT_PREMIUM_EMOJI: u32 = 50145;

/// 50146: the uploaded file was not found.
pub const UPLOADED_FILE_NOT_FOUND: u32 = 50146;

/// 50151: the emoji is not valid.
pub const INVALID_EMOJI: u32 = 50151;

/// 50159: a voice message has nothing but its audio.
pub const VOICE_MESSAGE_WITH_CONTENT: u32 = 50159;

/// 50160: a voice message has exactly one audio attachment.
pub const VOICE_MESSAGE_NEEDS_ONE_ATTACHMENT: u32 = 50160;

/// 50161: the attachment of a voice message needs its duration and
/// waveform.
pub const VOICE_MESSAGE_NEEDS_METADATA: u32 = 50161;

/// 50162: a voice message cannot be edited.
pub const CANNOT_EDIT_VOICE_MESSAGE: u32 = 50162;

/// 50163: the integration for the guild's role subscriptions cannot be
/// deleted.
pub const CANNOT_DELETE_SUBSCRIPTION_INTEGRATION: u32 = 50163;

/// 50167: whoever is server muted, deafened or suppressed cannot send a
/// voice effect.
pub const CANNOT_SEND_VOICE_EFFECT: u32 = 50167;

/// 50173: voice messages are not allowed in this channel.
pub const CANNOT_SEND_VOICE_MESSAGES: u32 = 50173;

/// 50178: the user's account has to be verified first.
pub const USER_NOT_VERIFIED: u32 = 50178;

/// 50192: the duration of the provided file is not valid.
pub const INVALID_FILE_DURATION: u32 = 50192;

/// 50270: the invite has expired.
pub const INVITE_EXPIRED: u32 = 50270;

/// 50278: no direct message can be sent because the user shares no guild
/// with the bot. See also [`CANNOT_SEND_TO_USER`], the answer when the
/// user does not accept the bot's messages.
pub const NO_MUTUAL_GUILDS: u32 = 50278;

/// 50600: the sticker cannot be sent: the permission for it is missing.
pub const CANNOT_SEND_STICKER: u32 = 50600;

/// 60003: the action needs two-factor authentication. In a server that asks
/// moderators for it, the owner of a bot must have it turned on.
pub const TWO_FACTOR_REQUIRED: u32 = 60003;

/// 80004: no user has that Discord tag.
pub const NO_USER_WITH_TAG: u32 = 80004;

/// 90001: the reaction was blocked.
pub const REACTION_BLOCKED: u32 = 90001;

/// 90002: the user cannot use super reactions.
pub const CANNOT_USE_BURST_REACTIONS: u32 = 90002;

/// 110000: the search index is not ready yet; try again later.
pub const INDEX_NOT_AVAILABLE: u32 = 110000;

/// 110001: the application is not available yet; try again later.
pub const APPLICATION_NOT_AVAILABLE: u32 = 110001;

/// 130000: this part of the API is overloaded; try again a little later.
pub const API_RESOURCE_OVERLOADED: u32 = 130000;

/// 150006: the stage is already open.
pub const STAGE_ALREADY_OPEN: u32 = 150006;

/// 160002: a reply needs the Read Message History permission.
pub const CANNOT_REPLY_WITHOUT_READ_HISTORY: u32 = 160002;

/// 160004: a thread has already been created for this message.
pub const THREAD_ALREADY_CREATED: u32 = 160004;

/// 160005: the thread is locked.
pub const THREAD_LOCKED: u32 = 160005;

/// 160006: the guild has the maximum number of active threads; archive
/// some.
pub const MAX_ACTIVE_THREADS: u32 = 160006;

/// 160007: the guild has the maximum number of active announcement threads;
/// archive some.
pub const MAX_ACTIVE_ANNOUNCEMENT_THREADS: u32 = 160007;

/// 160009: a reference to a message needs the Read Message History
/// permission.
pub const CANNOT_REFERENCE_WITHOUT_READ_HISTORY: u32 = 160009;

/// 160010: a message of an age-restricted channel cannot be referred to
/// from here.
pub const AGE_RESTRICTED_REFERENCE: u32 = 160010;

/// 160014: a message whose content the bot cannot read cannot be
/// forwarded.
pub const CANNOT_FORWARD_UNREADABLE: u32 = 160014;

/// 170001: the JSON of the uploaded Lottie file is not valid.
pub const INVALID_LOTTIE_JSON: u32 = 170001;

/// 170002: a Lottie file cannot contain PNG, JPEG or similar images.
pub const LOTTIE_WITH_RASTER_IMAGE: u32 = 170002;

/// 170003: the frame rate of the sticker is above the maximum.
pub const STICKER_FRAMERATE_EXCEEDED: u32 = 170003;

/// 170004: the sticker has more than 1000 frames.
pub const STICKER_FRAME_COUNT_EXCEEDED: u32 = 170004;

/// 170005: the Lottie animation is larger than the maximum.
pub const LOTTIE_DIMENSIONS_EXCEEDED: u32 = 170005;

/// 170006: the frame rate of the sticker is too small or too large.
pub const STICKER_FRAMERATE_INVALID: u32 = 170006;

/// 170007: the animation of the sticker is longer than 5 seconds.
pub const STICKER_DURATION_EXCEEDED: u32 = 170007;

/// 180000: the scheduled event is over and cannot be changed.
pub const CANNOT_UPDATE_FINISHED_EVENT: u32 = 180000;

/// 180002: the stage for the scheduled event could not be created.
pub const FAILED_TO_CREATE_EVENT_STAGE: u32 = 180002;

/// 200000: the message was blocked by automatic moderation.
pub const BLOCKED_BY_AUTOMOD: u32 = 200000;

/// 200001: the title, such as that of a forum post, was blocked by
/// automatic moderation. See also [`BLOCKED_BY_AUTOMOD`].
pub const TITLE_BLOCKED_BY_AUTOMOD: u32 = 200001;

/// 220001: a webhook of a forum channel must name a new post
/// (`thread_name`) or an existing one (`thread_id`).
pub const FORUM_WEBHOOK_NEEDS_THREAD: u32 = 220001;

/// 220002: a webhook message names either a new post (`thread_name`) or an
/// existing one (`thread_id`), not both.
pub const FORUM_WEBHOOK_THREAD_CONFLICT: u32 = 220002;

/// 220003: a webhook can only create threads in forum channels.
pub const WEBHOOK_THREADS_ONLY_IN_FORUMS: u32 = 220003;

/// 220004: webhook services cannot be used in forum channels.
pub const WEBHOOK_SERVICES_NOT_IN_FORUMS: u32 = 220004;

/// 240000: the message was blocked by the filter for harmful links; remove
/// the link.
pub const BLOCKED_BY_LINK_FILTER: u32 = 240000;

/// 340015: Discord has limited the user's access to joining new servers.
pub const JOINING_LIMITED: u32 = 340015;

/// 350000: onboarding cannot be turned on, as its requirements are not met.
pub const ONBOARDING_REQUIREMENTS_NOT_MET: u32 = 350000;

/// 350001: onboarding cannot be changed in a way that no longer meets its
/// requirements.
pub const ONBOARDING_BELOW_REQUIREMENTS: u32 = 350001;

/// 400001: Discord has limited file uploads for this guild.
pub const FILE_UPLOADS_LIMITED: u32 = 400001;

/// 500000: a bulk ban could not ban any of the users.
pub const FAILED_TO_BAN_USERS: u32 = 500000;

/// 520000: voting in the poll is blocked.
pub const POLL_VOTING_BLOCKED: u32 = 520000;

/// 520001: the poll has expired.
pub const POLL_EXPIRED: u32 = 520001;

/// 520002: this type of channel cannot have polls.
pub const INVALID_POLL_CHANNEL: u32 = 520002;

/// 520003: a message with a poll cannot be edited.
pub const CANNOT_EDIT_POLL: u32 = 520003;

/// 520004: an emoji of the poll cannot be used.
pub const CANNOT_USE_POLL_EMOJI: u32 = 520004;

/// 520006: the message has no poll that could be ended.
pub const NOT_A_POLL: u32 = 520006;

/// 530000: the application may not use provisional accounts.
pub const PROVISIONAL_ACCOUNTS_NOT_ALLOWED: u32 = 530000;

/// 530001: the ID token has expired; get a new one from the identity
/// provider.
pub const ID_TOKEN_EXPIRED: u32 = 530001;

/// 530002: the issuer in the ID token is not the configured one.
pub const ID_TOKEN_ISSUER_MISMATCH: u32 = 530002;

/// 530003: the audience in the ID token is not the one of the OIDC
/// configuration.
pub const ID_TOKEN_AUDIENCE_MISMATCH: u32 = 530003;

/// 530004: the ID token was issued more than a week ago; get a new one from
/// the identity provider.
pub const ID_TOKEN_TOO_OLD: u32 = 530004;

/// 530006: Discord could not make a unique username in time; try again.
pub const USERNAME_GENERATION_FAILED: u32 = 530006;

/// 530007: the client secret is not valid.
pub const INVALID_CLIENT_SECRET: u32 = 530007;

#[cfg(test)]
mod tests {
    /// Each constant stands behind the number its docs start with, and the
    /// numbers go up, so none is there twice.
    #[test]
    fn docs_and_values_agree_and_go_up() {
        let mut documented = None;
        let mut last = None;
        let mut count = 0;
        for line in include_str!("codes.rs").lines() {
            let number = |text: &str| text.parse::<u32>().ok();
            if let Some(doc) = line.strip_prefix("/// ") {
                documented =
                    documented.or_else(|| doc.split_once(':').and_then(|(code, _)| number(code)));
            } else if let Some(constant) = line.strip_prefix("pub const ") {
                let (name, value) = constant.split_once(": u32 = ").unwrap();
                let value = number(value.trim_end_matches(';'));
                assert!(value.is_some(), "{name} has no number");
                assert_eq!(documented.take(), value, "{name}: docs and value differ");
                assert!(last < value, "{name} is out of order or doubled");
                last = value;
                count += 1;
            }
        }
        // discord: developers/topics/opcodes-and-status-codes.mdx, "JSON
        // Error Codes": the number of rows of the table.
        assert_eq!(count, 246);
    }
}

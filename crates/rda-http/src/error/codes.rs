//! Named JSON error codes: the `code` Discord sends in the body of a
//! failed request, as [`HttpError::code`](super::HttpError::code) returns
//! it.
//!
//! Compare a code against these constants rather than against bare
//! numbers, so the intent is visible where the error is handled. Only the
//! codes a bot commonly reacts to are named here; Discord's full list
//! (`opcodes-and-status-codes`, "JSON Error Codes") has many more, and
//! every code still arrives as a number.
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

/// 10003: the channel does not exist, or the bot cannot see it.
pub const UNKNOWN_CHANNEL: u32 = 10003;

/// 10004: the guild does not exist, or the bot is not in it.
pub const UNKNOWN_GUILD: u32 = 10004;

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

/// 10011: the role does not exist in the guild.
pub const UNKNOWN_ROLE: u32 = 10011;

/// 10013: the user does not exist.
pub const UNKNOWN_USER: u32 = 10013;

/// 10014: the emoji does not exist, or the bot cannot use it.
pub const UNKNOWN_EMOJI: u32 = 10014;

/// 10015: the webhook does not exist, for example because it was
/// deleted.
pub const UNKNOWN_WEBHOOK: u32 = 10015;

/// 10026: the user is not banned from the guild.
pub const UNKNOWN_BAN: u32 = 10026;

/// 10029: the entitlement does not exist.
pub const UNKNOWN_ENTITLEMENT: u32 = 10029;

/// 10057: the guild template does not exist.
pub const UNKNOWN_GUILD_TEMPLATE: u32 = 10057;

/// 10060: the sticker does not exist.
pub const UNKNOWN_STICKER: u32 = 10060;

/// 10062: the interaction is unknown, usually because it was not
/// acknowledged within 3 seconds or its token expired.
pub const UNKNOWN_INTERACTION: u32 = 10062;

/// 10063: the application command does not exist.
pub const UNKNOWN_APPLICATION_COMMAND: u32 = 10063;

/// 10065: the user is not connected to voice in the guild.
pub const UNKNOWN_VOICE_STATE: u32 = 10065;

/// 10067: the stage channel has no running stage.
pub const UNKNOWN_STAGE_INSTANCE: u32 = 10067;

/// 10070: the scheduled event does not exist.
pub const UNKNOWN_GUILD_SCHEDULED_EVENT: u32 = 10070;

/// 10087: the forum tag does not exist.
pub const UNKNOWN_TAG: u32 = 10087;

/// 20001: bots cannot use this endpoint.
pub const BOTS_CANNOT_USE_ENDPOINT: u32 = 20001;

/// 20016: the channel's slowmode rate limit blocked the action.
pub const SLOWMODE_RATE_LIMIT: u32 = 20016;

/// 20028: the channel's write rate limit was hit.
pub const CHANNEL_WRITE_RATE_LIMIT: u32 = 20028;

/// 30003: the channel has the maximum number of pinned messages.
pub const MAX_PINS: u32 = 30003;

/// 30005: the guild has the maximum number of roles.
pub const MAX_GUILD_ROLES: u32 = 30005;

/// 30007: the channel has the maximum number of webhooks.
pub const MAX_WEBHOOKS: u32 = 30007;

/// 30010: the message has the maximum number of reactions.
pub const MAX_REACTIONS: u32 = 30010;

/// 30013: the guild has the maximum number of channels.
pub const MAX_GUILD_CHANNELS: u32 = 30013;

/// 30032: the application has the maximum number of commands.
pub const MAX_APPLICATION_COMMANDS: u32 = 30032;

/// 30034: the application created too many commands today (200 per
/// guild and day).
pub const MAX_DAILY_COMMAND_CREATES: u32 = 30034;

/// 30046: too many edits of messages older than one hour; try again
/// later.
pub const MAX_OLD_MESSAGE_EDITS: u32 = 30046;

/// 40001: unauthorized; the token is not valid.
pub const UNAUTHORIZED: u32 = 40001;

/// 40005: the request body is too large, usually an attachment.
pub const REQUEST_ENTITY_TOO_LARGE: u32 = 40005;

/// 40060: the interaction has already been acknowledged.
pub const INTERACTION_ALREADY_ACKNOWLEDGED: u32 = 40060;

/// 40333: Cloudflare blocks the request, often because of a wrong User
/// Agent, for example one set by a proxy.
pub const CLOUDFLARE_BLOCKED: u32 = 40333;

/// 50001: missing access; the bot cannot see the channel or resource at
/// all (often the View Channel permission is missing).
pub const MISSING_ACCESS: u32 = 50001;

/// 50003: the action cannot be done in a DM channel.
pub const CANNOT_EXECUTE_IN_DM: u32 = 50003;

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

/// 50013: the bot lacks a permission the action needs, or the target
/// is at or above the bot's highest role.
pub const MISSING_PERMISSIONS: u32 = 50013;

/// 50021: the action cannot be done on a system message.
pub const CANNOT_EXECUTE_ON_SYSTEM_MESSAGE: u32 = 50021;

/// 50024: the action cannot be done on this channel type.
pub const CANNOT_EXECUTE_ON_CHANNEL_TYPE: u32 = 50024;

/// 50027: the webhook token is not valid.
pub const INVALID_WEBHOOK_TOKEN: u32 = 50027;

/// 50028: the role is not valid.
pub const INVALID_ROLE: u32 = 50028;

/// 50034: a message is too old to be bulk deleted (older than two
/// weeks).
pub const MESSAGE_TOO_OLD_TO_BULK_DELETE: u32 = 50034;

/// 50035: the form body is not valid; the response lists the fields.
pub const INVALID_FORM_BODY: u32 = 50035;

/// 50045: an uploaded file is larger than the guild's or the default
/// limit.
pub const FILE_TOO_LARGE: u32 = 50045;

/// 50083: the thread is archived.
pub const THREAD_ARCHIVED: u32 = 50083;

/// 50101: the guild needs more boosts for this.
pub const GUILD_NEEDS_MORE_BOOSTS: u32 = 50101;

/// 50278: no direct message can be sent because the user shares no guild
/// with the bot. See also [`CANNOT_SEND_TO_USER`], the answer when the
/// user does not accept the bot's messages.
pub const NO_MUTUAL_GUILDS: u32 = 50278;

/// 110000: the search index is not ready yet; try again later.
pub const INDEX_NOT_AVAILABLE: u32 = 110000;

/// 160002: a reply needs the Read Message History permission.
pub const CANNOT_REPLY_WITHOUT_READ_HISTORY: u32 = 160002;

/// 160004: a thread has already been created for this message.
pub const THREAD_ALREADY_CREATED: u32 = 160004;

/// 160005: the thread is locked.
pub const THREAD_LOCKED: u32 = 160005;

/// 160014: a message whose content the bot cannot read cannot be
/// forwarded.
pub const CANNOT_FORWARD_UNREADABLE: u32 = 160014;

/// 200000: the message was blocked by automatic moderation.
pub const BLOCKED_BY_AUTOMOD: u32 = 200000;

/// 520001: the poll has expired.
pub const POLL_EXPIRED: u32 = 520001;

//! The texts RDA itself shows users, and how to translate them.
//!
//! When the framework refuses an interaction or a handler fails, RDA
//! answers the user with a short text: a cooldown, a missing permission,
//! a generic "something went wrong". Each text has a Fluent message key
//! starting with `rda-`. Define a key in your translation files (see
//! [`ClientBuilder::locales`],
//! feature `i18n`) and RDA shows your text in the user's language.
//! Without it, RDA's built-in text is shown: German for users with the
//! `de` locale, English for everyone else.
//!
//! | Key | Variables | Built-in English |
//! |---|---|---|
//! | `rda-cooldown` | `$seconds`, `$minutes` (rounded up) | Slow down! You can use this again in 5 seconds. |
//! | `rda-missing-user-permissions` | `$permissions` (names), `$count` | You need the Ban Members permission to use this command. |
//! | `rda-missing-bot-permissions` | `$permissions` (names), `$count` | I need the Manage Roles permission here to do that. |
//! | `rda-something-went-wrong` | `$reference` | Something went wrong (ref `1a2b3c`). |
//! | `rda-not-available` | | This isn't available right now. |
//! | `rda-temporarily-unavailable` | | This is temporarily unavailable. Please try again later. |
//! | `rda-guild-only` | | This only works in a server. |
//! | `rda-dm-only` | | This only works in DMs. |
//! | `rda-not-in-voice` | | You are not in a voice channel. |
//! | `rda-nothing-chosen` | | Choose something first. |
//! | `rda-field-invalid` | `$field` (its label), `$input`, `$expected` (in English) | Days: `many` is not a non-negative integer. |
//! | `rda-not-a-member` | | This user is not in this server. |
//! | `rda-invalid-duration` | `$option` (the option's name) | `length` is not a duration such as `10m`, `2h` or `1h30m`. |
//! | `rda-invalid-time-zone` | `$option` (the option's name) | `zone` is not a time zone such as `Europe/Berlin`. |
//! | `rda-invalid-emoji` | `$option` (the option's name) | `symbol` is not an emoji. |
//! | `rda-invalid-custom-emoji` | `$option` (the option's name) | `symbol` is not a server's own emoji. |
//! | `rda-invalid-time` | `$option` (the option's name) | `start` is not a time such as `<t:1766700000>`. |
//! | `rda-invalid-color` | `$option` (the option's name) | `color` is not a color such as `#5865F2` or `blue`. |
//! | `rda-invalid-invite` | `$option` (the option's name) | `invite` is not an invite such as `https://discord.gg/abc`. |
//! | `rda-already-running` | | This is already running here. Try again when it finishes. |
//! | `rda-handling-failed` | | Something went wrong while handling this. |
//! | `rda-nothing-to-show` | | Done, but there was nothing to show. |
//! | `rda-needs-interaction` | | This only works with the slash command. |
//! | `rda-command-denied` | | This server does not let you use this command here. |
//! | `rda-owners-only` | | Only the bot's owners can use this. |
//! | `rda-missing-role` | `$count` (accepted roles) | You don't have the role needed to use this. |
//! | `rda-premium-required` | | This is a premium feature. |
//! | `rda-plugin-disabled` | | This feature is turned off in this server. |
//! | `rda-role-unknown` | | This role no longer exists. |
//! | `rda-role-managed` | `$role` (a mention) | @Booster is given by Discord or by an app. Choose another role. |
//! | `rda-role-above-bot` | `$role` | @Mod is not below my highest role. Move my role above it in the server settings. |
//! | `rda-role-above-user` | `$role` | @Mod is not below your highest role. |
//! | `rda-role-grants-more` | `$role`, `$permissions` | @Mod has permissions you do not have yourself: Ban Members. |
//! | `rda-target-is-you` | | You cannot do that to yourself. |
//! | `rda-target-is-bot` | | I cannot do that to myself. |
//! | `rda-target-is-owner` | | Nobody can do that to the owner of the server. |
//! | `rda-target-is-administrator` | `$member` (a mention) | @Ada is an administrator, whom nobody can time out. |
//! | `rda-target-above-bot` | `$member` | The highest role of @Ada is not below mine. Move my role above it in the server settings. |
//! | `rda-target-above-user` | `$member` | The highest role of @Ada is not below yours. |
//! | `rda-channel-unknown` | | This channel is not in this server. |
//! | `rda-channel-bot-lacks` | `$channel` (a mention), `$permissions` | I am missing permissions in #news: Send Messages. |
//! | `rda-channel-user-lacks` | `$channel`, `$permissions` | You are missing permissions in #news yourself: Send Messages. |
//! | `rda-permissions-unknown` | | The server is not loaded yet; try again in a moment. |
//! | `rda-view-expired` | | This menu expired. |
//! | `rda-command-reserved` | `$command` | \``ban`\` is a command of the bot; choose another name. |
//! | `rda-view-busy` | | Someone else is filling in a form here. Try again in a moment. |
//! | `rda-view-waits` | | This menu waits for an answer first. Try again in a moment. |
//! | `rda-view-changed` | | This menu changed in the meantime. Please try again. |
//! | `rda-component-invalid` | | This button is no longer valid. |
//! | `rda-command-changed` | | This command was changed. Please try again in a moment. |
//! | `rda-form-outdated` | | This form is out of date. Please open it again. |
//! | `rda-not-yours` | | This menu isn't yours. |
//! | `rda-confirm-yes` | | Yes |
//! | `rda-confirm-no` | | No |
//! | `rda-confirm-timeout` | | No answer in time. |
//! | `rda-page-first` | | First |
//! | `rda-page-previous` | | Back |
//! | `rda-page-indicator` | `$page`, `$pages` | Page 1 of 3 |
//! | `rda-page-next` | | Next |
//! | `rda-page-last` | | Last |
//! | `rda-page-number` | `$pages` | Page number (1 to 10) |
//! | `rda-argument-missing` | `$number`, `$expected` (in English) | Argument 2: missing an integer. |
//! | `rda-argument-invalid` | `$number`, `$expected` (in English), `$input` | Argument 2: expected an integer, got `x`. |
//! | `rda-argument-extra` | `$number`, `$input` | Argument 3: unexpected extra text `x`; remove it, or quote text that contains spaces. |
//! | `rda-arguments-unreadable` | | The quote " is never closed; add the closing quote. |
//! | `rda-argument-not-found` | `$number`, `$input` | Argument 1: there is no role with the ID `5` here. |
//! | `rda-argument-ambiguous` | `$number`, `$input`, `$count` | Argument 1: 2 members are named `sam`; use a mention or an ID. |
//! | `rda-argument-wrong-channel` | `$number`, `$channel` (a mention), `$expected` (in English) | Argument 1: #lounge is not a text channel. |
//! | `rda-message-elsewhere` | `$label` (what was given, in English) | Option `target`: that message is not in this server; link a message from here. |
//! | `rda-message-unchecked` | `$label`, `$channel` (a mention) | Argument 1: I can't check that you may read #staff right now; try a message from this channel. |
//! | `rda-message-unreadable` | `$label`, `$channel` | Argument 1: you can't read messages in #staff. |
//! | `rda-message-unknown` | `$label`, `$channel`, `$input` | Argument 1: there is no message with the ID `5` in #general. |
//! | `rda-message-forbidden` | `$label`, `$channel` | Argument 1: I can't read messages in #staff; I need the View Channel and Read Message History permissions there. |
//! | `rda-option-not-a-message` | `$option` | `target` is not a message link or ID: `hello`. |
//! | `rda-option-not-a-member` | `$option` | `user` is not a member of this server. |
//! | `rda-option-no-code` | `$option` | `source` is empty; give some code. |
//! | `rda-option-not-pairs` | `$option` | `style` is not a list of key=value pairs such as `color=red title="Release notes"`. |
//! | `rda-option-file-type` | `$option`, `$types` (such as `image, .zip`) | `file` must be an image or a .zip file. |
//! | `rda-flag-repeated` | `$flag` | Use `--days` only once. |
//! | `rda-flag-needs-value` | `$flag` | `--days` needs a value after it, such as `--days value`. |
//! | `rda-flag-invalid` | `$flag` | `--days`: expected an integer, got `x`. |
//! | `rda-value-too-small` | `$option`, `$min` | `sides` must be at least 2. |
//! | `rda-value-too-large` | `$option`, `$max` | `sides` must be at most 100. |
//! | `rda-value-too-short` | `$option`, `$min` | `name` must be at least 2 characters long. |
//! | `rda-value-too-long` | `$option`, `$max` | `name` must be at most 20 characters long. |
//! | `rda-value-not-a-choice` | `$option`, `$choices` | `color` must be one of: `red`, `green`. |
//! | `rda-choose-subcommand` | `$names` | Choose a subcommand: `add`, `list`. |
//!
//! The texts of the ready-made commands have `rda-help-`, `rda-ping-`,
//! `rda-register-` and `rda-servers-` keys, listed in `rda::builtins`.
//!
//! A user error's text is shown after `❌ `, which is not part of the
//! translation. Permission names stay in English in every language.
//!
//! ```ftl
//! # locales/de/rda.ftl
//! rda-cooldown = { $seconds ->
//!     [one] Langsam! Du kannst das in einer Sekunde wieder benutzen.
//!    *[other] Langsam! Du kannst das in { $seconds } Sekunden wieder benutzen.
//! }
//! ```
//!
//! The [`i18n!`] macro generates no structs for `rda-` keys,
//! and `rda i18n check` does not report them as unknown when only some
//! locales define them.
//!
#![cfg_attr(
    all(feature = "i18n", feature = "gateway"),
    doc = "[`ClientBuilder::locales`]: crate::client::ClientBuilder::locales"
)]
#![cfg_attr(
    not(all(feature = "i18n", feature = "gateway")),
    doc = "[`ClientBuilder::locales`]: crate#feature-flags"
)]
//!
#![cfg_attr(feature = "i18n", doc = "[`i18n!`]: crate::i18n!")]
#![cfg_attr(not(feature = "i18n"), doc = "[`i18n!`]: crate#feature-flags")]

#[cfg(feature = "framework")]
use rda_model::raw::RawValue;
use rda_model::user::Locale;

#[cfg(feature = "framework")]
use crate::interaction::ctx::States;

/// The key of the cooldown text.
pub const COOLDOWN: &str = "rda-cooldown";
/// The key of the text for a user lacking a command's `user_permissions`.
pub const MISSING_USER_PERMISSIONS: &str = "rda-missing-user-permissions";
/// The key of the text for the bot lacking a command's `bot_permissions`.
pub const MISSING_BOT_PERMISSIONS: &str = "rda-missing-bot-permissions";
/// The key of the generic text for an internal error.
pub const SOMETHING_WENT_WRONG: &str = "rda-something-went-wrong";
/// The key of the text for an interaction no handler is registered for.
pub const NOT_AVAILABLE: &str = "rda-not-available";
/// The key of the text for a handler switched off after repeated panics.
pub const TEMPORARILY_UNAVAILABLE: &str = "rda-temporarily-unavailable";
/// The key of the text for a server-only feature used outside a server.
pub const GUILD_ONLY: &str = "rda-guild-only";
/// The key of the text for a command that only works in DMs, used from a
/// server.
pub const DM_ONLY: &str = "rda-dm-only";
/// The key of the text for a duration option whose text does not parse
/// (see the `SlashOption` implementation for `Duration`), with the
/// variable `$option`, the option's name.
pub const INVALID_DURATION: &str = "rda-invalid-duration";
/// The key of the text for an option that takes a time zone and got other
/// text, with the variable `$option`, its name.
pub const INVALID_TIME_ZONE: &str = "rda-invalid-time-zone";
/// The key of the text for an option or a form field that takes an emoji and
/// got other text, with the variable `$option`, its name.
pub const INVALID_EMOJI: &str = "rda-invalid-emoji";
/// The key of the text for an option that takes the ID of a custom emoji and
/// got other text, with the variable `$option`, its name.
pub const INVALID_CUSTOM_EMOJI: &str = "rda-invalid-custom-emoji";
/// The key of the text for an option that takes a time (`<t:..>`) and got
/// other text, with the variable `$option`, its name.
pub const INVALID_TIME: &str = "rda-invalid-time";
/// The key of the text for an option that takes a color and got other text,
/// with the variable `$option`, its name.
pub const INVALID_COLOR: &str = "rda-invalid-color";
/// The key of the text for an option that takes an invite and got other
/// text, with the variable `$option`, its name.
pub const INVALID_INVITE: &str = "rda-invalid-invite";
/// The key of the text for a form field whose text is not what the field
/// takes, such as a number, with the variables `$field`, `$input`,
/// `$expected`.
pub const FIELD_INVALID: &str = "rda-field-invalid";
/// The key of the text for a menu command that needs a member, used on
/// someone who is not in the server.
pub const NOT_A_MEMBER: &str = "rda-not-a-member";
/// The key of the text for a command that needs the user in a voice
/// channel (`Ctx::voice_channel`) used by someone who is not in one.
pub const NOT_IN_VOICE: &str = "rda-not-in-voice";
/// The key of the text for a select menu used without choosing anything,
/// where the handler needs a value (`SelectedOne`).
pub const NOTHING_CHOSEN: &str = "rda-nothing-chosen";
/// The key of the text for a command whose concurrency limit is reached.
pub const ALREADY_RUNNING: &str = "rda-already-running";
/// The key of the text for an `owners_only` command used by someone else.
pub const OWNERS_ONLY: &str = "rda-owners-only";
/// The key of the text for a member without a role a
/// role check (`rda::interaction::checks`) requires, with the variable
/// `$count`, the number of roles that would have been accepted.
pub const MISSING_ROLE: &str = "rda-missing-role";
/// The key of the text for a `requires_sku` command used without the
/// entitlement.
pub const PREMIUM_REQUIRED: &str = "rda-premium-required";
/// The key of the text for a command of a plugin turned off in the guild.
pub const PLUGIN_DISABLED: &str = "rda-plugin-disabled";
/// The key of the text for a chosen role that no longer exists.
pub const ROLE_UNKNOWN: &str = "rda-role-unknown";
/// The key of the text for a chosen role that nobody can hand out.
pub const ROLE_MANAGED: &str = "rda-role-managed";
/// The key of the text for a chosen role that is not below the bot's.
pub const ROLE_ABOVE_BOT: &str = "rda-role-above-bot";
/// The key of the text for a chosen role that is not below the user's.
pub const ROLE_ABOVE_USER: &str = "rda-role-above-user";
/// The key of the text for a chosen role with permissions the user lacks.
pub const ROLE_GRANTS_MORE: &str = "rda-role-grants-more";
/// The key of the text for a moderation command used on oneself.
pub const TARGET_IS_YOU: &str = "rda-target-is-you";
/// The key of the text for a moderation command used on the bot.
pub const TARGET_IS_BOT: &str = "rda-target-is-bot";
/// The key of the text for a moderation command used on the server's owner.
pub const TARGET_IS_OWNER: &str = "rda-target-is-owner";
/// The key of the text for a timeout of an administrator.
pub const TARGET_IS_ADMINISTRATOR: &str = "rda-target-is-administrator";
/// The key of the text for a member whose highest role is not below the
/// bot's.
pub const TARGET_ABOVE_BOT: &str = "rda-target-above-bot";
/// The key of the text for a member whose highest role is not below the
/// user's.
pub const TARGET_ABOVE_USER: &str = "rda-target-above-user";
/// The key of the text for a chosen channel that is not in the server.
pub const CHANNEL_UNKNOWN: &str = "rda-channel-unknown";
/// The key of the text for a chosen channel where the bot lacks a permission.
pub const CHANNEL_BOT_LACKS: &str = "rda-channel-bot-lacks";
/// The key of the text for a chosen channel where the member who chose it
/// lacks a permission.
pub const CHANNEL_USER_LACKS: &str = "rda-channel-user-lacks";
/// The key of the text for a permission or role hierarchy question the
/// cache cannot answer yet (the guild, the bot's membership or a role is
/// not loaded), shown for `ErrorKind::PermissionsUnknown`.
pub const PERMISSIONS_UNKNOWN: &str = "rda-permissions-unknown";
/// The key of the text for a handler that panicked or timed out before
/// answering.
pub const HANDLING_FAILED: &str = "rda-handling-failed";
/// The key of the note for a handler that returned without answering.
pub const NOTHING_TO_SHOW: &str = "rda-nothing-to-show";
/// The key of the text for a View clicked by someone it does not belong
/// to.
pub const NOT_YOURS: &str = "rda-not-yours";
/// The key of the text for a click on a View that no longer exists.
pub const VIEW_EXPIRED: &str = "rda-view-expired";
/// The key of the text for a click on a View while another user fills in a
/// form one of its actions opened.
pub const VIEW_BUSY: &str = "rda-view-busy";
/// The key of the text for a click on a View while one of its actions waits
/// for a click or a message, such as the answer to a question it asked.
pub const VIEW_WAITS: &str = "rda-view-waits";
/// The key of the text for a click on a persistent View whose saved state
/// somebody else changed while the action ran, so its change was not kept.
pub const VIEW_CHANGED: &str = "rda-view-changed";
/// The key of the text when a server's own command would take the name of
/// one of the bot's; `command` is the name.
pub const COMMAND_RESERVED: &str = "rda-command-reserved";
/// The key of the text for something only an interaction can do, asked of
/// a prefix command.
pub const NEEDS_INTERACTION: &str = "rda-needs-interaction";
/// The key of the text when a server denies the bot's commands to a member
/// or in a channel, for a command that is used from messages only.
pub const COMMAND_DENIED: &str = "rda-command-denied";
/// The key of the text for a click on a component whose signed custom ID
/// does not verify (altered, made up, or signed with a retired key).
pub const COMPONENT_INVALID: &str = "rda-component-invalid";
/// The key of the text for a submitted form that was opened before one of
/// its inputs was added.
pub const FORM_OUTDATED: &str = "rda-form-outdated";
/// A command that arrived with a subcommand or options the running code does
/// not have, because its definition changed. The error is logged as one of
/// the bot.
pub const COMMAND_CHANGED: &str = "rda-command-changed";
/// The key of the text for an argument a prefix command needs that is not
/// there, with the variables `$number`, `$expected`.
pub const ARGUMENT_MISSING: &str = "rda-argument-missing";
/// The key of the text for an argument of a prefix command that has the
/// wrong form or range, with the variables `$number`, `$expected`,
/// `$input`.
pub const ARGUMENT_INVALID: &str = "rda-argument-invalid";
/// The key of the text for text after the last argument of a prefix
/// command, with the variables `$number`, `$input`.
pub const ARGUMENT_EXTRA: &str = "rda-argument-extra";
/// The key of the text for a prefix command whose text cannot be split into
/// arguments: an unclosed quote, or too long.
pub const ARGUMENTS_UNREADABLE: &str = "rda-arguments-unreadable";
/// The key of the text for an argument of a prefix command naming a user,
/// member, role or channel that does not exist, with the variables `$number`,
/// `$input`.
pub const ARGUMENT_NOT_FOUND: &str = "rda-argument-not-found";
/// The key of the text for an argument of a prefix command naming several
/// users, members, roles or channels, with the variables `$number`, `$input`,
/// `$count`.
pub const ARGUMENT_AMBIGUOUS: &str = "rda-argument-ambiguous";
/// The key of the text for an argument of a prefix command that is a channel
/// of another type, with the variables `$number`, `$channel` (a mention),
/// `$expected`.
pub const ARGUMENT_WRONG_CHANNEL: &str = "rda-argument-wrong-channel";
/// The key of the text for a message of another server, with the variable `$label`.
pub const MESSAGE_ELSEWHERE: &str = "rda-message-elsewhere";
/// The key of the text for a message in a channel whose permissions are not
/// known, with the variables `$label`, `$channel`.
pub const MESSAGE_UNCHECKED: &str = "rda-message-unchecked";
/// The key of the text for a message the user may not read, with the variables
/// `$label`, `$channel`.
pub const MESSAGE_UNREADABLE: &str = "rda-message-unreadable";
/// The key of the text for a message that does not exist, with the variables
/// `$label`, `$channel`, `$input`.
pub const MESSAGE_UNKNOWN: &str = "rda-message-unknown";
/// The key of the text for a message the bot may not read, with the variables
/// `$label`, `$channel`.
pub const MESSAGE_FORBIDDEN: &str = "rda-message-forbidden";
/// The key of the text for an option that is no message link or ID, with the
/// variable `$option`.
pub const OPTION_NOT_A_MESSAGE: &str = "rda-option-not-a-message";
/// The key of the text for an option naming a user who is not in the server,
/// with the variable `$option`.
pub const OPTION_NOT_A_MEMBER: &str = "rda-option-not-a-member";
/// The key of the text for an empty code option, with the variable `$option`.
pub const OPTION_NO_CODE: &str = "rda-option-no-code";
/// The key of the text for an option that is no list of `key=value` pairs, with
/// the variable `$option`.
pub const OPTION_NOT_PAIRS: &str = "rda-option-not-pairs";
/// The key of the text for a file of a type the option does not take, with the
/// variables `$option`, `$types`.
pub const OPTION_FILE_TYPE: &str = "rda-option-file-type";
/// The key of the text for a flag given twice to a prefix command, with the
/// variable `$flag`.
pub const FLAG_REPEATED: &str = "rda-flag-repeated";
/// The key of the text for a flag of a prefix command without its value,
/// with the variable `$flag`.
pub const FLAG_NEEDS_VALUE: &str = "rda-flag-needs-value";
/// The key of the text for a flag of a prefix command whose value has the
/// wrong form, with the variable `$flag`.
pub const FLAG_INVALID: &str = "rda-flag-invalid";
/// The key of the text for an option of a prefix command below its `min`,
/// with the variables `$option`, `$min`.
pub const VALUE_TOO_SMALL: &str = "rda-value-too-small";
/// The key of the text for an option of a prefix command above its `max`,
/// with the variables `$option`, `$max`.
pub const VALUE_TOO_LARGE: &str = "rda-value-too-large";
/// The key of the text for an option of a prefix command shorter than its
/// `min_length`, with the variables `$option`, `$min`.
pub const VALUE_TOO_SHORT: &str = "rda-value-too-short";
/// The key of the text for an option of a prefix command longer than its
/// `max_length`, with the variables `$option`, `$max`.
pub const VALUE_TOO_LONG: &str = "rda-value-too-long";
/// The key of the text for an option of a prefix command that is none of its
/// `choices`, with the variables `$option`, `$choices` (each in backticks,
/// separated by commas).
pub const VALUE_NOT_A_CHOICE: &str = "rda-value-not-a-choice";
/// The key of the text for a command group used as a prefix command without
/// a subcommand, with the variable `$names`.
pub const CHOOSE_SUBCOMMAND: &str = "rda-choose-subcommand";
/// The key of the label of the button that answers a confirmation with
/// yes.
pub const CONFIRM_YES: &str = "rda-confirm-yes";
/// The key of the label of the button that answers a confirmation with
/// no.
pub const CONFIRM_NO: &str = "rda-confirm-no";
/// The key of the note added to a confirmation nobody answered in time.
pub const CONFIRM_TIMEOUT: &str = "rda-confirm-timeout";
/// The key of the label of the button that shows a paginated message's
/// first page.
pub const PAGE_FIRST: &str = "rda-page-first";
/// The key of the label of the button that shows the page before.
pub const PAGE_PREVIOUS: &str = "rda-page-previous";
/// The key of the label of the disabled button that shows which page is
/// shown, with the variables `$page` (counted from 1) and `$pages`.
pub const PAGE_INDICATOR: &str = "rda-page-indicator";
/// The key of the label of the button that shows the next page.
pub const PAGE_NEXT: &str = "rda-page-next";
/// The key of the label of the button that shows the last page.
pub const PAGE_LAST: &str = "rda-page-last";
/// The key of the label of the field that takes the number of the page to go
/// to, with the variable `$pages` (see `Paginator::jump`). Up to 45
/// characters.
pub const PAGE_NUMBER: &str = "rda-page-number";

/// A value for a variable of a framework text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Value {
    Text(String),
    Number(u64),
    /// A number that is not a whole count (from an app's own message).
    #[cfg_attr(not(feature = "i18n"), allow(dead_code))]
    Float(f64),
}

/// A framework text: its key and variables, translated when shown.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Text {
    pub(crate) key: &'static str,
    pub(crate) args: Vec<(&'static str, Value)>,
}

impl Text {
    /// The text of `message`, an app's own typed message.
    #[cfg(feature = "i18n")]
    pub(crate) fn from_message<M: crate::i18n::Message>(message: &M) -> Self {
        let args = message
            .args()
            .into_iter()
            .map(|(name, arg)| {
                let value = match arg {
                    crate::i18n::Arg::Text(text) => Value::Text(text.into_owned()),
                    crate::i18n::Arg::Number(number) => Value::Float(number),
                };
                (name, value)
            })
            .collect();
        Self { key: M::KEY, args }
    }

    /// The variables as Fluent arguments.
    #[cfg(feature = "i18n")]
    fn fluent_args(&self) -> Vec<(&'static str, crate::i18n::Arg<'_>)> {
        self.args
            .iter()
            .map(|(name, value)| {
                let value = match value {
                    Value::Text(text) => crate::i18n::Arg::from(text.as_str()),
                    Value::Number(number) => crate::i18n::Arg::from(*number),
                    Value::Float(number) => crate::i18n::Arg::Number(*number),
                };
                (*name, value)
            })
            .collect()
    }
}

/// Picks the text to show one interaction's user: the translation of a
/// framework text in the user's language when the client's translations
/// have it, otherwise the built-in English. Cheap to clone.
#[derive(Clone, Debug, Default)]
// Used by the interaction framework (feature `framework`).
#[cfg_attr(not(feature = "framework"), allow(dead_code))]
pub(crate) struct Translator {
    #[cfg(feature = "i18n")]
    locales: Option<std::sync::Arc<crate::i18n::Locales>>,
    locale: Option<Locale>,
}

// Used by the interaction framework (feature `framework`).
#[cfg_attr(not(feature = "framework"), allow(dead_code))]
impl Translator {
    /// The translator for an interaction with `payload`, using the
    /// translations in `states` (absent without `ClientBuilder::locales`).
    #[cfg(feature = "framework")]
    pub(crate) fn new(states: &States, payload: &RawValue) -> Self {
        #[cfg(not(feature = "i18n"))]
        let _ = states;
        Self {
            #[cfg(feature = "i18n")]
            locales: states
                .get::<crate::i18n::Locales>()
                .ok()
                .map(crate::interaction::ctx::State::into_inner),
            locale: payload
                .get("locale")
                .and_then(RawValue::as_str)
                .map(Locale::from),
        }
    }

    /// The translator for a use without a user locale (a prefix
    /// command): the client's default locale, else the built-in English.
    #[cfg(feature = "framework")]
    pub(crate) fn without_locale(states: &States) -> Self {
        #[cfg(not(feature = "i18n"))]
        let _ = states;
        Self {
            #[cfg(feature = "i18n")]
            locales: states
                .get::<crate::i18n::Locales>()
                .ok()
                .map(crate::interaction::ctx::State::into_inner),
            locale: None,
        }
    }

    /// The text of an app's own message (see `Error::user_t`): its
    /// translation in the user's language, else in the default locale,
    /// else its key.
    pub(crate) fn show_app(&self, text: &Text) -> String {
        #[cfg(feature = "i18n")]
        if let Some(locales) = &self.locales {
            let args = text.fluent_args();
            return locales.message(self.locale.as_ref(), text.key, &args);
        }
        text.key.to_owned()
    }

    /// The text of one of RDA's own messages, in this order: the app's
    /// translation in the user's language (or a related one), the app's
    /// text in its default locale, RDA's built-in translation for the
    /// user's language, and finally `english`.
    ///
    /// An app that overrides a text in its default locale thus answers
    /// with that text even where RDA ships a built-in translation, so the
    /// bot does not mix its own wording with RDA's.
    pub(crate) fn show(&self, text: &Text, english: impl FnOnce() -> String) -> String {
        #[cfg(feature = "i18n")]
        if let Some(locales) = &self.locales {
            let args: Vec<_> = text
                .args
                .iter()
                .map(|(name, value)| {
                    let value = match value {
                        Value::Text(text) => crate::i18n::Arg::from(text.as_str()),
                        Value::Number(number) => crate::i18n::Arg::from(*number),
                        Value::Float(number) => crate::i18n::Arg::Number(*number),
                    };
                    (*name, value)
                })
                .collect();
            if let Some(translated) = locales.find(self.locale.as_ref(), text.key, &args) {
                return translated;
            }
        }
        if let Some(builtin) = self
            .locale
            .as_ref()
            .and_then(|locale| builtin(locale, text))
        {
            return builtin;
        }
        english()
    }

    /// The translation of the text `key` without variables, or `english`.
    pub(crate) fn show_key(&self, key: &'static str, english: &str) -> String {
        self.show(
            &Text {
                key,
                args: Vec::new(),
            },
            || english.to_owned(),
        )
    }
}

/// RDA's built-in translation of `text` for `locale`, if it has one.
// Used by the interaction framework (feature `framework`).
#[cfg_attr(not(feature = "framework"), allow(dead_code))]
fn builtin(locale: &Locale, text: &Text) -> Option<String> {
    match locale {
        Locale::De => german(text),
        _ => None,
    }
}

// Used by the interaction framework (feature `framework`).
#[cfg_attr(not(feature = "framework"), allow(dead_code))]
fn number(text: &Text, name: &str) -> u64 {
    text.args
        .iter()
        .find_map(|(key, value)| match value {
            Value::Number(number) if *key == name => Some(*number),
            _ => None,
        })
        .unwrap_or(0)
}

fn words<'t>(text: &'t Text, name: &str) -> &'t str {
    text.args
        .iter()
        .find_map(|(key, value)| match value {
            Value::Text(words) if *key == name => Some(words.as_str()),
            _ => None,
        })
        .unwrap_or("")
}

/// The German texts.
fn german(text: &Text) -> Option<String> {
    Some(match text.key {
        ARGUMENT_MISSING => format!("Argument {} fehlt.", number(text, "number")),
        ARGUMENT_INVALID => format!(
            "Argument {}: `{}` passt hier nicht.",
            number(text, "number"),
            words(text, "input")
        ),
        ARGUMENT_EXTRA => format!(
            "Argument {}: `{}` ist zu viel. Entferne es, oder setze Text mit Leerzeichen in \
             Anführungszeichen.",
            number(text, "number"),
            words(text, "input")
        ),
        ARGUMENTS_UNREADABLE => "Der Text nach dem Befehl ist zu lang, oder ein \
             Anführungszeichen wird nicht geschlossen."
            .to_owned(),
        ARGUMENT_NOT_FOUND => format!(
            "Argument {}: `{}` gibt es hier nicht.",
            number(text, "number"),
            words(text, "input")
        ),
        ARGUMENT_AMBIGUOUS => format!(
            "Argument {}: `{}` passt {} Mal. Benutze eine Erwähnung oder eine ID.",
            number(text, "number"),
            words(text, "input"),
            number(text, "count")
        ),
        ARGUMENT_WRONG_CHANNEL => format!(
            "Argument {}: {} ist nicht die richtige Art von Kanal.",
            number(text, "number"),
            words(text, "channel")
        ),
        MESSAGE_ELSEWHERE => {
            "Diese Nachricht ist nicht auf diesem Server. Verlinke eine von hier.".to_owned()
        }
        MESSAGE_UNCHECKED => format!(
            "Ich kann gerade nicht prüfen, ob du {} lesen darfst. Versuche es mit einer Nachricht \
             aus diesem Kanal.",
            words(text, "channel")
        ),
        MESSAGE_UNREADABLE => format!(
            "Du darfst die Nachrichten in {} nicht lesen.",
            words(text, "channel")
        ),
        MESSAGE_UNKNOWN => format!(
            "In {} gibt es keine Nachricht mit der ID `{}`.",
            words(text, "channel"),
            words(text, "input")
        ),
        MESSAGE_FORBIDDEN => format!(
            "Ich kann die Nachrichten in {0} nicht lesen. Dafür brauche ich dort die Rechte, den \
             Kanal und seinen Nachrichtenverlauf zu sehen.",
            words(text, "channel")
        ),
        OPTION_NOT_A_MESSAGE => format!(
            "`{}` ist weder der Link noch die ID einer Nachricht.",
            words(text, "option")
        ),
        OPTION_NOT_A_MEMBER => format!(
            "`{}`: Diese Person ist nicht auf diesem Server.",
            words(text, "option")
        ),
        OPTION_NO_CODE => format!("`{}` ist leer; es fehlt der Code.", words(text, "option")),
        OPTION_NOT_PAIRS => format!(
            "`{}` ist keine Liste von Paaren wie `farbe=rot titel=\"Neue Version\"`.",
            words(text, "option")
        ),
        OPTION_FILE_TYPE => {
            let types: Vec<&str> = words(text, "types")
                .split(", ")
                .map(|kind| match kind {
                    "image" => "Bild",
                    "video" => "Video",
                    "audio" => "Audio",
                    extension => extension,
                })
                .collect();
            format!(
                "`{}`: Erlaubt sind nur diese Dateien: {}.",
                words(text, "option"),
                types.join(", ")
            )
        }
        FLAG_REPEATED => format!("Benutze `--{}` nur einmal.", words(text, "flag")),
        FLAG_NEEDS_VALUE => format!("Nach `--{}` fehlt ein Wert.", words(text, "flag")),
        FLAG_INVALID => format!("Der Wert von `--{}` passt nicht.", words(text, "flag")),
        VALUE_TOO_SMALL => format!(
            "`{}` muss mindestens {} sein.",
            words(text, "option"),
            words(text, "min")
        ),
        VALUE_TOO_LARGE => format!(
            "`{}` darf höchstens {} sein.",
            words(text, "option"),
            words(text, "max")
        ),
        VALUE_TOO_SHORT => format!(
            "`{}` muss mindestens {} Zeichen lang sein.",
            words(text, "option"),
            number(text, "min")
        ),
        VALUE_TOO_LONG => format!(
            "`{}` darf höchstens {} Zeichen lang sein.",
            words(text, "option"),
            number(text, "max")
        ),
        VALUE_NOT_A_CHOICE => format!(
            "`{}` muss einer dieser Werte sein: {}.",
            words(text, "option"),
            words(text, "choices")
        ),
        CHOOSE_SUBCOMMAND => format!("Wähle einen Unterbefehl: {}.", words(text, "names")),
        COOLDOWN => {
            let seconds = number(text, "seconds");
            if seconds <= 1 {
                "Langsam! Du kannst das in einer Sekunde wieder benutzen.".to_owned()
            } else if seconds < 120 {
                format!("Langsam! Du kannst das in {seconds} Sekunden wieder benutzen.")
            } else {
                format!(
                    "Langsam! Du kannst das in {} Minuten wieder benutzen.",
                    number(text, "minutes")
                )
            }
        }
        MISSING_USER_PERMISSIONS => {
            let noun = if number(text, "count") == 1 {
                "die Berechtigung"
            } else {
                "die Berechtigungen"
            };
            format!(
                "Du brauchst {noun} {}, um diesen Befehl zu benutzen.",
                words(text, "permissions")
            )
        }
        MISSING_BOT_PERMISSIONS => {
            let (verb, noun) = if number(text, "count") == 1 {
                ("fehlt", "die Berechtigung")
            } else {
                ("fehlen", "die Berechtigungen")
            };
            format!("Mir {verb} hier {noun} {}.", words(text, "permissions"))
        }
        SOMETHING_WENT_WRONG => format!(
            "Etwas ist schiefgelaufen (Referenz `{}`).",
            words(text, "reference")
        ),
        NOT_AVAILABLE => "Das ist gerade nicht verfügbar.".to_owned(),
        GUILD_ONLY => "Das funktioniert nur auf einem Server.".to_owned(),
        DM_ONLY => "Das funktioniert nur in Direktnachrichten.".to_owned(),
        INVALID_EMOJI => format!("`{}` ist kein Emoji.", words(text, "option")),
        INVALID_CUSTOM_EMOJI => format!(
            "`{}` ist kein eigenes Emoji eines Servers.",
            words(text, "option")
        ),
        INVALID_TIME => format!(
            "`{}` ist kein Zeitpunkt wie `<t:1766700000>`.",
            words(text, "option")
        ),
        INVALID_COLOR => format!(
            "`{}` ist keine Farbe wie `#5865F2` oder `blue`.",
            words(text, "option")
        ),
        INVALID_INVITE => format!(
            "`{}` ist keine Einladung wie `https://discord.gg/abc`.",
            words(text, "option")
        ),
        FIELD_INVALID => format!(
            "{}: `{}` passt hier nicht.",
            words(text, "field"),
            words(text, "input")
        ),
        NOT_A_MEMBER => "Diese Person ist nicht auf diesem Server.".to_owned(),
        NOT_IN_VOICE => "Du bist in keinem Sprachkanal.".to_owned(),
        NOTHING_CHOSEN => "Wähle zuerst etwas aus.".to_owned(),
        INVALID_DURATION => format!(
            "`{}` ist keine Dauer wie `10m`, `2h` oder `1h30m`.",
            words(text, "option")
        ),
        INVALID_TIME_ZONE => format!(
            "`{}` ist keine Zeitzone wie `Europe/Berlin`.",
            words(text, "option")
        ),
        OWNERS_ONLY => "Nur die Besitzer des Bots können das benutzen.".to_owned(),
        MISSING_ROLE => if number(text, "count") == 1 {
            "Dir fehlt die Rolle, die dafür nötig ist."
        } else {
            "Du hast keine der Rollen, die das benutzen dürfen."
        }
        .to_owned(),
        PREMIUM_REQUIRED => "Das ist eine Premium-Funktion.".to_owned(),
        PLUGIN_DISABLED => "Diese Funktion ist auf diesem Server ausgeschaltet.".to_owned(),
        ROLE_UNKNOWN => "Diese Rolle gibt es nicht mehr.".to_owned(),
        ROLE_MANAGED => format!(
            "{} wird von Discord oder einer App vergeben. Wähle eine andere Rolle.",
            words(text, "role")
        ),
        ROLE_ABOVE_BOT => format!(
            "{} steht nicht unter meiner höchsten Rolle. Schiebe meine Rolle in den \
             Servereinstellungen darüber.",
            words(text, "role")
        ),
        ROLE_ABOVE_USER => format!(
            "{} steht nicht unter deiner höchsten Rolle.",
            words(text, "role")
        ),
        ROLE_GRANTS_MORE => format!(
            "{} hat Berechtigungen, die du selbst nicht hast: {}.",
            words(text, "role"),
            words(text, "permissions")
        ),
        TARGET_IS_YOU => "Das kannst du nicht mit dir selbst machen.".to_owned(),
        TARGET_IS_BOT => "Das kann ich nicht mit mir selbst machen.".to_owned(),
        TARGET_IS_OWNER => {
            "Das kann niemand mit dem Besitzer des Servers machen.".to_owned()
        }
        TARGET_IS_ADMINISTRATOR => format!(
            "{} ist Administrator und kann nicht in den Timeout.",
            words(text, "member")
        ),
        TARGET_ABOVE_BOT => format!(
            "Die höchste Rolle von {} steht nicht unter meiner. Schiebe meine Rolle in den \
             Servereinstellungen darüber.",
            words(text, "member")
        ),
        TARGET_ABOVE_USER => format!(
            "Die höchste Rolle von {} steht nicht unter deiner.",
            words(text, "member")
        ),
        CHANNEL_UNKNOWN => "Dieser Kanal ist nicht auf diesem Server.".to_owned(),
        CHANNEL_BOT_LACKS => format!(
            "In {} fehlen mir Berechtigungen: {}.",
            words(text, "channel"),
            words(text, "permissions")
        ),
        CHANNEL_USER_LACKS => format!(
            "In {} fehlen dir selbst Berechtigungen: {}.",
            words(text, "channel"),
            words(text, "permissions")
        ),
        PERMISSIONS_UNKNOWN => {
            "Der Server ist noch nicht geladen; versuche es gleich noch einmal.".to_owned()
        }
        HANDLING_FAILED => "Bei der Verarbeitung ist etwas schiefgelaufen.".to_owned(),
        NOTHING_TO_SHOW => "Erledigt, aber es gab nichts anzuzeigen.".to_owned(),
        NOT_YOURS => "Dieses Menü gehört nicht dir.".to_owned(),
        VIEW_EXPIRED => "Dieses Menü ist abgelaufen.".to_owned(),
        COMMAND_RESERVED => format!(
            "`{}` ist ein Befehl des Bots; wähle einen anderen Namen.",
            words(text, "command")
        ),
        VIEW_BUSY => {
            "Hier füllt gerade jemand ein Formular aus. Versuche es gleich noch einmal.".to_owned()
        }
        VIEW_WAITS => {
            "Dieses Menü wartet noch auf eine Antwort. Versuche es gleich noch einmal.".to_owned()
        }
        VIEW_CHANGED => {
            "Dieses Menü hat sich inzwischen geändert. Bitte versuche es noch einmal.".to_owned()
        }
        NEEDS_INTERACTION => "Das funktioniert nur mit dem Slash-Befehl.".to_owned(),
        COMMAND_DENIED => "Dieser Server erlaubt dir den Befehl hier nicht.".to_owned(),
        COMPONENT_INVALID => "Diese Schaltfläche ist nicht mehr gültig.".to_owned(),
        COMMAND_CHANGED => {
            "Dieser Befehl wurde geändert. Bitte versuche es gleich noch einmal.".to_owned()
        }
        FORM_OUTDATED => "Dieses Formular ist veraltet. Bitte öffne es noch einmal.".to_owned(),
        CONFIRM_YES => "Ja".to_owned(),
        CONFIRM_NO => "Nein".to_owned(),
        CONFIRM_TIMEOUT => "Keine rechtzeitige Antwort.".to_owned(),
        PAGE_FIRST => "Anfang".to_owned(),
        PAGE_PREVIOUS => "Zurück".to_owned(),
        PAGE_INDICATOR => format!(
            "Seite {} von {}",
            number(text, "page"),
            number(text, "pages")
        ),
        PAGE_NEXT => "Weiter".to_owned(),
        PAGE_LAST => "Ende".to_owned(),
        PAGE_NUMBER => format!("Seitenzahl (1 bis {})", number(text, "pages")),
        ALREADY_RUNNING => {
            "Das läuft hier schon. Versuche es noch einmal, wenn es fertig ist.".to_owned()
        }
        #[cfg(feature = "framework")]
        crate::builtins::HELP_TITLE => "Befehle".to_owned(),
        #[cfg(feature = "framework")]
        crate::builtins::HELP_PAGE => format!(
            "Seite {} von {}",
            number(text, "page"),
            number(text, "pages")
        ),
        #[cfg(feature = "framework")]
        crate::builtins::HELP_ALL => "Alle Befehle".to_owned(),
        #[cfg(feature = "framework")]
        crate::builtins::HELP_NONE => {
            "Hier gibt es keine Befehle, die du benutzen kannst.".to_owned()
        }
        #[cfg(feature = "framework")]
        crate::builtins::HELP_EMPTY => "Dieser Bot hat keine Slash-Befehle.".to_owned(),
        #[cfg(feature = "framework")]
        crate::builtins::HELP_UNKNOWN => "Diesen Befehl gibt es nicht.".to_owned(),
        #[cfg(feature = "framework")]
        crate::builtins::HELP_OPTIONS => "Optionen".to_owned(),
        #[cfg(feature = "framework")]
        crate::builtins::HELP_REQUIRED => "erforderlich".to_owned(),
        #[cfg(feature = "framework")]
        crate::builtins::HELP_USAGE => "Verwendung".to_owned(),
        #[cfg(feature = "framework")]
        crate::builtins::HELP_ALIASES => "Andere Namen".to_owned(),
        #[cfg(feature = "framework")]
        crate::builtins::HELP_EMPTY_PREFIX => "Dieser Bot hat keine Präfix-Befehle.".to_owned(),
        #[cfg(feature = "framework")]
        crate::builtins::GATEWAY => {
            format!("Gateway-Heartbeat: {} ms", number(text, "milliseconds"))
        }
        #[cfg(feature = "framework")]
        crate::builtins::GATEWAY_UNKNOWN => "Gateway-Heartbeat: noch nicht gemessen".to_owned(),
        #[cfg(feature = "framework")]
        crate::builtins::REST => format!("REST-Umlaufzeit: {} ms", number(text, "milliseconds")),
        #[cfg(feature = "framework")]
        crate::builtins::REGISTER_GLOBAL => format!(
            "{} Befehle global übertragen: {} neu, {} geändert, {} entfernt.",
            number(text, "commands"),
            number(text, "created"),
            number(text, "updated"),
            number(text, "deleted")
        ),
        #[cfg(feature = "framework")]
        crate::builtins::REGISTER_GUILD => format!(
            "{} Befehle auf diesen Server übertragen: {} neu, {} geändert, {} entfernt.",
            number(text, "commands"),
            number(text, "created"),
            number(text, "updated"),
            number(text, "deleted")
        ),
        #[cfg(feature = "framework")]
        crate::builtins::REGISTER_UNCHANGED => format!(
            "Die {} Befehle sind aktuell; nichts wurde geändert.",
            number(text, "commands")
        ),
        #[cfg(feature = "framework")]
        crate::builtins::REGISTER_CLEARED => {
            "Die Befehle dieses Servers wurden entfernt.".to_owned()
        }
        #[cfg(feature = "framework")]
        crate::builtins::REGISTER_CLEARED_GLOBAL => {
            "Die globalen Befehle des Bots wurden entfernt. Eine globale Übertragung \
             (`register` oder ein Neustart) registriert sie wieder."
                .to_owned()
        }
        #[cfg(feature = "framework")]
        crate::builtins::REGISTER_CONFIRM => {
            "Das entfernt alle globalen Befehle des Bots auf allen Servern. Benutze dafür `register clear-global confirm` (oder \
             `/register target:clear-global confirm:True`)."
                .to_owned()
        }
        #[cfg(feature = "framework")]
        crate::builtins::REGISTER_FOREIGN => format!(
            "Das entfernt Befehle, die nicht zum Bot gehören: {}. Sie stammen von diesem Server \
             oder von einer älteren Version des Bots. Benutze dafür `register {} confirm` (oder `/register target:{1} confirm:True`).",
            words(text, "names"),
            words(text, "target")
        ),
        #[cfg(feature = "framework")]
        crate::builtins::REGISTER_FAILED => {
            format!(
                "Die Übertragung ist fehlgeschlagen: {}",
                words(text, "error")
            )
        }
        #[cfg(feature = "framework")]
        crate::builtins::REGISTER_USAGE => {
            "Benutze `register`, `register guild`, `register clear-guild` oder \
             `register clear-global confirm`."
                .to_owned()
        }
        #[cfg(feature = "framework")]
        crate::builtins::SERVERS_COUNT => match number(text, "count") {
            1 => "Ich bin auf einem Server.".to_owned(),
            count => format!("Ich bin auf {count} Servern."),
        },
        #[cfg(feature = "framework")]
        crate::builtins::SERVERS_ABOUT => {
            format!("Ich bin auf etwa {} Servern.", number(text, "count"))
        }
        #[cfg(feature = "framework")]
        crate::builtins::SERVERS_FIRST => {
            format!("Die größten der ersten {} Server:", number(text, "count"))
        }
        #[cfg(feature = "framework")]
        crate::builtins::SERVERS_MEMBERS => match number(text, "count") {
            1 => "1 Mitglied".to_owned(),
            count => format!("{count} Mitglieder"),
        },
        #[cfg(feature = "framework")]
        crate::builtins::SERVERS_MORE => format!("und {} weitere", number(text, "count")),
        TEMPORARILY_UNAVAILABLE => {
            "Das ist vorübergehend nicht verfügbar. Bitte versuche es später noch einmal."
                .to_owned()
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(key: &'static str, args: Vec<(&'static str, Value)>) -> Text {
        Text { key, args }
    }

    #[test]
    fn german_lists_the_choices_of_an_option() {
        let refused = text(
            VALUE_NOT_A_CHOICE,
            vec![
                ("option", Value::Text("farbe".to_owned())),
                ("choices", Value::Text("`rot`, `blau`".to_owned())),
            ],
        );
        assert_eq!(
            german(&refused).as_deref(),
            Some("`farbe` muss einer dieser Werte sein: `rot`, `blau`.")
        );
    }

    #[test]
    fn german_names_the_kinds_of_files() {
        let types = Value::Text("image, .zip".to_owned());
        let option = Value::Text("file".to_owned());
        let shown = german(&text(
            OPTION_FILE_TYPE,
            vec![("option", option), ("types", types)],
        ));
        assert_eq!(
            shown.as_deref(),
            Some("`file`: Erlaubt sind nur diese Dateien: Bild, .zip.")
        );
    }

    #[cfg(feature = "framework")]
    #[test]
    fn german_texts_of_the_owner_builtins() {
        let count = |key, count| german(&text(key, vec![("count", Value::Number(count))])).unwrap();
        assert_eq!(
            count(crate::builtins::SERVERS_COUNT, 1),
            "Ich bin auf einem Server."
        );
        assert_eq!(
            count(crate::builtins::SERVERS_COUNT, 7),
            "Ich bin auf 7 Servern."
        );
        assert_eq!(count(crate::builtins::SERVERS_MEMBERS, 1), "1 Mitglied");
        assert_eq!(count(crate::builtins::SERVERS_MORE, 3), "und 3 weitere");
        let synced = german(&text(
            crate::builtins::REGISTER_GLOBAL,
            vec![
                ("commands", Value::Number(4)),
                ("created", Value::Number(1)),
                ("updated", Value::Number(2)),
                ("deleted", Value::Number(0)),
            ],
        ))
        .unwrap();
        assert_eq!(
            synced,
            "4 Befehle global übertragen: 1 neu, 2 geändert, 0 entfernt."
        );
        let plain = |key| german(&text(key, Vec::new())).unwrap();
        assert!(
            plain(crate::builtins::REGISTER_CONFIRM).contains("`register clear-global confirm`")
        );
        assert!(
            plain(crate::builtins::REGISTER_CLEARED_GLOBAL).starts_with("Die globalen Befehle")
        );
        assert!(plain(crate::builtins::REGISTER_USAGE).contains("clear-global confirm"));
    }

    #[cfg(feature = "i18n")]
    #[test]
    fn the_apps_default_locale_text_comes_before_the_built_in_german() {
        let cooldown = text(
            COOLDOWN,
            vec![("seconds", Value::Number(5)), ("minutes", Value::Number(1))],
        );
        let translator = |locales: crate::i18n::Locales, locale: &str| Translator {
            locales: Some(std::sync::Arc::new(locales)),
            locale: Some(locale.into()),
        };
        let english = || "built-in English".to_owned();

        // Without an app text the German user gets the built-in German.
        let none = crate::i18n::Locales::new("en-US").unwrap();
        assert!(
            translator(none, "de")
                .show(&cooldown, english)
                .contains("5 Sekunden")
        );

        // The app's own text in its default locale wins over the built-in
        // German, so the bot answers in one voice.
        let app = || {
            crate::i18n::Locales::new("en-US")
                .unwrap()
                .add("en-US", "rda-cooldown = Easy there, wait { $seconds } s.")
                .unwrap()
        };
        let shown = translator(app(), "de").show(&cooldown, english);
        assert_eq!(shown, "Easy there, wait 5 s.");

        // A German app text beats both.
        let german_app = app()
            .add("de", "rda-cooldown = Warte { $seconds } s.")
            .unwrap();
        assert_eq!(
            translator(german_app, "de").show(&cooldown, english),
            "Warte 5 s."
        );
    }

    #[test]
    fn german_texts_follow_the_counts() {
        let cooldown = |seconds| {
            german(&text(
                COOLDOWN,
                vec![
                    ("seconds", Value::Number(seconds)),
                    ("minutes", Value::Number(seconds.div_ceil(60))),
                ],
            ))
            .unwrap()
        };
        assert!(cooldown(1).contains("einer Sekunde"));
        assert!(cooldown(5).contains("5 Sekunden"));
        assert!(cooldown(300).contains("5 Minuten"));
        let bot = |count, names: &str| {
            german(&text(
                MISSING_BOT_PERMISSIONS,
                vec![
                    ("permissions", Value::Text(names.to_owned())),
                    ("count", Value::Number(count)),
                ],
            ))
            .unwrap()
        };
        assert_eq!(
            bot(1, "Pin Messages"),
            "Mir fehlt hier die Berechtigung Pin Messages."
        );
        assert_eq!(
            bot(2, "Manage Roles, Pin Messages"),
            "Mir fehlen hier die Berechtigungen Manage Roles, Pin Messages."
        );
    }

    #[test]
    fn the_permissions_unknown_text_has_a_german_translation() {
        assert_eq!(
            builtin(&Locale::De, &text(PERMISSIONS_UNKNOWN, Vec::new())).as_deref(),
            Some("Der Server ist noch nicht geladen; versuche es gleich noch einmal.")
        );
    }

    #[test]
    fn other_locales_have_no_builtin_text() {
        assert_eq!(
            builtin(&Locale::from("fr"), &text(NOT_AVAILABLE, Vec::new())),
            None
        );
        assert!(builtin(&Locale::De, &text(NOT_AVAILABLE, Vec::new())).is_some());
        assert_eq!(builtin(&Locale::De, &text("rda-unknown", Vec::new())), None);
    }
}

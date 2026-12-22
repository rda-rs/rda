//! Ready-made commands most bots want: [`help`] and [`ping`] for
//! everyone, [`prefix_help`] for bots with prefix commands, and
//! [`register`] and [`servers`] for the bot's owners.
//!
//! They are ordinary commands ([`help`] and [`ping`] are built with
//! [`CommandBuilder`], the owners' commands are [`BuiltinCommand`]s);
//! nothing is registered unless you add them:
//!
//! ```no_run
//! # async fn run() -> rda::Result {
//! use rda::builtins::{help, ping, register, servers};
//! use rda::prelude::*;
//!
//! Client::builder(Token::from_env()?)
//!     .commands((help(), ping(), register(), servers()))
//!     .run()
//!     .await?;
//! # Ok(()) }
//! ```
//!
//! [`register`] and [`servers`] are slash commands that Discord shows to
//! server administrators only and that the framework allows to the bot's
//! owners only. With [prefixes](crate::interaction::prefix) set up they
//! are prefix commands as well (`!register guild`), so an owner can sync
//! the slash commands before any exist. Both are left out of [`help`]'s
//! list; [`BuiltinCommand::hidden_if`]`(false)` lists them for the owners
//! (everyone else never sees owner-only commands in help).
//!
//! Their answers are in English, or German for users with the `de`
//! locale. With [`ClientBuilder::locales`] (feature `i18n`) your
//! translation files can replace any of their texts per locale, using the
//! keys below; the variables are numbers.
//!
//! | Key | Variables | Built-in English |
//! |---|---|---|
//! | `rda-help-title` | | Commands |
//! | `rda-help-page` | `$page`, `$pages` | Page 1 of 3 |
//! | `rda-help-empty` | | This bot has no slash commands. |
//! | `rda-help-unknown` | | There is no such command. |
//! | `rda-help-options` | | Options |
//! | `rda-help-required` | | required |
//! | `rda-help-usage` | | Usage |
//! | `rda-help-aliases` | | Aliases |
//! | `rda-help-empty-prefix` | | This bot has no prefix commands. |
//! | `rda-ping-gateway` | `$milliseconds` | Gateway heartbeat: 42 ms |
//! | `rda-ping-gateway-unknown` | | Gateway heartbeat: not measured yet |
//! | `rda-ping-rest` | `$milliseconds` | REST round trip: 120 ms |
//! | `rda-register-global` | `$commands`, `$created`, `$updated`, `$deleted` | Synced 12 commands globally: 1 created, 2 updated, 0 deleted. |
//! | `rda-register-guild` | `$commands`, `$created`, `$updated`, `$deleted` | Synced 12 commands to this server: 1 created, 2 updated, 0 deleted. |
//! | `rda-register-unchanged` | `$commands` | The 12 commands are up to date; nothing changed. |
//! | `rda-register-cleared` | | Removed this server's commands. |
//! | `rda-register-cleared-global` | | Removed the bot's global commands. A global sync (`register`, or a restart) registers them again. |
//! | `rda-register-confirm` | | This removes every global command of the bot, in every server. To do it, use `register clear-global confirm` (or `/register target:clear-global confirm:True`). |
//! | `rda-register-failed` | `$error` (text) | The sync failed: refusing to remove 5 of 12 registered commands; … |
//! | `rda-register-usage` | | Use `register`, `register guild`, `register clear-guild` or `register clear-global confirm`. |
//! | `rda-servers-count` | `$count` | I am in 1234 servers. |
//! | `rda-servers-about` | `$count` | I am in about 1234 servers. |
//! | `rda-servers-first` | `$count` | The largest of the first 1000 servers: |
//! | `rda-servers-members` | `$count` | 5000 members |
//! | `rda-servers-more` | `$count` | and 1224 more |
//!
//! The commands' own names and descriptions carry German translations;
//! `cmd-help-*`, `cmd-ping-*`, `cmd-register-*` and `cmd-servers-*` keys
//! in your files add other languages like for your own commands.
//!
#![cfg_attr(
    all(feature = "i18n", feature = "gateway", not(target_arch = "wasm32")),
    doc = "[`ClientBuilder::locales`]: crate::client::ClientBuilder::locales"
)]
#![cfg_attr(
    not(all(feature = "i18n", feature = "gateway", not(target_arch = "wasm32"))),
    doc = "[`ClientBuilder::locales`]: crate#feature-flags"
)]

use std::time::Duration;

use rda_http::builders::Embed;
use rda_model::command::{CommandKind, CommandOption, CommandSpec};
use serde_json::Value as Json;

use crate::interaction::builder::{BuiltCommand, CommandBuilder};
use crate::interaction::command::Owners;
use crate::interaction::ctx::Ctx;
use crate::interaction::mention::CommandIds;
use crate::interaction::router::{Catalog, Listed};
use crate::texts::{Text, Translator, Value};

mod owner;
mod prefix_help;

pub use self::owner::{BuiltinCommand, register, servers};
pub(crate) use self::owner::{
    REGISTER_CLEARED, REGISTER_CLEARED_GLOBAL, REGISTER_CONFIRM, REGISTER_FAILED, REGISTER_GLOBAL,
    REGISTER_GUILD, REGISTER_UNCHANGED, REGISTER_USAGE, SERVERS_ABOUT, SERVERS_COUNT,
    SERVERS_FIRST, SERVERS_MEMBERS, SERVERS_MORE,
};
pub use self::prefix_help::{PrefixHelp, prefix_help};

/// The most lines on one page of the command list.
const PAGE_LINES: usize = 20;
/// The most characters of the lines on one page.
// discord: developers/resources/message.mdx, "Embed Limits": a
// description holds at most 4096 characters, an embed 6000 in all.
const PAGE_CHARS: usize = 4000;

/// The `/help` command: lists the bot's slash commands with their
/// descriptions, in the user's language where the commands have
/// translations.
///
/// The list is sorted by name and split into pages of at most 20 lines;
/// the `page` option picks one. Subcommands are listed one per line
/// (`/tag add`). The `command` option shows one command (or a group's
/// subcommands) with its options instead. Commands appear as clickable
/// mentions once the client has synced them, and as `/name` before that
/// or in HTTP mode.
///
/// The answer is ephemeral, so only the user sees it. The list is taken
/// from the commands registered with the client (or router) when `/help`
/// runs, including those of plugins; context-menu commands have no
/// description and are not listed.
///
/// # Hidden commands
///
/// Commands and subcommands marked hidden (`#[command(hidden)]`,
/// [`CommandBuilder::hidden`], or [`Command::is_hidden`] in your own
/// implementation) are left out of the list for everyone. Asked for by
/// name (`/help command:servers`), a hidden command is shown to the bot's
/// [owners](crate::interaction::command::Owners) only; everyone else gets
/// "There is no such command.", as for a name that does not exist, so
/// help never reveals what is hidden. [`register`] and [`servers`] are
/// hidden unless you list them with
/// [`BuiltinCommand::hidden_if`]`(false)`.
///
/// # Owner-only commands
///
/// Commands and subcommands only the owners may use (`owners_only` on
/// them or on a group above them, as reported by
/// [`Command::is_owners_only_at`]) are shown to the owners only: listed
/// for them like any other command, and left out for everyone else,
/// listed or asked for by name ("There is no such command."). A command
/// that is both owner-only and hidden is shown to the owners by name
/// only. Without an [`Owners`] list nobody counts as an owner.
///
/// [`Command::is_hidden`]: crate::interaction::command::Command::is_hidden
/// [`Command::is_owners_only_at`]: crate::interaction::command::Command::is_owners_only_at
pub fn help() -> BuiltCommand {
    let spec = CommandSpec::slash("help", "Lists the bot's commands")
        .description_localization("de", "Zeigt die Befehle des Bots")
        .option(
            CommandOption::string("command", "A command to show in detail")
                .description_localization("de", "Ein Befehl, der ausführlich gezeigt wird")
                .max_length(100),
        )
        .option(
            CommandOption::integer("page", "The page of the list to show")
                .description_localization("de", "Die Seite der Liste, die gezeigt wird")
                .min_value(1.0),
        );
    CommandBuilder::from_spec(spec)
        .ephemeral()
        .handler(async |ctx: Ctx| {
            let query: Option<String> = ctx.option("command")?;
            let page: Option<i64> = ctx.option("page")?;
            let embed = help_embed(&ctx, query.as_deref(), page.unwrap_or(1));
            ctx.reply(embed).await?;
            Ok(())
        })
}

/// The `/ping` command: answers "Pong!", then edits the answer to show
/// the gateway heartbeat latency and the REST round trip.
///
/// The REST round trip is the time the first answer took, measured on the
/// REST client's clock. The heartbeat latency is the last one measured by
/// the shard that serves the user's server (in DMs, the average of the
/// running shards); it reads "not measured yet" in the first heartbeat
/// interval after connecting. A bot without a gateway (HTTP mode) shows
/// only the REST round trip.
pub fn ping() -> BuiltCommand {
    let spec = CommandSpec::slash("ping", "Shows the bot's latency")
        .description_localization("de", "Zeigt die Latenz des Bots");
    CommandBuilder::from_spec(spec).handler(async |ctx: Ctx| {
        let clock = std::sync::Arc::clone(ctx.http().clock());
        let start = clock.mono();
        let handle = ctx.reply("Pong!").await?;
        let rest = clock.mono() - start;
        let translator = translator(&ctx);
        let mut lines = vec!["Pong!".to_owned()];
        match gateway_latency(&ctx) {
            Some(Some(latency)) => lines.push(
                translator.show(&text(GATEWAY, &[("milliseconds", millis(latency))]), || {
                    format!("Gateway heartbeat: {} ms", millis(latency))
                }),
            ),
            Some(None) => lines
                .push(translator.show_key(GATEWAY_UNKNOWN, "Gateway heartbeat: not measured yet")),
            None => {}
        }
        lines.push(
            translator.show(&text(REST, &[("milliseconds", millis(rest))]), || {
                format!("REST round trip: {} ms", millis(rest))
            }),
        );
        handle.edit(lines.join("\n")).await?;
        Ok(())
    })
}

/// The key of the command list's title.
pub(crate) const HELP_TITLE: &str = "rda-help-title";
/// The key of the page indicator.
pub(crate) const HELP_PAGE: &str = "rda-help-page";
/// The key of the text for a bot without slash commands.
pub(crate) const HELP_EMPTY: &str = "rda-help-empty";
/// The key of the text for a `command` that matches nothing.
pub(crate) const HELP_UNKNOWN: &str = "rda-help-unknown";
/// The key of the heading of a command's options.
pub(crate) const HELP_OPTIONS: &str = "rda-help-options";
/// The key of the marker of a required option.
pub(crate) const HELP_REQUIRED: &str = "rda-help-required";
/// The key of the usage heading of a prefix command.
pub(crate) const HELP_USAGE: &str = "rda-help-usage";
/// The key of the aliases heading of a prefix command.
pub(crate) const HELP_ALIASES: &str = "rda-help-aliases";
/// The key of the text for a bot without prefix commands.
pub(crate) const HELP_EMPTY_PREFIX: &str = "rda-help-empty-prefix";
/// The key of the heartbeat latency line.
pub(crate) const GATEWAY: &str = "rda-ping-gateway";
/// The key of the heartbeat line before the first measurement.
pub(crate) const GATEWAY_UNKNOWN: &str = "rda-ping-gateway-unknown";
/// The key of the REST round trip line.
pub(crate) const REST: &str = "rda-ping-rest";

/// The running shards' handles, shared by the client with `/ping`.
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(crate) struct Shards(
    pub(crate) std::sync::Arc<std::sync::Mutex<Vec<rda_gateway::shard::control::ShardHandle>>>,
);

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

fn text(key: &'static str, numbers: &[(&'static str, u64)]) -> Text {
    Text {
        key,
        args: numbers
            .iter()
            .map(|(name, number)| (*name, Value::Number(*number)))
            .collect(),
    }
}

fn translator(ctx: &Ctx) -> Translator {
    match ctx.interaction() {
        Some(interaction) => Translator::new(&interaction.states, &interaction.payload),
        None => Translator::without_locale(ctx.states()),
    }
}

/// The heartbeat latency to show: `None` without a gateway, `Some(None)`
/// before the first measurement.
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
fn gateway_latency(ctx: &Ctx) -> Option<Option<Duration>> {
    let shards = ctx.states().get::<Shards>().ok()?.into_inner();
    let handles = shards
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if handles.is_empty() {
        return Some(None);
    }
    // discord: developers/events/gateway.mdx, "Sharding Formula":
    // shard_id = (guild_id >> 22) % num_shards.
    let total = u64::try_from(handles.len()).unwrap_or(u64::MAX);
    if let Ok(guild) = ctx.guild_id()
        && let Some(latency) = usize::try_from((guild.get() >> 22) % total)
            .ok()
            .and_then(|index| handles.get(index))
            .and_then(|handle| handle.latency())
    {
        return Some(Some(latency));
    }
    let measured: Vec<Duration> = handles
        .iter()
        .filter_map(|handle| handle.latency())
        .collect();
    let count = u32::try_from(measured.len()).unwrap_or(u32::MAX);
    Some((count > 0).then(|| measured.iter().sum::<Duration>() / count))
}

#[cfg(not(all(feature = "gateway", not(target_arch = "wasm32"))))]
fn gateway_latency(_: &Ctx) -> Option<Option<Duration>> {
    None
}

/// One line of the command list: a command or subcommand.
struct Entry {
    /// The command's name, for its mention.
    root: String,
    /// The full path: `tag add`.
    path: String,
    description: String,
    /// Name, description and whether it is required.
    options: Vec<(String, String, bool)>,
}

/// The text of a `name`/`description` pair in `locale`, else the default.
fn localized(object: &Json, key: &str, locale: Option<&str>) -> String {
    locale
        .and_then(|locale| object.get(format!("{key}_localizations"))?.get(locale))
        .or_else(|| object.get(key))
        .and_then(Json::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// Every slash command and subcommand of `specs`, sorted by path.
fn entries(specs: &[CommandSpec], locale: Option<&str>) -> Vec<Entry> {
    // discord: developers/interactions/application-commands.mdx,
    // "Application Command Option Type": 1 is a subcommand, 2 a group.
    const SUBCOMMAND: u64 = 1;
    const GROUP: u64 = 2;
    fn walk(object: &Json, root: &str, path: String, locale: Option<&str>, out: &mut Vec<Entry>) {
        let options = object
            .get("options")
            .and_then(Json::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let kind = |option: &Json| option.get("type").and_then(Json::as_u64);
        let nested: Vec<&Json> = options
            .iter()
            .filter(|option| matches!(kind(option), Some(SUBCOMMAND | GROUP)))
            .collect();
        if nested.is_empty() {
            out.push(Entry {
                root: root.to_owned(),
                description: localized(object, "description", locale),
                options: options
                    .iter()
                    .map(|option| {
                        (
                            localized(option, "name", locale),
                            localized(option, "description", locale),
                            option.get("required").and_then(Json::as_bool) == Some(true),
                        )
                    })
                    .collect(),
                path,
            });
            return;
        }
        for option in nested {
            let name = option
                .get("name")
                .and_then(Json::as_str)
                .unwrap_or_default();
            walk(option, root, format!("{path} {name}"), locale, out);
        }
    }
    let mut out = Vec::new();
    for spec in specs
        .iter()
        .filter(|spec| spec.kind() == CommandKind::Slash)
    {
        let normalized = spec.normalized();
        walk(
            normalized.as_value(),
            spec.name(),
            spec.name().to_owned(),
            locale,
            &mut out,
        );
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

/// The answer of `/help`.
fn help_embed(ctx: &Ctx, query: Option<&str>, page: i64) -> Embed {
    let translator = translator(ctx);
    let listed = ctx
        .states()
        .get::<Catalog>()
        .map(|catalog| catalog.listed())
        .unwrap_or_default();
    // Prefix-only commands have no slash form to show here.
    let listed: Vec<Listed> = listed
        .into_iter()
        .filter(|listed| !listed.command.is_prefix_only())
        .collect();
    let specs: Vec<CommandSpec> = listed.iter().map(|listed| listed.spec.clone()).collect();
    let locale = ctx.locale().map(rda_model::user::Locale::value);
    let mut all = entries(&specs, locale);
    // Hidden commands are never listed; asked for by name, the owners see
    // them and everyone else gets the answer for an unknown command.
    // Owner-only commands are shown to the owners only, listed or not.
    let owner = ctx
        .states()
        .get::<Owners>()
        .is_ok_and(|owners| owners.contains(ctx.user_id()));
    remove_unlisted(&mut all, &listed, query.is_some() && owner, owner);
    let ids = ctx.states().get::<CommandIds>().ok();
    let mention = |entry: &Entry| match ids
        .as_ref()
        .and_then(|ids| ids.get(CommandKind::Slash, &entry.root))
    {
        Some(id) => rda_model::format::command_mention(&entry.path, id),
        None => format!("`/{}`", entry.path),
    };
    let mut title = translator.show_key(HELP_TITLE, "Commands");
    if let Some(query) = query.map(|query| query.trim().trim_start_matches('/').trim()) {
        all.retain(|entry| {
            entry.path == query
                || entry
                    .path
                    .strip_prefix(query)
                    .is_some_and(|rest| rest.starts_with(' '))
        });
        match all.as_slice() {
            [] => {
                return Embed::new()
                    .description(translator.show_key(HELP_UNKNOWN, "There is no such command."));
            }
            [entry] if entry.path == query => {
                let mut description = entry.description.clone();
                if !entry.options.is_empty() {
                    let required = translator.show_key(HELP_REQUIRED, "required");
                    description.push_str("\n\n**");
                    description.push_str(&translator.show_key(HELP_OPTIONS, "Options"));
                    description.push_str("**");
                    for (name, about, is_required) in &entry.options {
                        description.push_str(&format!("\n`{name}`: {about}"));
                        if *is_required {
                            description.push_str(&format!(" ({required})"));
                        }
                    }
                }
                return Embed::new()
                    .title(format!("/{}", entry.path))
                    .description(description);
            }
            _ => title = format!("/{query}"),
        }
    }
    if all.is_empty() {
        return Embed::new()
            .title(title)
            .description(translator.show_key(HELP_EMPTY, "This bot has no slash commands."));
    }
    let pages = paginate(by_category(all, &listed, |entry| {
        if entry.description.is_empty() {
            mention(entry)
        } else {
            format!("{}: {}", mention(entry), entry.description)
        }
    }));
    let count = pages.len();
    let index = usize::try_from(page.max(1))
        .unwrap_or(usize::MAX)
        .min(count);
    let mut embed = Embed::new()
        .title(title)
        .description(pages[index - 1].join("\n"));
    if count > 1 {
        let numbers = [
            ("page", u64::try_from(index).unwrap_or(0)),
            ("pages", u64::try_from(count).unwrap_or(0)),
        ];
        let footer = translator.show(&text(HELP_PAGE, &numbers), || {
            format!("Page {index} of {count}")
        });
        embed = embed.footer(footer);
    }
    embed
}

/// Removes the entries this user does not get to see from `entries`:
/// hidden commands and subcommands unless `show_hidden`, and those only
/// the owners may use unless the user is an `owner`.
fn remove_unlisted(entries: &mut Vec<Entry>, listed: &[Listed], show_hidden: bool, owner: bool) {
    if show_hidden && owner {
        return;
    }
    entries.retain(|entry| {
        let path: Vec<&str> = entry.path.split(' ').skip(1).collect();
        let Some(command) = listed
            .iter()
            .filter(|listed| listed.spec.kind() == CommandKind::Slash)
            .find(|listed| listed.spec.name() == entry.root)
        else {
            return true;
        };
        (show_hidden || !command.is_hidden_at(&path))
            && (owner || !command.is_owners_only_at(&path))
    });
}

/// The lines `line` makes of `entries`, ordered by category: commands
/// without one first, then the categories by name, each below its heading.
/// A heading is part of the line of its first command, so a page never
/// ends with one.
fn by_category(
    mut entries: Vec<Entry>,
    listed: &[Listed],
    line: impl Fn(&Entry) -> String,
) -> impl Iterator<Item = String> {
    let category = |entry: &Entry| {
        listed
            .iter()
            .filter(|listed| listed.spec.kind() == CommandKind::Slash)
            .find(|listed| listed.spec.name() == entry.root)
            .and_then(|listed| listed.command.category())
    };
    // Stable: the commands of a category keep their order.
    entries.sort_by_cached_key(&category);
    let mut current = None;
    let lines: Vec<String> = entries
        .iter()
        .map(|entry| {
            let category = category(entry);
            let line = line(entry);
            if category == current {
                return line;
            }
            let heading = category.as_deref().unwrap_or_default();
            let line = format!("**{heading}**\n{line}");
            current = category;
            line
        })
        .collect();
    lines.into_iter()
}

/// Splits `lines` into pages of at most [`PAGE_LINES`] lines and
/// [`PAGE_CHARS`] characters; never returns no page.
fn paginate(lines: impl Iterator<Item = String>) -> Vec<Vec<String>> {
    let mut pages = vec![Vec::new()];
    let mut chars = 0;
    for line in lines {
        let length = line.chars().count() + 1;
        let current = pages.last_mut().expect("there is always a page");
        if !current.is_empty() && (current.len() == PAGE_LINES || chars + length > PAGE_CHARS) {
            pages.push(Vec::new());
            chars = 0;
        }
        chars += length;
        pages.last_mut().expect("just pushed").push(line);
    }
    pages
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_hold_twenty_lines_or_four_thousand_characters() {
        let pages = paginate((0..45).map(|n| format!("line {n}")));
        assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [20, 20, 5]);
        let pages = paginate((0..5).map(|_| "x".repeat(1500)));
        assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 1]);
        assert_eq!(paginate(std::iter::empty()).len(), 1);
    }

    #[test]
    fn subcommands_are_listed_by_path_with_translated_descriptions() {
        let tag = CommandSpec::slash("tag", "Manages tags")
            .option(
                CommandOption::new(
                    rda_model::command::OptionKind::SubCommand,
                    "add",
                    "Adds a tag",
                )
                .description_localization("de", "Fügt ein Tag hinzu")
                .option(CommandOption::string("name", "The tag's name").required()),
            )
            .option(CommandOption::new(
                rda_model::command::OptionKind::SubCommand,
                "list",
                "Lists the tags",
            ));
        let specs = [
            CommandSpec::slash("roll", "Rolls a die"),
            tag,
            CommandSpec::user("Inspect"),
        ];
        let listed = entries(&specs, Some("de"));
        let paths: Vec<&str> = listed.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, ["roll", "tag add", "tag list"]);
        assert_eq!(listed[1].description, "Fügt ein Tag hinzu");
        assert_eq!(listed[1].root, "tag");
        assert_eq!(
            listed[1].options,
            [("name".to_owned(), "The tag's name".to_owned(), true)]
        );
        assert_eq!(listed[2].description, "Lists the tags");
    }

    #[test]
    fn categories_come_after_commands_without_one_below_their_headings() {
        use std::sync::Arc;

        use crate::interaction::builder::GroupBuilder;
        use crate::interaction::command::Command;

        let handler = async |_: Ctx| Ok(());
        let tag = GroupBuilder::new("tag", "Manages tags")
            .category("Fun")
            .subcommand(CommandBuilder::slash("add", "Adds a tag").handler(handler))
            .subcommand(CommandBuilder::slash("list", "Lists the tags").handler(handler))
            .build();
        let commands: Vec<Arc<dyn Command>> = vec![
            Arc::new(
                CommandBuilder::slash("ban", "Bans a member")
                    .category("Moderation")
                    .handler(handler),
            ),
            Arc::new(tag),
            Arc::new(CommandBuilder::slash("roll", "Rolls a die").handler(handler)),
        ];
        let listed: Vec<Listed> = commands.into_iter().map(Listed::new).collect();
        let specs: Vec<CommandSpec> = listed.iter().map(|listed| listed.spec.clone()).collect();
        let lines: Vec<String> =
            by_category(entries(&specs, None), &listed, |entry| entry.path.clone()).collect();
        assert_eq!(
            lines,
            [
                "roll",
                "**Fun**\ntag add",
                "tag list",
                "**Moderation**\nban"
            ]
        );
    }

    #[test]
    fn hidden_and_owner_only_commands_are_left_out() {
        use std::sync::Arc;

        use crate::interaction::builder::GroupBuilder;
        use crate::interaction::command::Command;

        let handler = async |_: Ctx| Ok(());
        let tag = GroupBuilder::new("tag", "Manages tags")
            .subcommand(CommandBuilder::slash("add", "Adds a tag").handler(handler))
            .subcommand(
                CommandBuilder::slash("purge", "Removes every tag")
                    .hidden()
                    .handler(handler),
            )
            .build();
        let commands: Vec<Arc<dyn Command>> = vec![
            Arc::new(CommandBuilder::slash("roll", "Rolls a die").handler(handler)),
            Arc::new(tag),
            Arc::new(register()),
            Arc::new(servers().hidden_if(false)),
        ];
        let listed: Vec<Listed> = commands.into_iter().map(Listed::new).collect();
        let specs: Vec<CommandSpec> = listed.iter().map(|listed| listed.spec.clone()).collect();
        let paths = |show_hidden: bool, owner: bool| {
            let mut all = entries(&specs, None);
            remove_unlisted(&mut all, &listed, show_hidden, owner);
            all.into_iter().map(|entry| entry.path).collect::<Vec<_>>()
        };
        // `register` and `servers` are owner-only; `register` is hidden too.
        assert_eq!(paths(false, false), ["roll", "tag add"]);
        assert_eq!(paths(true, false), ["roll", "tag add", "tag purge"]);
        assert_eq!(paths(false, true), ["roll", "servers", "tag add"]);
        assert_eq!(
            paths(true, true),
            ["register", "roll", "servers", "tag add", "tag purge"]
        );
    }
}

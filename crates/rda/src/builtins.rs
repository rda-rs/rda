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
//! | `rda-help-all` | | All commands |
//! | `rda-help-empty` | | This bot has no slash commands. |
//! | `rda-help-none` | | There are no commands you can use here. |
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
//! | `rda-register-foreign` | `$names` (text), `$target` (text) | This removes commands that are not the bot's: \``faq`\`. This server made them, or an older version of the bot did. To do it, use … |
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

use rda_base::rt::BoxFuture;
use rda_http::builders::component::{Button, Component, Select, SelectOption};
use rda_http::builders::embed::MAX_DESCRIPTION_CHARS;
use rda_http::builders::{Embed, Reply};
use rda_model::command::{CommandKind, CommandOption, CommandSpec};
use rda_model::user::Locale;

use crate::error::Result;
use crate::interaction::IncomingInteraction;
use crate::interaction::builder::{BuiltCommand, CommandBuilder};
use crate::interaction::commands::{
    CommandInfo, CommandOptionInfo, is_off, is_owner, retain_permitted,
};
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::Ctx;
use crate::texts::{Text, Translator, Value};

mod owner;
mod prefix_help;

pub use self::owner::{BuiltinCommand, register, servers};
pub(crate) use self::owner::{
    REGISTER_CLEARED, REGISTER_CLEARED_GLOBAL, REGISTER_CONFIRM, REGISTER_FAILED, REGISTER_FOREIGN,
    REGISTER_GLOBAL, REGISTER_GUILD, REGISTER_UNCHANGED, REGISTER_USAGE, SERVERS_ABOUT,
    SERVERS_COUNT, SERVERS_FIRST, SERVERS_MEMBERS, SERVERS_MORE,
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
/// The list is sorted by name and split into pages of at most 20 lines. When
/// it does not fit on one page it gets buttons to turn them and, if the
/// commands have at least two categories, a menu to choose one; the `page`
/// option starts at another page. Subcommands
/// are listed one per line (`/tag add`). The `command` option shows one
/// command (or a group's subcommands) with its options instead. Commands appear as clickable
/// mentions once the client has synced them, and as `/name` before that
/// or in HTTP mode.
///
/// The answer is ephemeral, so only the user sees it. The list is taken
/// from the commands registered with the client (or router) when `/help`
/// runs, including those of plugins; context-menu commands have no
/// description and are not listed.
///
/// # What a member can use
///
/// The list has only what Discord offers where `/help` is used: no
/// `guild_only` commands in a DM. In a server it also has only what the member
/// can use there: commands of a
/// plugin that is off (`App::toggleable`) are left out, and so are commands
/// whose default permissions or `user_permissions` the member lacks. Asked for
/// by name they are shown, with a note that the feature is off. For a list of
/// your own see [`Ctx::available_commands`].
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
/// only. Without an [`Owners`](crate::interaction::command::Owners) list nobody counts as an owner.
///
/// [`Command::is_hidden`]: crate::interaction::command::Command::is_hidden
/// [`Command::is_owners_only_at`]: crate::interaction::command::Command::is_owners_only_at
pub fn help() -> BuiltCommand {
    let spec = CommandSpec::slash("help", "Lists the bot's commands")
        .description_localization(Locale::De, "Zeigt die Befehle des Bots")
        .option(
            CommandOption::string("command", "A command to show in detail")
                .description_localization(Locale::De, "Ein Befehl, der ausführlich gezeigt wird")
                .max_length(100),
        )
        .option(
            CommandOption::integer("page", "The page of the list to show")
                .description_localization(Locale::De, "Die Seite der Liste, die gezeigt wird")
                .min_value(1.0),
        );
    CommandBuilder::from_spec(spec)
        .ephemeral()
        .handler(async |ctx: Ctx| {
            let query: Option<String> = ctx.option("command")?;
            let page: Option<i64> = ctx.option("page")?;
            let view = HelpView {
                page: usize::try_from(page.unwrap_or(1)).unwrap_or(1),
                category: None,
            };
            ctx.reply(help_reply(&ctx, query.as_deref(), view).await)
                .await?;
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
        .description_localization(Locale::De, "Zeigt die Latenz des Bots");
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
/// The key of the menu entry for the commands of all categories.
pub(crate) const HELP_ALL: &str = "rda-help-all";
/// The key of the text for a bot without slash commands.
pub(crate) const HELP_EMPTY: &str = "rda-help-empty";
/// The key of the text when the user can use none of the commands here.
pub(crate) const HELP_NONE: &str = "rda-help-none";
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
    let shards = ctx.states().get::<crate::shards::Shards>().ok()?;
    Some(shards.latency_in(ctx.guild_id().ok()))
}

#[cfg(not(all(feature = "gateway", not(target_arch = "wasm32"))))]
fn gateway_latency(_: &Ctx) -> Option<Option<Duration>> {
    None
}

/// The start of the custom IDs below a list of [`help`]: the page and the
/// category follow, `rda:help:2:-`.
pub(crate) const HELP_PAGES: &str = "rda:help:";
/// The custom ID of the menu of categories.
const HELP_MENU: &str = "rda:help:menu";
/// What stands for all categories in a custom ID or a menu.
const EVERY_CATEGORY: &str = "-";

/// The part of the list to show: a page, counted from 1, of one category or of
/// all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HelpView {
    page: usize,
    category: Option<CategoryKey>,
}

/// What stands for a category in custom IDs: a hash of its name, which means
/// the same category after a release that adds or removes others.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CategoryKey(u32);

impl CategoryKey {
    fn of(name: &str) -> Self {
        // FNV-1a: the same in every build, unlike the standard library's hash.
        let mix = |hash: u32, byte: u8| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193);
        Self(name.bytes().fold(0x811c_9dc5, mix))
    }

    /// Reads the text form; `None` for anything else, such as the places in
    /// the list that messages of older versions have.
    fn parse(text: &str) -> Option<Self> {
        let hash = u32::from_str_radix(text, 16).ok()?;
        (text.len() == 8).then_some(Self(hash))
    }
}

impl std::fmt::Display for CategoryKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:08x}", self.0)
    }
}

impl HelpView {
    /// The view that a click below a list asks for.
    fn clicked(custom_id: &str, chosen: Option<&str>) -> Self {
        if custom_id == HELP_MENU {
            return Self {
                page: 1,
                category: chosen.and_then(CategoryKey::parse),
            };
        }
        let rest = custom_id.strip_prefix(HELP_PAGES).unwrap_or_default();
        let (page, chosen) = rest.split_once(':').unwrap_or((rest, EVERY_CATEGORY));
        Self {
            page: page.parse().unwrap_or(1),
            category: CategoryKey::parse(chosen),
        }
    }

    /// The custom ID of the button to page `page` of the same category.
    fn button(self, page: usize) -> String {
        let category = self
            .category
            .map_or_else(|| EVERY_CATEGORY.to_owned(), |key| key.to_string());
        format!("{HELP_PAGES}{page}:{category}")
    }
}

/// Answers a click below a list of [`help`]. The buttons hold all it needs, so
/// they work for as long as the message does, also after a restart.
pub(crate) fn turn_help_page(interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
    Box::pin(async move {
        let ctx = ComponentCtx::new(Ctx::new(interaction)?)?;
        let chosen: Vec<String> = ctx.values().unwrap_or_default();
        let view = HelpView::clicked(ctx.custom_id(), chosen.first().map(String::as_str));
        ctx.update(help_reply(&ctx, None, view).await.replace_message())
            .await?;
        Ok(())
    })
}

/// The categories of the bot's slash commands, sorted.
fn categories(commands: &[CommandInfo]) -> Vec<&str> {
    let mut names: Vec<&str> = commands
        .iter()
        .filter_map(|command| command.category.as_deref())
        .collect();
    names.sort_unstable();
    names.dedup();
    names
}

/// The answer of `/help`.
async fn help_reply(ctx: &Ctx, query: Option<&str>, mut view: HelpView) -> Reply {
    let translator = translator(ctx);
    let mut all = ctx.commands();
    let guild = ctx.maybe_guild_id();
    // Prefix-only commands have no slash form to show here.
    all.retain(|command| {
        command.kind == CommandKind::Slash && !command.prefix_only && command.is_in(guild)
    });
    let any = !all.is_empty();
    let mut title = translator.show_key(HELP_TITLE, "Commands");
    if let Some(query) = query.map(|query| query.trim().trim_start_matches('/').trim()) {
        // Hidden commands are never listed; asked for by name, the owners see
        // them and everyone else gets the answer for an unknown command.
        // Owner-only commands are shown to the owners only, listed or not.
        let owner = is_owner(ctx);
        remove_unlisted(&mut all, owner, owner);
        all.retain(|command| is_at(&command.name, query) || is_at(command.shown_name(), query));
        match all.as_slice() {
            [] => {
                return Embed::new()
                    .description(translator.show_key(HELP_UNKNOWN, "There is no such command."))
                    .into();
            }
            [command] if command.name == query || command.shown_name() == query => {
                let mut description = command.description.clone();
                if is_off(ctx, command.scope, &mut Vec::new())
                    .await
                    .unwrap_or(false)
                {
                    let off = translator.show_key(
                        crate::texts::PLUGIN_DISABLED,
                        "This feature is turned off in this server.",
                    );
                    description.push_str(&format!("\n\n*{off}*"));
                }
                let options = option_lines(&translator, &command.options);
                push_help(&mut description, command, &options);
                return Embed::new()
                    .title(format!("/{}", command.shown_name()))
                    .description(description)
                    .into();
            }
            _ => title = format!("/{query}"),
        }
    } else {
        all = retain_available(ctx, all).await;
    }
    if all.is_empty() {
        let nothing = if any {
            translator.show_key(HELP_NONE, "There are no commands you can use here.")
        } else {
            translator.show_key(HELP_EMPTY, "This bot has no slash commands.")
        };
        return Embed::new().title(title).description(nothing).into();
    }
    let in_category =
        |command: &CommandInfo, key| command.category.as_deref().map(CategoryKey::of) == Some(key);
    // A category that is gone, or has nothing for this member any more.
    view.category = view
        .category
        .filter(|key| all.iter().any(|command| in_category(command, *key)));
    let menu = category_menu(&translator, &all, view);
    if let Some(key) = view.category {
        all.retain(|command| in_category(command, key));
    }
    let pages = paginate(by_category(all, |command| {
        if command.description.is_empty() {
            command.mention()
        } else {
            format!("{}: {}", command.mention(), command.description)
        }
    }));
    let count = pages.len();
    let page = view.page.clamp(1, count);
    let mut embed = Embed::new()
        .title(title)
        .description(pages[page - 1].join("\n"));
    if count == 1 && view.category.is_none() {
        return embed.into();
    }
    embed = embed.footer(page_text(&translator, page, count));
    let mut reply = Reply::new().embed(embed);
    // The list of one command's subcommands has no buttons: the click would
    // not know the command.
    if query.is_some() {
        return reply;
    }
    if let Some(menu) = menu {
        reply = reply.component(Component::row([menu]));
    }
    if count > 1 {
        let previous = translator.show_key(crate::texts::PAGE_PREVIOUS, "Back");
        let next = translator.show_key(crate::texts::PAGE_NEXT, "Next");
        reply = reply.component(Component::row([
            Button::primary(previous, view.button(page - 1))
                .emoji("◀️")
                .disabled_if(page == 1),
            Button::primary(next, view.button(page + 1))
                .emoji("▶️")
                .disabled_if(page == count),
        ]));
    }
    reply
}

/// The menu to choose one of the categories in `shown`; `None` when there are
/// fewer than two.
fn category_menu(translator: &Translator, shown: &[CommandInfo], view: HelpView) -> Option<Select> {
    // discord: developers/components/reference.mdx, "String Select": at most
    // 25 options, one of which is for all.
    const MAX: usize = 24;
    let shown = categories(shown);
    if shown.len() < 2 {
        return None;
    }
    let every = translator.show_key(HELP_ALL, "All commands");
    let options = shown.iter().take(MAX).map(|name| {
        // discord: the same page: a label has at most 100 characters.
        let label: String = name.chars().take(100).collect();
        let key = CategoryKey::of(name);
        SelectOption::new(label, key.to_string()).selected_if(view.category == Some(key))
    });
    let all = SelectOption::new(every, EVERY_CATEGORY).selected_if(view.category.is_none());
    Some(Select::string(HELP_MENU).options(std::iter::once(all).chain(options)))
}

/// "Page 1 of 3".
fn page_text(translator: &Translator, page: usize, count: usize) -> String {
    let number = |number: usize| u64::try_from(number).unwrap_or(0);
    let numbers = [("page", number(page)), ("pages", number(count))];
    translator.show(&text(HELP_PAGE, &numbers), || {
        format!("Page {page} of {count}")
    })
}

/// Adds the command's own help text and then `rest` to `description`. The
/// help text is cut to what `rest` leaves of an embed's description; were
/// the whole still too long, its end is cut, as a list that lacks its last
/// lines helps more than an error.
fn push_help(description: &mut String, command: &CommandInfo, rest: &str) {
    const MAX_HELP: usize = 2000;
    const GAP: &str = "\n\n";
    if let Some(help) = &command.help {
        let taken = description.chars().count() + GAP.len() + rest.chars().count();
        let room = MAX_DESCRIPTION_CHARS.saturating_sub(taken).min(MAX_HELP);
        let help = rda_model::format::truncate(help, room);
        if !help.is_empty() {
            description.push_str(GAP);
            description.push_str(&help);
        }
    }
    description.push_str(rest);
    if description.chars().count() > MAX_DESCRIPTION_CHARS {
        *description = rda_model::format::truncate(description, MAX_DESCRIPTION_CHARS).into_owned();
    }
}

/// The options of a command below their heading; nothing without options.
fn option_lines(translator: &Translator, options: &[CommandOptionInfo]) -> String {
    if options.is_empty() {
        return String::new();
    }
    let required = translator.show_key(HELP_REQUIRED, "required");
    let mut lines = format!("\n\n**{}**", translator.show_key(HELP_OPTIONS, "Options"));
    for option in options {
        lines.push_str(&format!(
            "\n`{}`: {}",
            option.localized_name, option.description
        ));
        if option.required {
            lines.push_str(&format!(" ({required})"));
        }
    }
    lines
}

/// Whether the command `name` is the one at `query` or below it.
fn is_at(name: &str, query: &str) -> bool {
    name == query
        || name
            .strip_prefix(query)
            .is_some_and(|rest| rest.starts_with(' '))
}

/// The commands of `all` for a list: those the user can use here. When the
/// store cannot say which plugins are on, their commands are shown: help must
/// work above all.
async fn retain_available(ctx: &Ctx, mut all: Vec<CommandInfo>) -> Vec<CommandInfo> {
    remove_unlisted(&mut all, false, is_owner(ctx));
    retain_permitted(ctx, &mut all);
    let mut available = Vec::with_capacity(all.len());
    let mut known = Vec::new();
    for command in all {
        match is_off(ctx, command.scope, &mut known).await {
            Ok(true) => {}
            Ok(false) => available.push(command),
            Err(error) => {
                tracing::warn!(%error, "help cannot tell which plugins are on in the server");
                if let Some(scope) = command.scope {
                    known.push((scope, false));
                }
                available.push(command);
            }
        }
    }
    available
}

/// Removes the entries this user does not get to see from `entries`:
/// hidden commands and subcommands unless `show_hidden`, and those only
/// the owners may use unless the user is an `owner`.
fn remove_unlisted(entries: &mut Vec<CommandInfo>, show_hidden: bool, owner: bool) {
    entries.retain(|entry| (show_hidden || !entry.hidden) && (owner || !entry.owners_only));
}

/// The lines `line` makes of `entries`, ordered by category: commands
/// without one first, then the categories by name, each below its heading.
/// A heading is part of the line of its first command, so a page never
/// ends with one.
fn by_category(
    mut entries: Vec<CommandInfo>,
    line: impl Fn(&CommandInfo) -> String,
) -> impl Iterator<Item = String> {
    // Stable: the commands of a category keep their order.
    entries.sort_by(|a, b| a.category.cmp(&b.category));
    let mut current = None;
    let lines: Vec<String> = entries
        .iter()
        .map(|entry| {
            let line = line(entry);
            if entry.category == current {
                return line;
            }
            let heading = entry.category.as_deref().unwrap_or_default();
            let line = format!("**{heading}**\n{line}");
            current.clone_from(&entry.category);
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
    use std::sync::Arc;

    use super::*;
    use crate::interaction::builder::GroupBuilder;
    use crate::interaction::command::Command;
    use crate::interaction::commands::describe;
    use crate::interaction::router::Listed;

    #[test]
    fn pages_hold_twenty_lines_or_four_thousand_characters() {
        let pages = paginate((0..45).map(|n| format!("line {n}")));
        assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [20, 20, 5]);
        let pages = paginate((0..5).map(|_| "x".repeat(1500)));
        assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 1]);
        assert_eq!(paginate(std::iter::empty()).len(), 1);
    }

    #[test]
    fn a_long_help_text_leaves_room_for_the_options() {
        let help = |options: usize| {
            let mut spec = CommandSpec::slash("search", "Searches the archive");
            for number in 0..options {
                let name = format!("option-{number}");
                spec = spec.option(CommandOption::string(name, "x".repeat(100)));
            }
            let command = CommandBuilder::from_spec(spec).help("y".repeat(3000));
            let command = command.handler(async |_: Ctx| Ok(()));
            let commands = describe(&listed(vec![Arc::new(command)]), None);
            let mut description = commands[0].description.clone();
            let options = option_lines(&Translator::default(), &commands[0].options);
            push_help(&mut description, &commands[0], &options);
            description
        };
        let short = help(1);
        assert_eq!(short.matches('y').count(), 1999, "cut to 2000 with the `…`");
        assert!(short.ends_with(&"x".repeat(100)));
        let long = help(25);
        assert_eq!(long.chars().count(), MAX_DESCRIPTION_CHARS);
        assert!(long.contains("yyy…"), "{long}");
        assert!(long.contains("`option-24`"), "{long}");

        let mut description = "z".repeat(100);
        let command = CommandBuilder::slash("a", "b").handler(async |_: Ctx| Ok(()));
        let commands = describe(&listed(vec![Arc::new(command)]), None);
        push_help(&mut description, &commands[0], &"x".repeat(5000));
        assert_eq!(description.chars().count(), MAX_DESCRIPTION_CHARS);
    }

    fn listed(commands: Vec<std::sync::Arc<dyn Command>>) -> Vec<Listed> {
        commands
            .into_iter()
            .map(|command| Listed::new(command, None))
            .collect()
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
                .description_localization(Locale::De, "Fügt ein Tag hinzu")
                .name_localization(Locale::De, "neu")
                .option(
                    CommandOption::string("text", "What it says")
                        .name_localization(Locale::De, "inhalt")
                        .required(),
                ),
            )
            .option(CommandOption::new(
                rda_model::command::OptionKind::SubCommand,
                "list",
                "Lists the tags",
            ));
        let build = |spec| -> Arc<dyn Command> {
            Arc::new(CommandBuilder::from_spec(spec).handler(async |_: Ctx| Ok(())))
        };
        let commands = describe(
            &listed(vec![
                build(CommandSpec::slash("roll", "Rolls a die")),
                build(tag),
                build(CommandSpec::user("Show Avatar")),
            ]),
            Some("de"),
        );
        let names: Vec<(&str, &str)> = commands
            .iter()
            .map(|command| (command.name.as_str(), command.root()))
            .collect();
        assert_eq!(
            names,
            [
                ("Show Avatar", "Show Avatar"),
                ("roll", "roll"),
                ("tag add", "tag"),
                ("tag list", "tag")
            ]
        );
        assert_eq!(commands[2].description, "Fügt ein Tag hinzu");
        assert_eq!(commands[2].localized_name, "tag neu");
        assert_eq!(commands[3].localized_name, "tag list");
        let option = &commands[2].options[0];
        assert_eq!(
            (option.name.as_str(), option.localized_name.as_str()),
            ("text", "inhalt")
        );
        let lines = option_lines(&Translator::default(), &commands[2].options);
        assert!(lines.contains("`inhalt`"), "{lines}");
        assert!(commands[2].options[0].required);
        assert_eq!(commands[3].description, "Lists the tags");
        assert_eq!(commands[0].mention(), "`Show Avatar`");
        assert_eq!(commands[2].mention(), "`/tag neu`", "as the user sees it");
    }

    #[test]
    fn a_click_names_the_page_and_the_category() {
        let view = |page, category| HelpView { page, category };
        assert_eq!(HelpView::clicked("rda:help:2:-", None), view(2, None));
        assert_eq!(
            HelpView::clicked("rda:help:3:00c0ffee", None),
            view(3, Some(CategoryKey(0x00c0_ffee)))
        );
        assert_eq!(HelpView::clicked(HELP_MENU, Some("4")), view(1, None));
        assert_eq!(HelpView::clicked(HELP_MENU, Some("-")), view(1, None));
        assert_eq!(HelpView::clicked("rda:help:what", None), view(1, None));
        for asked in [view(2, None), view(3, Some(CategoryKey::of("Fun")))] {
            assert_eq!(HelpView::clicked(&asked.button(asked.page), None), asked);
        }
    }

    #[test]
    fn categories_come_after_commands_without_one_below_their_headings() {
        let handler = async |_: Ctx| Ok(());
        let tag = GroupBuilder::new("tag", "Manages tags")
            .category("Fun")
            .subcommand(CommandBuilder::slash("add", "Adds a tag").handler(handler))
            .subcommand(CommandBuilder::slash("list", "Lists the tags").handler(handler))
            .build();
        let ban = CommandBuilder::slash("ban", "Bans a member").category("Moderation");
        let commands = describe(
            &listed(vec![
                Arc::new(ban.handler(handler)),
                Arc::new(tag),
                Arc::new(CommandBuilder::slash("roll", "Rolls a die").handler(handler)),
            ]),
            None,
        );
        let lines: Vec<String> = by_category(commands, |entry| entry.name.clone()).collect();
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
        let handler = async |_: Ctx| Ok(());
        let tag = GroupBuilder::new("tag", "Manages tags")
            .subcommand(CommandBuilder::slash("add", "Adds a tag").handler(handler))
            .subcommand(
                CommandBuilder::slash("purge", "Removes every tag")
                    .hidden()
                    .handler(handler),
            )
            .build();
        let listed = listed(vec![
            Arc::new(CommandBuilder::slash("roll", "Rolls a die").handler(handler)),
            Arc::new(tag),
            Arc::new(register()),
            Arc::new(servers().hidden_if(false)),
        ]);
        let paths = |show_hidden: bool, owner: bool| {
            let mut all = describe(&listed, None);
            remove_unlisted(&mut all, show_hidden, owner);
            all.into_iter().map(|entry| entry.name).collect::<Vec<_>>()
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

    #[test]
    fn a_member_needs_the_permissions_of_the_command_and_its_groups() {
        use rda_model::permissions::Permissions;
        let handler = async |_: Ctx| Ok(());
        let commands = describe(
            &listed(vec![
                Arc::new(
                    GroupBuilder::new("mod", "Moderation")
                        .permissions(Permissions::KICK_MEMBERS)
                        .subcommand(
                            CommandBuilder::slash("ban", "Bans")
                                .permissions(Permissions::BAN_MEMBERS)
                                .handler(handler),
                        )
                        .build(),
                ),
                Arc::new(register()),
            ]),
            None,
        );
        let ban = Permissions::KICK_MEMBERS | Permissions::BAN_MEMBERS;
        assert_eq!(commands[0].permissions, ban);
        assert!(commands[0].allows(ban) && !commands[0].allows(Permissions::BAN_MEMBERS));
        assert!(commands[0].allows(Permissions::ADMINISTRATOR));
        assert!(!commands[1].allows(ban), "for administrators only");
    }
}

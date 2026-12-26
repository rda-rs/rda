//! The `help` command for messages.

use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_http::builders::Embed;
use rda_model::command::{CommandOption, CommandSpec};
use rda_model::user::Locale;

use super::{
    HELP_ALIASES, HELP_EMPTY_PREFIX, HELP_TITLE, HELP_UNKNOWN, HELP_USAGE, by_category, is_at,
    option_lines, page_text, paginate, remove_unlisted, retain_available, translator,
};
use crate::error::{Error, Result};
use crate::interaction::IncomingInteraction;
use crate::interaction::command::Command;
use crate::interaction::commands::{CommandInfo, CommandOptionInfo, describe, is_owner, prefix_at};
use crate::interaction::ctx::Ctx;
use crate::interaction::prefix::{PrefixArgKind, PrefixSpec};
use crate::interaction::router::{Catalog, Listed};

/// The `help` prefix command (`!help`): lists the commands messages can
/// invoke, with their descriptions, and shows one command in detail.
///
/// - `!help` lists every prefix command and subcommand of a prefix group
///   (`!config set`), sorted and split into pages of at most 20 lines;
///   `!help 2` shows the second page.
/// - `!help roll` or `!help config set` (names or aliases) shows the
///   description, how to use it, its aliases and its options. A group
///   shows its subcommands. The usage line (`!ban <user> [reason...]`)
///   shows `<required>` and `[optional]` parameters, `<name...>` for one
///   that takes the rest of the text or several values, `[--name]` for a
///   flag, and a hint for values typed in a special way
///   (`<code (code block)>`, `<fields (key=value ...)>`); see
///   [`PrefixArg`](crate::interaction::prefix::PrefixArg).
///
/// Commands are written with the prefix the user typed, so `?help`
/// lists `?roll`. Like the slash [`help`](super::help), the list leaves out
/// commands of plugins that are off in the server and, when the member's
/// permissions are known, those the member may not use. Hidden and owner-only commands follow the rules of
/// [`help`](super::help): hidden ones are never listed (shown by name to
/// the owners only), owner-only ones are shown to the owners only. The
/// descriptions are the commands' default ones, since a message carries
/// no user locale; the framework texts come in English, or in the
/// client's default locale with [`ClientBuilder::locales`] (German is
/// built in).
///
/// It is a prefix-only command: it is never registered with Discord, so
/// it can be added next to the slash [`help`](super::help), which lists
/// the slash commands.
///
/// ```
/// use rda::builtins::{help, prefix_help};
/// use rda::interaction::command::Command;
///
/// let commands = (help(), prefix_help());
/// assert!(commands.1.is_prefix_only());
/// ```
///
#[cfg_attr(
    all(feature = "i18n", feature = "gateway", not(target_arch = "wasm32")),
    doc = "[`ClientBuilder::locales`]: crate::client::ClientBuilder::locales"
)]
#[cfg_attr(
    not(all(feature = "i18n", feature = "gateway", not(target_arch = "wasm32"))),
    doc = "[`ClientBuilder::locales`]: crate#feature-flags"
)]
pub fn prefix_help() -> PrefixHelp {
    PrefixHelp {
        prefix: PrefixSpec::new("help"),
    }
}

/// The `help` prefix command; see [`prefix_help`].
#[derive(Clone, Debug)]
pub struct PrefixHelp {
    prefix: PrefixSpec,
}

impl PrefixHelp {
    /// Also answers to `aliases` (`!commands`), besides `help`.
    #[must_use]
    pub fn aliases<S: Into<String>>(mut self, aliases: impl IntoIterator<Item = S>) -> Self {
        self.prefix = self.prefix.aliases(aliases);
        self
    }
}

impl Command for PrefixHelp {
    fn spec(&self) -> CommandSpec {
        CommandSpec::slash("help", "Lists the bot's commands")
            .description_localization(Locale::De, "Zeigt die Befehle des Bots")
            .option(
                CommandOption::string("command", "A command to show in detail")
                    .description_localization(
                        Locale::De,
                        "Ein Befehl, der ausführlich gezeigt wird",
                    ),
            )
    }

    fn call(&self, _: IncomingInteraction) -> BoxFuture<'static, Result> {
        // Never registered with Discord, so no interaction reaches it.
        Box::pin(async { Err(Error::internal("the prefix help received an interaction")) })
    }

    fn prefix(&self) -> Option<PrefixSpec> {
        Some(self.prefix.clone())
    }

    fn is_prefix_only(&self) -> bool {
        true
    }

    fn call_prefix(&self, ctx: Ctx) -> BoxFuture<'static, Result> {
        Box::pin(async move {
            let embed = help_embed(&ctx).await;
            ctx.reply(embed).await?;
            Ok(())
        })
    }
}

/// The answer of `!help` with the text after it.
async fn help_embed(ctx: &Ctx) -> Embed {
    let translator = translator(ctx);
    let (trigger, arguments) = ctx
        .message_source()
        .map(|source| (source.trigger.clone(), source.arguments.trim().to_owned()))
        .unwrap_or_default();
    let listed: Vec<Listed> = ctx
        .states()
        .get::<Catalog>()
        .map(|catalog| catalog.listed())
        .unwrap_or_default()
        .into_iter()
        .filter(|listed| listed.command.prefix().is_some())
        .collect();
    let mut all = describe(&listed, None);
    let guild = ctx.maybe_guild_id();
    all.retain(|command| command.is_in(guild));
    let (query, page) = match arguments.parse::<i64>() {
        Ok(page) => (None, page),
        Err(_) if arguments.is_empty() => (None, 1),
        Err(_) => (Some(canonical(&listed, &arguments)), 1),
    };
    if query.is_some() {
        let owner = is_owner(ctx);
        remove_unlisted(&mut all, owner, owner);
    } else {
        all = retain_available(ctx, all).await;
    }
    let mut title = translator.show_key(HELP_TITLE, "Commands");
    if let Some(query) = query {
        let Some(query) = query else {
            return unknown(&translator);
        };
        all.retain(|entry| is_at(&entry.name, &query));
        match all.as_slice() {
            [] => return unknown(&translator),
            [entry] if entry.name == query => {
                return detail(
                    &translator,
                    &trigger,
                    entry,
                    &typed_name(&listed, &query),
                    spec_at(&listed, &query).as_ref(),
                );
            }
            _ => title = format!("{trigger}{query}"),
        }
    }
    if all.is_empty() {
        let empty = translator.show_key(HELP_EMPTY_PREFIX, "This bot has no prefix commands.");
        return Embed::new().title(title).description(empty);
    }
    let pages = paginate(by_category(all, |entry| {
        if entry.description.is_empty() {
            format!("`{trigger}{}`", entry.name)
        } else {
            format!("`{trigger}{}`: {}", entry.name, entry.description)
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
        embed = embed.footer(page_text(&translator, index, count));
    }
    embed
}

fn unknown(translator: &crate::texts::Translator) -> Embed {
    Embed::new().description(translator.show_key(HELP_UNKNOWN, "There is no such command."))
}

/// One command in detail: description, usage, aliases and options.
fn detail(
    translator: &crate::texts::Translator,
    trigger: &str,
    entry: &CommandInfo,
    name: &str,
    spec: Option<&PrefixSpec>,
) -> Embed {
    let usage = usage_line(trigger, entry, name, spec);
    let aliases = spec.map(|spec| spec.aliases.as_slice()).unwrap_or_default();
    // The parameters as typed when the command says, else the slash
    // options.
    let options: Vec<CommandOptionInfo> = match spec.and_then(|spec| spec.args.as_ref()) {
        Some(args) => args
            .iter()
            .map(|arg| {
                let name = match arg.kind {
                    PrefixArgKind::Flag | PrefixArgKind::ValueFlag => {
                        format!("--{}", arg.name)
                    }
                    _ => arg.name.clone(),
                };
                CommandOptionInfo {
                    localized_name: name.clone(),
                    name,
                    description: arg.description.clone(),
                    required: arg.required,
                }
            })
            .collect(),
        None => entry.options.clone(),
    };
    let mut description = entry.description.clone();
    description.push_str(&format!(
        "\n\n**{}**: `{usage}`",
        translator.show_key(HELP_USAGE, "Usage")
    ));
    if !aliases.is_empty() {
        let aliases: Vec<String> = aliases.iter().map(|alias| format!("`{alias}`")).collect();
        description.push_str(&format!(
            "\n**{}**: {}",
            translator.show_key(HELP_ALIASES, "Aliases"),
            aliases.join(", ")
        ));
    }
    description.push_str(&option_lines(translator, &options));
    Embed::new()
        .title(format!("{trigger}{}", entry.name))
        .description(description)
}

/// The path of registered names that `words` (names or aliases, any
/// case) name; `None` when a word names nothing.
fn canonical(listed: &[Listed], words: &str) -> Option<String> {
    let mut words = words.split_whitespace();
    let first = words.next()?;
    let mut command: Arc<dyn Command> = listed
        .iter()
        .map(|listed| Arc::clone(&listed.command))
        .find(|command| named(command.as_ref(), first))?;
    let mut path = vec![command.spec().name().to_owned()];
    for word in words {
        let subcommands = command.prefix_subcommands();
        if subcommands.is_empty() {
            return None;
        }
        command = subcommands
            .into_iter()
            .find(|sub| named(sub.as_ref(), word))?;
        path.push(command.spec().name().to_owned());
    }
    Some(path.join(" "))
}

/// Whether `command` answers to `word` from messages.
fn named(command: &dyn Command, word: &str) -> bool {
    command.prefix().is_some_and(|spec| {
        std::iter::once(&spec.name)
            .chain(&spec.aliases)
            .any(|name| name.eq_ignore_ascii_case(word))
    })
}

/// How the command of `entry` is typed after `trigger`: from the
/// parameters its prefix form lists, else from its slash options.
fn usage_line(trigger: &str, entry: &CommandInfo, name: &str, spec: Option<&PrefixSpec>) -> String {
    let mut usage = format!("{trigger}{name}");
    match spec.and_then(|spec| spec.args.as_ref()) {
        Some(args) => {
            for arg in args {
                usage.push_str(&format!(" {arg}"));
            }
        }
        None => {
            for option in &entry.options {
                let name = &option.localized_name;
                if option.required {
                    usage.push_str(&format!(" <{name}>"));
                } else {
                    usage.push_str(&format!(" [{name}]"));
                }
            }
        }
    }
    usage
}

/// The prefix form of the command at `path` (registered names).
fn spec_at(listed: &[Listed], path: &str) -> Option<PrefixSpec> {
    let words: Vec<&str> = path.split(' ').collect();
    let (first, path) = words.split_first()?;
    let command = listed
        .iter()
        .map(|listed| &listed.command)
        .find(|command| command.spec().name() == *first)?;
    prefix_at(command, path)
}

/// The command at `path` as a usage line shows it: a subcommand that runs
/// by default can be left out, so it is in brackets (`tag [show]`).
fn typed_name(listed: &[Listed], path: &str) -> String {
    let mut above = String::new();
    let mut shown = Vec::new();
    for word in path.split(' ') {
        let default = spec_at(listed, &above).and_then(|group| group.default_subcommand);
        if default.as_deref() == Some(word) {
            shown.push(format!("[{word}]"));
        } else {
            shown.push(word.to_owned());
        }
        if !above.is_empty() {
            above.push(' ');
        }
        above.push_str(word);
    }
    shown.join(" ")
}

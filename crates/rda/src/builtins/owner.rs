//! The owner-only built-ins: `register` and `servers`.

use std::fmt;

use rda_base::rt::BoxFuture;
use rda_http::commands::{CommandSync, RegisteredCommand, SyncReport};
use rda_model::command::{ChoiceValue, CommandKind, CommandOption, CommandSpec};
use rda_model::permissions::Permissions;
use rda_model::user::Locale;

use super::{text, translator};
use crate::error::Result;
use crate::interaction::IncomingInteraction;
use crate::interaction::builder::{BuiltCommand, CommandBuilder};
use crate::interaction::command::{Command, Defer, RequiredPermissions, ResponseSettings};
use crate::interaction::ctx::Ctx;
use crate::interaction::mention::CommandIds;
use crate::interaction::prefix::{PrefixSpec, prefix_arguments};
use crate::interaction::router::Catalog;
use crate::interaction::scope::Scope;
use crate::texts::{Text, Translator, Value};

/// The key of the summary of a global sync.
pub(crate) const REGISTER_GLOBAL: &str = "rda-register-global";
/// The key of the summary of a sync to the current server.
pub(crate) const REGISTER_GUILD: &str = "rda-register-guild";
/// The key of the answer when nothing had to change.
pub(crate) const REGISTER_UNCHANGED: &str = "rda-register-unchanged";
/// The key of the answer after the server's commands were removed.
pub(crate) const REGISTER_CLEARED: &str = "rda-register-cleared";
/// The key of the answer after the global commands were removed.
pub(crate) const REGISTER_CLEARED_GLOBAL: &str = "rda-register-cleared-global";
/// The key of the answer to `register clear-global` without `confirm`.
pub(crate) const REGISTER_CONFIRM: &str = "rda-register-confirm";
/// The key of the answer to `register guild` and `register clear-guild`
/// without `confirm`, when the server has commands of its own.
pub(crate) const REGISTER_FOREIGN: &str = "rda-register-foreign";
/// The key of the answer when the sync failed.
pub(crate) const REGISTER_FAILED: &str = "rda-register-failed";
/// The key of the answer to an argument `register` does not know.
pub(crate) const REGISTER_USAGE: &str = "rda-register-usage";
/// The key of the number of servers.
pub(crate) const SERVERS_COUNT: &str = "rda-servers-count";
/// The key of the approximate number of servers.
pub(crate) const SERVERS_ABOUT: &str = "rda-servers-about";
/// The key of a server's member count.
pub(crate) const SERVERS_MEMBERS: &str = "rda-servers-members";
/// The key of the line for the servers not listed.
pub(crate) const SERVERS_MORE: &str = "rda-servers-more";
/// The key of the heading when only some servers were read.
pub(crate) const SERVERS_FIRST: &str = "rda-servers-first";

/// The most characters of an answer.
// discord: developers/resources/message.mdx, "Create Message": message
// contents are "up to 2000 characters".
const MESSAGE_CHARS: usize = 2000;
/// The most commands `register` names before it removes them.
const FOREIGN: usize = 30;
/// The most servers `servers` lists by name.
const LISTED: usize = 10;
/// The most servers one page of `GET /users/@me/guilds` holds.
// discord: developers/resources/user.mdx, "Get Current User Guilds":
// `limit` is 1-200.
const PAGE: u64 = 200;
/// The most pages `servers` reads, so a very large bot does not spend
/// hundreds of requests on one answer.
const PAGES: usize = 5;

/// A ready-made command that is a slash command and, when the client has
/// [prefixes](crate::interaction::prefix) set up, a prefix command of the
/// same name: [`register`] and [`servers`]. Register it like any command.
///
/// The prefix form exists so an owner can reach the command before the
/// slash command is registered, or in a server where Discord hides it.
///
/// Both commands are hidden from [`help`](super::help) listings (see
/// [`Command::is_hidden`]); [`hidden_if`](Self::hidden_if)`(false)` lists
/// them like any other command.
#[derive(Clone)]
pub struct BuiltinCommand {
    command: BuiltCommand,
    prefix: PrefixSpec,
    run: fn(Ctx) -> BoxFuture<'static, Result>,
    hidden: bool,
}

impl BuiltinCommand {
    /// The command from `spec`, run by `run` for slash and prefix uses
    /// alike, allowed to the owners only.
    fn owners_only(spec: CommandSpec, run: fn(Ctx) -> BoxFuture<'static, Result>) -> Self {
        let prefix = PrefixSpec::new(spec.name());
        // Only the owners may run it, so Discord shows the slash command
        // to server administrators only; the prefix form needs no
        // permission, since the owners need not be administrators.
        let spec = spec.default_member_permissions(Permissions::empty());
        let command = CommandBuilder::from_spec(spec)
            .owners_only()
            .defer(Defer::Ephemeral)
            .handler(move |ctx: Ctx| run(ctx));
        Self {
            command,
            prefix,
            run,
            hidden: true,
        }
    }

    /// Hides the command from [`help`](super::help) listings if
    /// `condition` is true, as it is by default, and lists it if it is
    /// false. Either way the command works the same and stays limited to
    /// the bot's owners.
    ///
    /// ```
    /// use rda::builtins::{register, servers};
    /// use rda::interaction::command::Command;
    ///
    /// assert!(register().is_hidden());
    /// assert!(!servers().hidden_if(false).is_hidden());
    /// ```
    #[must_use]
    pub fn hidden_if(mut self, condition: bool) -> Self {
        self.hidden = condition;
        self
    }
}

impl fmt::Debug for BuiltinCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuiltinCommand")
            .field("command", &self.command)
            .field("prefix", &self.prefix)
            .field("hidden", &self.hidden)
            .finish_non_exhaustive()
    }
}

impl Command for BuiltinCommand {
    fn spec(&self) -> CommandSpec {
        self.command.spec()
    }

    fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        self.command.call(interaction)
    }

    fn autocomplete(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        self.command.autocomplete(interaction)
    }

    fn settings(&self) -> ResponseSettings {
        self.command.settings()
    }

    fn permissions(&self) -> RequiredPermissions {
        self.command.permissions()
    }

    fn scope(&self) -> Scope {
        self.command.scope()
    }

    fn prefix(&self) -> Option<PrefixSpec> {
        Some(self.prefix.clone())
    }

    fn call_prefix(&self, ctx: Ctx) -> BoxFuture<'static, Result> {
        (self.run)(ctx)
    }

    fn is_hidden(&self) -> bool {
        self.hidden
    }
}

/// What `register` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    /// Syncs the global commands.
    Global,
    /// Syncs the commands to the current server.
    Guild {
        /// Whether `confirm` was given; without it nothing happens when the
        /// server has commands of its own.
        confirmed: bool,
    },
    /// Removes the current server's commands.
    ClearGuild {
        /// As for [`Guild`](Self::Guild).
        confirmed: bool,
    },
    /// Removes the global commands, once `confirmed`.
    ClearGlobal {
        /// Whether `confirm` was given; without it nothing is removed.
        confirmed: bool,
    },
}

/// The word that confirms a removal.
const CONFIRM: &str = "confirm";

impl Target {
    /// The target named by the prefix arguments `argument` (`None` for no
    /// argument): a target word, and `confirm` after one that can remove
    /// commands.
    fn parse(argument: Option<&str>) -> Option<Self> {
        let mut words = argument.unwrap_or_default().split_whitespace();
        let name = words.next();
        match (words.next(), words.next()) {
            (None, _) => Self::from_name(name, false),
            (Some(CONFIRM), None) => {
                Self::from_name(name, true).filter(|target| *target != Self::Global)
            }
            _ => None,
        }
    }

    /// The target named `name` (`None` for the default, a global sync);
    /// `confirmed` is the `confirm` option of the slash command.
    fn from_name(name: Option<&str>, confirmed: bool) -> Option<Self> {
        match name.map(str::trim).unwrap_or_default() {
            "" | "global" => Some(Self::Global),
            "guild" => Some(Self::Guild { confirmed }),
            "clear-guild" => Some(Self::ClearGuild { confirmed }),
            "clear-global" => Some(Self::ClearGlobal { confirmed }),
            _ => None,
        }
    }
}

/// The `register` command, for the bot's owners: syncs the bot's
/// application commands with Discord on demand.
///
/// - `register` (or `/register` without options) syncs the commands
///   globally, like the client does at start-up.
/// - `register guild` (`/register target:guild`) syncs them to the
///   current server, where changes show at once; for testing.
/// - `register clear-guild` (`/register target:clear-guild`) removes every
///   command registered in the current server, for example the copies a
///   `register guild` left behind.
///
///   Both ask first when the server has commands that are not the bot's, made
///   with [`Ctx::guild_commands`](crate::interaction::ctx::Ctx::guild_commands),
///   since they would be gone: the answer names them, and
///   `register guild confirm` or `register clear-guild confirm` goes on.
/// - `register clear-global confirm` (`/register target:clear-global
///   confirm:True`) removes every global command of the bot, in every
///   server and DM at once. Since that affects all users together, it
///   needs the confirmation: without `confirm` the command only explains
///   what it would do and how to confirm, and removes nothing. The
///   commands come back with the next global sync: `register`, or the
///   client's sync at start-up.
///
/// The answer sums up the sync: how many commands were created, updated
/// and deleted, or that nothing had to change. The commands synced are the
/// ones registered with the client (or router), plugins' included, as
/// [`/help`](super::help) lists them; an entry point command goes only
/// into a global sync, since Discord refuses it in a server. A sync that
/// would remove more than 20% of the registered commands (and more than
/// three) is refused, as at start-up; the answer then says so. Removing
/// the commands on purpose is what `clear-guild` and the confirmed
/// `clear-global` are for: they are the explicit form of allowing a mass
/// delete, so these guards do not apply to them.
///
/// Only the bot's owners may use it: the owner, admins and developers of
/// the application's team, or its owner (read from Discord when the
/// client starts), or the
/// users given to [`ClientBuilder::owners`]. Anyone else gets the
/// framework's refusal, "Only the bot's owners can use this." Discord
/// shows the slash command to server administrators only; the prefix form
/// (`!register guild`, with prefixes set up) works for the owners
/// anywhere, also before the slash command exists.
///
/// The answer to the slash command is ephemeral; the answer to the prefix
/// command is an ordinary reply.
///
#[cfg_attr(
    all(feature = "gateway", not(target_arch = "wasm32")),
    doc = "[`ClientBuilder::owners`]: crate::client::ClientBuilder::owners"
)]
#[cfg_attr(
    not(all(feature = "gateway", not(target_arch = "wasm32"))),
    doc = "[`ClientBuilder::owners`]: crate#feature-flags"
)]
pub fn register() -> BuiltinCommand {
    let spec = CommandSpec::slash("register", "Syncs the bot's commands with Discord")
        .description_localization(Locale::De, "Gleicht die Befehle des Bots mit Discord ab")
        .option(
            CommandOption::string("target", "Where to sync the commands (default: global)")
                .description_localization(
                    Locale::De,
                    "Wohin die Befehle übertragen werden (Standard: global)",
                )
                .choice("global", ChoiceValue::String("global".to_owned()))
                .choice("guild", ChoiceValue::String("guild".to_owned()))
                .choice("clear-guild", ChoiceValue::String("clear-guild".to_owned()))
                .choice(
                    "clear-global",
                    ChoiceValue::String("clear-global".to_owned()),
                ),
        )
        .option(
            CommandOption::boolean(
                "confirm",
                "Confirms a removal: of the global commands, or of a server's own",
            )
            .description_localization(
                Locale::De,
                "Bestätigt das Entfernen: der globalen Befehle oder der eigenen des Servers",
            ),
        );
    BuiltinCommand::owners_only(spec, |ctx| Box::pin(run_register(ctx)))
}

async fn run_register(ctx: Ctx) -> Result {
    let translator = translator(&ctx);
    let target = match prefix_arguments(&ctx) {
        Some(arguments) => Target::parse(Some(arguments)),
        None => {
            let name: Option<String> = ctx.option("target")?;
            let confirmed: Option<bool> = ctx.option(CONFIRM)?;
            Target::from_name(name.as_deref(), confirmed == Some(true))
        }
    };
    let Some(target) = target else {
        return answer(
            &ctx,
            translator.show_key(
                REGISTER_USAGE,
                "Use `register`, `register guild`, `register clear-guild` or \
                 `register clear-global confirm`.",
            ),
        )
        .await;
    };
    if target == (Target::ClearGlobal { confirmed: false }) {
        return answer(&ctx, confirm_text(&translator)).await;
    }
    let guild = match target {
        Target::Global | Target::ClearGlobal { .. } => None,
        Target::Guild { .. } | Target::ClearGuild { .. } => Some(ctx.guild_id()?),
    };
    let application = ctx.application_id().await?;
    let http = ctx.http();
    if let (
        Some(guild),
        Target::Guild { confirmed: false } | Target::ClearGuild { confirmed: false },
    ) = (guild, target)
    {
        let registered = match http.guild_commands(application, guild).list().await {
            Ok(registered) => registered,
            Err(error) => return answer(&ctx, failed(&translator, &error)).await,
        };
        let names = foreign(&ctx, &registered);
        if !names.is_empty() {
            return answer(&ctx, foreign_text(&translator, target, &names)).await;
        }
    }
    let message = match (target, guild) {
        (Target::ClearGuild { .. }, Some(guild)) => {
            match http.clear_commands(application, Some(guild)).await {
                Ok(()) => translator.show_key(REGISTER_CLEARED, "Removed this server's commands."),
                Err(error) => failed(&translator, &error),
            }
        }
        (Target::ClearGlobal { .. }, _) => match http.clear_commands(application, None).await {
            Ok(()) => {
                // No global command exists any more, so none can be
                // mentioned.
                if let Ok(ids) = ctx.states().get::<CommandIds>() {
                    ids.replace(&[]);
                }
                translator.show_key(
                    REGISTER_CLEARED_GLOBAL,
                    "Removed the bot's global commands. A global sync (`register`, or a \
                     restart) registers them again.",
                )
            }
            Err(error) => failed(&translator, &error),
        },
        (_, guild) => {
            let mut specs = ctx
                .states()
                .get::<Catalog>()
                .map(|catalog| catalog.specs(guild))
                .unwrap_or_default();
            let sync = match guild {
                Some(guild) => {
                    // discord: developers/interactions/application-commands.mdx,
                    // "Entry Point Commands": an entry point command can only
                    // be a global command.
                    specs.retain(|spec| spec.kind() != CommandKind::EntryPoint);
                    // The owner has seen what goes.
                    let confirmed = target == Target::Guild { confirmed: true };
                    CommandSync::guild(guild).allow_mass_delete_if(confirmed)
                }
                None => CommandSync::global(),
            };
            match http.sync_commands(application, &sync, &specs).await {
                Ok(report) => {
                    if guild.is_none()
                        && let Ok(ids) = ctx.states().get::<CommandIds>()
                    {
                        ids.replace(&report.commands);
                    }
                    summary(&translator, &report, specs.len(), guild.is_some())
                }
                Err(error) => failed(&translator, &error),
            }
        }
    };
    answer(&ctx, message).await
}

/// The answer to `register clear-global` without the confirmation.
fn confirm_text(translator: &Translator) -> String {
    translator.show_key(
        REGISTER_CONFIRM,
        "This removes every global command of the bot, in every server. To do \
         it, use `register clear-global confirm` (or \
         `/register target:clear-global confirm:True`).",
    )
}

/// The names of the commands in `registered` that the bot does not have.
fn foreign(ctx: &Ctx, registered: &[RegisteredCommand]) -> Vec<String> {
    let own = ctx
        .states()
        .get::<Catalog>()
        .map(|catalog| catalog.specs(ctx.maybe_guild_id()))
        .unwrap_or_default();
    registered
        .iter()
        .filter(|command| {
            !own.iter()
                .any(|spec| command.kind == spec.kind().into() && spec.name() == command.name)
        })
        .map(|command| format!("`{}`", command.name))
        .collect()
}

/// The question before `target` removes the server's own commands `names`.
fn foreign_text(translator: &Translator, target: Target, names: &[String]) -> String {
    let target = match target {
        Target::Guild { .. } => "guild",
        _ => "clear-guild",
    };
    // Up to 100 names of up to 32 characters: more than a message holds.
    let mut listed = names[..names.len().min(FOREIGN)].join(", ");
    if names.len() > FOREIGN {
        listed.push_str(&format!(", +{}", names.len() - FOREIGN));
    }
    let shown = Text {
        key: REGISTER_FOREIGN,
        args: vec![
            ("names", Value::Text(listed.clone())),
            ("target", Value::Text(target.to_owned())),
        ],
    };
    translator.show(&shown, || {
        format!(
            "This removes commands that are not the bot's: {listed}. This server made them, or an \
             older version of the bot did. To do it, use `register {target} confirm` (or `/register target:{target} confirm:True`)."
        )
    })
}

/// Answers ephemerally to an interaction, with a reply to a message.
async fn answer(ctx: &Ctx, message: String) -> Result {
    let reply = ctx.reply(message);
    if ctx.interaction().is_some() {
        reply.ephemeral().await?;
    } else {
        reply.await?;
    }
    Ok(())
}

fn count(number: usize) -> u64 {
    u64::try_from(number).unwrap_or(u64::MAX)
}

/// The answer after a sync of `commands` commands.
fn summary(translator: &Translator, report: &SyncReport, commands: usize, guild: bool) -> String {
    if !report.changed {
        return translator.show(
            &text(REGISTER_UNCHANGED, &[("commands", count(commands))]),
            || format!("The {commands} commands are up to date; nothing changed."),
        );
    }
    let (created, updated, deleted) = (
        report.created.len(),
        report.updated.len(),
        report.deleted.len(),
    );
    let numbers = [
        ("commands", count(commands)),
        ("created", count(created)),
        ("updated", count(updated)),
        ("deleted", count(deleted)),
    ];
    let (key, place) = if guild {
        (REGISTER_GUILD, "to this server")
    } else {
        (REGISTER_GLOBAL, "globally")
    };
    translator.show(&text(key, &numbers), || {
        format!(
            "Synced {commands} commands {place}: {created} created, {updated} updated, \
             {deleted} deleted."
        )
    })
}

/// The answer after a failed sync.
fn failed(translator: &Translator, error: &dyn std::error::Error) -> String {
    let error = error.to_string();
    let shown = Text {
        key: REGISTER_FAILED,
        args: vec![("error", Value::Text(error.clone()))],
    };
    translator.show(&shown, || format!("The sync failed: {error}"))
}

/// The `servers` command, for the bot's owners: how many servers the bot
/// is in, and the largest ten by member count.
///
/// The server names and approximate member counts are read from Discord
/// (`GET /users/@me/guilds`, at most five pages of 200 servers), so the
/// command works the same in a gateway bot and in HTTP mode. For a bot in
/// more than 1,000 servers it lists the largest of the first 1,000 Discord
/// returns, and the total comes from the cache when the client has one,
/// otherwise from the approximate count of the application. Bots with
/// large bot sharding, which Discord requires to read the list shard by
/// shard, get the error Discord returns.
///
/// The answer stays within Discord's message length: servers that do not
/// fit are summed up as "and N more". It is ephemeral, since it names
/// servers; the prefix form answers as [`PrefixConfig::ephemeral`] says
/// for ephemeral answers.
///
/// Only the bot's owners may use it, as for [`register`].
///
/// [`PrefixConfig::ephemeral`]: crate::interaction::prefix::PrefixConfig::ephemeral
pub fn servers() -> BuiltinCommand {
    let spec = CommandSpec::slash("servers", "Lists the servers the bot is in")
        .description_localization(Locale::De, "Zeigt die Server, auf denen der Bot ist");
    BuiltinCommand::owners_only(spec, |ctx| Box::pin(run_servers(ctx)))
}

/// A server the bot is in: its name and approximate member count.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Server {
    name: String,
    members: u64,
}

async fn run_servers(ctx: Ctx) -> Result {
    let http = ctx.http();
    let mut servers = Vec::new();
    let mut after = None;
    let mut complete = false;
    for _ in 0..PAGES {
        let mut request = http.api().list_my_guilds().with_counts(true).limit(PAGE);
        if let Some(after) = after {
            request = request.after(after);
        }
        let page = request.await?;
        let full = page.len() == usize::try_from(PAGE).unwrap_or(usize::MAX);
        after = page.iter().map(|guild| guild.id).max();
        servers.extend(page.into_iter().map(|guild| Server {
            name: guild.name.to_string(),
            members: u64::try_from(guild.approximate_member_count.unwrap_or(0)).unwrap_or(0),
        }));
        if !full {
            complete = true;
            break;
        }
    }
    let total = if complete {
        Total::Exact(count(servers.len()))
    } else {
        known_total(&ctx).await?
    };
    let message = servers_message(&translator(&ctx), servers, total, complete);
    ctx.reply(message).ephemeral().await?;
    Ok(())
}

/// How many servers the bot is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Total {
    Exact(u64),
    About(u64),
}

/// The total for a bot in more servers than `servers` reads: the cache's
/// count, else the application's approximate count.
async fn known_total(ctx: &Ctx) -> Result<Total> {
    #[cfg(feature = "cache")]
    if let Ok(cache) = crate::interaction::ctx::cache_from(ctx.states()) {
        return Ok(Total::Exact(count(cache.guild_count())));
    }
    let application = ctx.http().api().get_my_application().await?;
    let count = application.approximate_guild_count.ok_or_else(|| {
        crate::error::Error::internal("Discord did not say how many servers the application is in")
    })?;
    Ok(Total::About(u64::try_from(count).unwrap_or(0)))
}

/// The answer of `servers`: the total, then the largest servers, as many
/// as fit, then how many more there are.
fn servers_message(
    translator: &Translator,
    mut servers: Vec<Server>,
    total: Total,
    complete: bool,
) -> String {
    servers.sort_by(|a, b| b.members.cmp(&a.members).then_with(|| a.name.cmp(&b.name)));
    let mut message = match total {
        Total::Exact(total) => translator.show(&text(SERVERS_COUNT, &[("count", total)]), || {
            if total == 1 {
                "I am in 1 server.".to_owned()
            } else {
                format!("I am in {total} servers.")
            }
        }),
        Total::About(total) => translator.show(&text(SERVERS_ABOUT, &[("count", total)]), || {
            format!("I am in about {total} servers.")
        }),
    };
    if !complete {
        let read = count(servers.len());
        message.push('\n');
        message.push_str(
            &translator.show(&text(SERVERS_FIRST, &[("count", read)]), || {
                format!("The largest of the first {read} servers:")
            }),
        );
    }
    let total = match total {
        Total::Exact(total) | Total::About(total) => total,
    };
    // Room for the last line, "and N more", in any language.
    let budget = MESSAGE_CHARS - 100;
    let mut shown = 0_u64;
    for (place, server) in servers.iter().take(LISTED).enumerate() {
        let members = translator.show(&text(SERVERS_MEMBERS, &[("count", server.members)]), || {
            if server.members == 1 {
                "1 member".to_owned()
            } else {
                format!("{} members", server.members)
            }
        });
        // Cut before escaping: a cut after it could end in a lone `\`, which
        // would escape the end of the bold text.
        let name: String = server.name.chars().take(100).collect();
        let name = rda_model::format::escape_markdown(&name);
        let line = format!("\n{}. **{name}**: {members}", place + 1);
        if message.chars().count() + line.chars().count() > budget {
            break;
        }
        message.push_str(&line);
        shown += 1;
    }
    let more = total.saturating_sub(shown);
    if more > 0 && shown > 0 {
        message.push('\n');
        message.push_str(
            &translator.show(&text(SERVERS_MORE, &[("count", more)]), || {
                format!("and {more} more")
            }),
        );
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(name: &str, members: u64) -> Server {
        Server {
            name: name.to_owned(),
            members,
        }
    }

    #[test]
    fn register_takes_global_guild_or_clear_guild() {
        assert_eq!(Target::parse(None), Some(Target::Global));
        assert_eq!(Target::parse(Some("  ")), Some(Target::Global));
        assert_eq!(Target::parse(Some("global")), Some(Target::Global));
        assert_eq!(
            Target::parse(Some(" guild ")),
            Some(Target::Guild { confirmed: false })
        );
        assert_eq!(
            Target::parse(Some("clear-guild confirm")),
            Some(Target::ClearGuild { confirmed: true })
        );
        assert_eq!(Target::parse(Some("everything")), None);
        assert_eq!(Target::parse(Some("global confirm")), None);
    }

    #[test]
    fn clearing_the_global_commands_needs_confirmation() {
        let unconfirmed = Some(Target::ClearGlobal { confirmed: false });
        let confirmed = Some(Target::ClearGlobal { confirmed: true });
        assert_eq!(Target::parse(Some("clear-global")), unconfirmed);
        assert_eq!(Target::parse(Some(" clear-global  confirm ")), confirmed);
        assert_eq!(Target::parse(Some("clear-global yes")), None);
        assert_eq!(Target::parse(Some("clear-global confirm now")), None);
        assert_eq!(Target::parse(Some("clear-global CONFIRM")), None);

        assert_eq!(Target::from_name(Some("clear-global"), false), unconfirmed);
        assert_eq!(Target::from_name(Some("clear-global"), true), confirmed);
        // `confirm` means nothing to the other targets.
        assert_eq!(Target::from_name(None, true), Some(Target::Global));
        assert_eq!(
            Target::from_name(Some("guild"), true),
            Some(Target::Guild { confirmed: true })
        );

        let text = confirm_text(&Translator::default());
        assert!(text.contains("`register clear-global confirm`"), "{text}");
    }

    #[test]
    fn the_slash_command_offers_clear_global_and_confirm() {
        let spec = register().spec();
        let value = spec.normalized();
        let options = value.as_value()["options"].as_array().expect("options");
        let choices: Vec<&str> = options[0]["choices"]
            .as_array()
            .expect("choices")
            .iter()
            .filter_map(|choice| choice["value"].as_str())
            .collect();
        assert_eq!(choices, ["global", "guild", "clear-guild", "clear-global"]);
        assert_eq!(options[1]["name"], "confirm");
    }

    #[test]
    fn the_builtins_are_hidden_owner_only_hybrid_commands() {
        for command in [register(), servers()] {
            assert!(command.is_hidden());
            assert!(!command.clone().hidden_if(false).is_hidden());
            assert!(command.permissions().owners_only);
            let prefix = command.prefix().expect("a prefix form");
            assert_eq!(prefix.name, command.spec().name());
            assert_eq!(prefix.default_permissions, None);
            command.spec().validate().expect("a valid command");
        }
    }

    #[test]
    fn a_sync_is_summed_up() {
        let translator = Translator::default();
        let mut report = SyncReport::default();
        assert_eq!(
            summary(&translator, &report, 4, false),
            "The 4 commands are up to date; nothing changed."
        );
        report.changed = true;
        report.created = vec!["roll".to_owned()];
        report.updated = vec!["help".to_owned(), "ping".to_owned()];
        assert_eq!(
            summary(&translator, &report, 4, true),
            "Synced 4 commands to this server: 1 created, 2 updated, 0 deleted."
        );
        assert_eq!(
            summary(&translator, &report, 4, false),
            "Synced 4 commands globally: 1 created, 2 updated, 0 deleted."
        );
    }

    #[test]
    fn servers_are_listed_largest_first() {
        let translator = Translator::default();
        let servers = vec![
            server("Small", 1),
            server("Big *one*", 5000),
            server("Mid", 40),
        ];
        assert_eq!(
            servers_message(&translator, servers, Total::Exact(3), true),
            "I am in 3 servers.\n1. **Big \\*one\\***: 5000 members\n2. **Mid**: 40 members\n\
             3. **Small**: 1 member"
        );
    }

    #[test]
    fn a_long_server_name_is_cut_before_it_is_escaped() {
        let servers = vec![server(&"*".repeat(99), 2)];
        let message = servers_message(&Translator::default(), servers, Total::Exact(1), true);
        assert_eq!(
            message,
            format!("I am in 1 server.\n1. **{}**: 2 members", "\\*".repeat(99))
        );
    }

    #[test]
    fn the_servers_list_stays_within_a_message() {
        let translator = Translator::default();
        let servers: Vec<_> = (0..1000)
            .map(|n| server(&format!("{n:0>200}"), n))
            .collect();
        let message = servers_message(&translator, servers, Total::Exact(1200), false);
        assert!(message.chars().count() <= MESSAGE_CHARS, "{message}");
        assert!(message.starts_with("I am in 1200 servers.\nThe largest of the first 1000"));
        let listed = message.lines().filter(|line| line.contains("**")).count();
        assert_eq!(listed, LISTED);
        assert!(message.ends_with(&format!("and {} more", 1200 - LISTED)));

        let servers: Vec<_> = (0..20).map(|n| server(&"x".repeat(500), n)).collect();
        let message = servers_message(&translator, servers, Total::About(20), true);
        assert!(message.chars().count() <= MESSAGE_CHARS, "{message}");
        assert!(message.starts_with("I am in about 20 servers."));
        let listed = message.lines().filter(|line| line.contains("**")).count();
        assert!(message.ends_with(&format!("and {} more", 20 - listed)));
    }
}

//! The bot's own commands as a list, for a help command or a website:
//! [`Ctx::commands`] and [`Ctx::available_commands`].
//!
//! The ready-made [`help`](crate::builtins::help) is made from the same list.
//!
//! ```no_run
//! use rda::prelude::*;
//!
//! /// Shows what you can do here
//! #[command]
//! async fn menu(ctx: Ctx) -> Result {
//!     let mut text = String::new();
//!     for command in ctx.available_commands().await? {
//!         text.push_str(&format!("{} {}\n", command.mention(), command.description));
//!     }
//!     ctx.reply(text).ephemeral().await?;
//!     Ok(())
//! }
//! ```

use std::sync::Arc;

use rda_http::commands::GuildCommands;
use rda_model::channel::ChannelType;
use rda_model::command::{ChoiceValue, CommandKind, CommandSpec, OptionKind};
use rda_model::id::{ApplicationId, CommandId, GuildId};
use rda_model::interaction::{ApplicationCommandOptionType, InteractionContextType};
use rda_model::permissions::Permissions;
use serde_json::Value as Json;

use super::IncomingInteraction;
use super::command::{Command, Owners};
use super::ctx::{Ctx, States};
use super::mention::CommandIds;
use super::prefix::PrefixSpec;
use super::router::{Catalog, Listed};
use crate::error::Result;

/// A command of the bot, or one subcommand of a group; see
/// [`Ctx::commands`].
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CommandInfo {
    /// What it is called in the code: `ban`, or for a subcommand the whole
    /// path, `tag add`.
    pub name: String,
    /// [`name`](Self::name) as the user sees it: in their language where it
    /// is translated into it, else the same.
    pub localized_name: String,
    /// Whether it is a slash command or a context menu command.
    pub kind: CommandKind,
    /// What it does, in the user's language if the command is translated
    /// into it. Empty for a context menu command.
    pub description: String,
    /// What it does in more words (the `help` key), if it says so.
    pub help: Option<String>,
    /// Its options, in order.
    pub options: Vec<CommandOptionInfo>,
    /// Its heading in help listings, if it has one (the `category` key).
    pub category: Option<String>,
    /// The name of the plugin that registered it, if one did.
    pub plugin: Option<&'static str>,
    /// What a member needs to use it: its default member permissions and its
    /// `user_permissions` together, with those of the groups above it.
    /// `ADMINISTRATOR` when Discord shows it to administrators only.
    pub permissions: Permissions,
    /// Where it can be used: in servers, in the bot's DMs, in other DMs.
    /// Empty when the command does not say, which means everywhere.
    pub contexts: Vec<InteractionContextType>,
    /// Whether help listings leave it out (the `hidden` key).
    pub hidden: bool,
    /// Whether only the bot's owners may use it.
    pub owners_only: bool,
    /// Whether it is used through messages only, and not known to Discord.
    pub prefix_only: bool,
    /// Its other names in messages (the `aliases` key), for a subcommand
    /// those of its last word. Empty for a command without a prefix form.
    pub aliases: Vec<String>,
    /// Its ID, once the client has synced its commands; subcommands have that
    /// of their command. `None` for a command that belongs to several
    /// servers, since it has another ID in each.
    pub id: Option<CommandId>,
    /// The servers it belongs to, for a command added with
    /// `ClientBuilder::guild_commands`; empty for one that is everywhere.
    pub guilds: Vec<GuildId>,
    /// The router's scope of the plugin.
    pub(crate) scope: Option<usize>,
}

/// An option of a [`CommandInfo`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct CommandOptionInfo {
    /// What it is called in the code.
    pub name: String,
    /// [`name`](Self::name) as the user sees it: in their language if it is
    /// translated into it, else the same.
    pub localized_name: String,
    /// What it is for, in the user's language if it is translated.
    pub description: String,
    /// Whether the user must fill it in.
    pub required: bool,
    /// What it takes: text, a number, a user and so on.
    pub kind: OptionKind,
    /// The values to choose from, in order; empty when any value goes.
    pub choices: Vec<CommandChoiceInfo>,
    /// Whether the bot suggests values while the user types.
    pub autocomplete: bool,
    /// The smallest number it takes.
    pub min_value: Option<f64>,
    /// The largest number it takes.
    pub max_value: Option<f64>,
    /// The fewest characters it takes.
    pub min_length: Option<u16>,
    /// The most characters it takes.
    pub max_length: Option<u16>,
    /// The kinds of channel it takes; empty when any goes.
    pub channel_types: Vec<ChannelType>,
}

/// A value a [`CommandOptionInfo`] can be chosen from.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct CommandChoiceInfo {
    /// What it is called in the code.
    pub name: String,
    /// [`name`](Self::name) as the user sees it: in their language if it is
    /// translated into it, else the same.
    pub localized_name: String,
    /// What the command gets.
    pub value: ChoiceValue,
}

impl CommandOptionInfo {
    /// A text option without limits.
    pub(crate) fn text(name: String, description: String, required: bool) -> Self {
        Self {
            localized_name: name.clone(),
            name,
            description,
            required,
            kind: OptionKind::String,
            choices: Vec::new(),
            autocomplete: false,
            min_value: None,
            max_value: None,
            min_length: None,
            max_length: None,
            channel_types: Vec::new(),
        }
    }

    /// The option in a command's definition.
    // discord: developers/interactions/application-commands.mdx,
    // "Application Command Option Structure".
    fn read(option: &Json, locale: Option<&str>) -> Self {
        let is = |key| option.get(key).and_then(Json::as_bool) == Some(true);
        let list = |key| {
            option
                .get(key)
                .and_then(Json::as_array)
                .into_iter()
                .flatten()
        };
        let number = |key| option.get(key).and_then(Json::as_f64);
        let length = |key| u16::try_from(option.get(key)?.as_u64()?).ok();
        let kind = option.get("type").and_then(Json::as_i64);
        let kind = kind.map(ApplicationCommandOptionType::from_value);
        Self {
            localized_name: localized(option, "name", locale),
            kind: kind
                .and_then(OptionKind::from_type)
                .unwrap_or(OptionKind::String),
            choices: list("choices")
                .filter_map(|choice| {
                    Some(CommandChoiceInfo {
                        name: localized(choice, "name", None),
                        localized_name: localized(choice, "name", locale),
                        value: choice_value(choice.get("value")?)?,
                    })
                })
                .collect(),
            autocomplete: is("autocomplete"),
            min_value: number("min_value"),
            max_value: number("max_value"),
            min_length: length("min_length"),
            max_length: length("max_length"),
            channel_types: list("channel_types")
                .filter_map(Json::as_i64)
                .map(ChannelType::from_value)
                .collect(),
            ..Self::text(
                localized(option, "name", None),
                localized(option, "description", locale),
                is("required"),
            )
        }
    }
}

fn choice_value(value: &Json) -> Option<ChoiceValue> {
    Some(match value {
        Json::String(text) => ChoiceValue::String(text.clone()),
        Json::Number(number) => match number.as_i64() {
            Some(number) => ChoiceValue::Integer(number),
            None => ChoiceValue::Number(number.as_f64()?),
        },
        _ => return None,
    })
}

impl CommandInfo {
    /// The command as Discord's client shows it: a clickable mention of a
    /// slash command whose ID is known, otherwise its name as code
    /// (`` `/tag add` ``).
    pub fn mention(&self) -> String {
        match self.id {
            Some(id) if self.kind == CommandKind::Slash => {
                rda_model::format::command_mention(&self.name, id)
            }
            _ if self.kind == CommandKind::Slash && !self.prefix_only => {
                format!("`/{}`", self.shown_name())
            }
            _ => format!("`{}`", self.name),
        }
    }

    /// The name the user sees in Discord's client.
    pub(crate) fn shown_name(&self) -> &str {
        &self.localized_name
    }

    /// Whether Discord offers it in `context`.
    pub(crate) fn is_offered_in(&self, context: InteractionContextType) -> bool {
        self.contexts.is_empty() || self.contexts.contains(&context)
    }

    /// The name of the command itself: `tag` for `tag add`.
    pub(crate) fn root(&self) -> &str {
        match self.kind {
            CommandKind::Slash => self.name.split(' ').next().unwrap_or_default(),
            // The name of a context menu command may have spaces.
            _ => &self.name,
        }
    }

    /// Whether it exists in `guild` (a DM for `None`).
    pub(crate) fn is_in(&self, guild: Option<GuildId>) -> bool {
        self.guilds.is_empty() || guild.is_some_and(|guild| self.guilds.contains(&guild))
    }

    /// Whether a member with `permissions` may use it.
    pub(crate) fn allows(&self, permissions: Permissions) -> bool {
        permissions.contains(Permissions::ADMINISTRATOR) || permissions.contains(self.permissions)
    }
}

impl Ctx {
    /// The commands of this server alone, to create, list and remove while
    /// the bot runs, next to the bot's own. Their uses go to
    /// [`unknown_command`](crate::interaction::router::Router::unknown_command).
    ///
    /// A name one of the bot's own commands has is refused: its uses would run
    /// the bot's handler, past the permissions Discord checks for the bot's
    /// command. `?` in a handler shows the user that error.
    ///
    /// # Errors
    ///
    /// A user error outside a server, and an error when the bot's application
    /// cannot be read from Discord (only asked for after a message).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::model::command::CommandSpec;
    /// use rda::prelude::*;
    ///
    /// /// Adds a command to this server
    /// #[command(guild_only, user_permissions = MANAGE_GUILD)]
    /// async fn add(ctx: Ctx, name: String) -> Result {
    ///     let commands = ctx.guild_commands().await?;
    ///     commands.set(&CommandSpec::slash(&name, "Made by this server")).await?;
    ///     ctx.reply(format!("`/{name}` is ready.")).await?;
    ///     Ok(())
    /// }
    /// ```
    pub async fn guild_commands(&self) -> Result<GuildCommands<'_>> {
        let guild = self.guild_id()?;
        let application = self.application_id().await?;
        let commands = self.http().guild_commands(application, guild);
        Ok(match self.states().peek::<Catalog>() {
            Some(catalog) => commands.refusing(catalog.own()),
            None => commands,
        })
    }

    /// The bot's application ID, for calls that need it, such as those of
    /// [`ApplicationIdExt`](crate::monetization::ApplicationIdExt). It comes
    /// with every interaction; a prefix command asks Discord for it, so keep
    /// it there if you need it often.
    ///
    /// # Errors
    ///
    /// When Discord cannot be asked, for a prefix command.
    // discord: developers/resources/application.mdx, "Get Current Application"
    pub async fn application_id(&self) -> Result<ApplicationId> {
        if let Some(interaction) = self.interaction() {
            return Ok(interaction.core.application_id);
        }
        Ok(self.http().api().get_my_application().await?.id)
    }

    /// Every command of the bot, those of its plugins included: one entry for
    /// each subcommand, sorted by name.
    ///
    /// It says what there is, not what the user may use: hidden commands,
    /// those for the bot's owners and those of
    /// [other servers](CommandInfo::guilds) are in it, marked as such. To show a list to
    /// someone, use [`available_commands`](Self::available_commands).
    pub fn commands(&self) -> Vec<CommandInfo> {
        commands_of(
            self.states(),
            self.locale().map(rda_model::user::Locale::value),
        )
    }

    /// The commands the user can use here, for a help command of your own.
    ///
    /// Left out are hidden commands, those that belong to other servers, those
    /// for the bot's owners (unless the user is one), those that Discord does
    /// not offer here (their [contexts](CommandInfo::contexts), such as
    /// `guild_only` in a DM), in a server those of plugins that are off there
    /// (`App::toggleable`) and those whose [permissions](CommandInfo::permissions)
    /// the member lacks. A server's staff can hand out a command in Discord's
    /// integration settings to people without the permission; the bot does not
    /// learn of it, so those do not see it in this list.
    ///
    /// # Errors
    ///
    /// The store's error when it cannot be asked which plugins are on.
    pub async fn available_commands(&self) -> Result<Vec<CommandInfo>> {
        let mut commands = self.commands();
        let owner = is_owner(self);
        let guild = self.maybe_guild_id();
        commands.retain(|command| {
            !command.hidden && (owner || !command.owners_only) && command.is_in(guild)
        });
        retain_permitted(self, &mut commands);
        let mut available = Vec::with_capacity(commands.len());
        let mut known = Vec::new();
        for command in commands {
            if !is_off(self, command.scope, &mut known).await? {
                available.push(command);
            }
        }
        Ok(available)
    }
}

/// The commands registered in `states`, described in `locale`; none without
/// a client.
pub(crate) fn commands_of(states: &States, locale: Option<&str>) -> Vec<CommandInfo> {
    let Ok(catalog) = states.get::<Catalog>() else {
        return Vec::new();
    };
    let mut commands = describe(&catalog.listed(), locale);
    let ids = states.get::<CommandIds>().ok();
    for command in &mut commands {
        command.plugin = command.scope.and_then(|scope| catalog.plugin(scope));
        command.id = ids
            .as_ref()
            .and_then(|ids| ids.get(command.kind, command.root()));
    }
    commands
}

/// The prefix form of the subcommand of `command` at `path` (registered
/// names), or of `command` itself for an empty path.
pub(crate) fn prefix_at(command: &Arc<dyn Command>, path: &[&str]) -> Option<PrefixSpec> {
    let mut command = Arc::clone(command);
    for word in path {
        command = command
            .prefix_subcommands()
            .into_iter()
            .find(|sub| sub.spec().name() == *word)?;
    }
    command.prefix()
}

/// Whether the user is one of the bot's owners.
pub(crate) fn is_owner(ctx: &Ctx) -> bool {
    ctx.states()
        .get::<Owners>()
        .is_ok_and(|owners| owners.contains(ctx.user_id()))
}

/// Where `ctx` is, as the contexts of commands say it.
fn context_of(ctx: &Ctx) -> InteractionContextType {
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Structure": `context` is where the interaction was
    // triggered from.
    let named = ctx
        .interaction()
        .and_then(|interaction| interaction.payload.get("context")?.as_i64());
    match named {
        Some(context) => InteractionContextType::from_value(context),
        None if ctx.guild_id().is_ok() => InteractionContextType::Guild,
        None => InteractionContextType::BotDm,
    }
}

/// Keeps the commands that can be used where `ctx` is and whose permissions
/// the member has. In a DM, and when the permissions are not known, those do
/// not count.
pub(crate) fn retain_permitted(ctx: &Ctx, commands: &mut Vec<CommandInfo>) {
    let context = context_of(ctx);
    commands.retain(|command| command.is_offered_in(context));
    if let Some(permissions) = ctx.user_permissions() {
        commands.retain(|command| command.allows(permissions));
    }
}

/// Fails with the user error of a plugin that is off when `interaction`
/// came from a place where the plugin of `scope`, or one around it, is.
pub(crate) async fn check_on(interaction: &IncomingInteraction, scope: usize) -> Result {
    let Ok(catalog) = interaction.states.get::<Catalog>() else {
        return Ok(());
    };
    let plugins = catalog.toggles(scope);
    if plugins.is_empty() {
        return Ok(());
    }
    let ctx = Ctx::new(interaction.clone())?;
    for (plugin, default) in plugins {
        check_plugin(&ctx, plugin, default).await?;
    }
    Ok(())
}

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
async fn check_plugin(ctx: &Ctx, plugin: &'static str, default: bool) -> Result {
    use crate::plugin::{Gate, Toggle};
    let default = if default { Toggle::On } else { Toggle::Off };
    Gate { plugin, default }.check(ctx).await
}

/// Without the plugin system nothing can be switched off.
#[cfg(not(all(feature = "gateway", not(target_arch = "wasm32"))))]
async fn check_plugin(_: &Ctx, _: &'static str, _: bool) -> Result {
    Ok(())
}

/// Whether the plugin of `scope`, or one around it, is off in the server.
/// `known` remembers the answers.
pub(crate) async fn is_off(
    ctx: &Ctx,
    scope: Option<usize>,
    known: &mut Vec<(usize, bool)>,
) -> Result<bool> {
    let (Some(scope), Ok(catalog)) = (scope, ctx.states().get::<Catalog>()) else {
        return Ok(false);
    };
    if let Some((_, off)) = known.iter().find(|(asked, _)| *asked == scope) {
        return Ok(*off);
    }
    let mut off = false;
    for (plugin, default) in catalog.toggles(scope) {
        if !enabled(ctx, plugin, default).await? {
            off = true;
            break;
        }
    }
    known.push((scope, off));
    Ok(off)
}

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
async fn enabled(ctx: &Ctx, plugin: &'static str, default: bool) -> Result<bool> {
    use crate::plugin::{PluginToggles, Toggle};
    let Ok(store) = ctx.state::<crate::store::Store>() else {
        return Ok(true);
    };
    let toggles = PluginToggles::new(&store.0);
    let Ok(guild) = ctx.guild_id() else {
        return toggles.is_on_everywhere(plugin).await;
    };
    let default = if default { Toggle::On } else { Toggle::Off };
    toggles.is_enabled(plugin, guild, default).await
}

/// Without the plugin system nothing can be switched off.
#[cfg(not(all(feature = "gateway", not(target_arch = "wasm32"))))]
async fn enabled(_: &Ctx, _: &'static str, _: bool) -> Result<bool> {
    Ok(true)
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

/// A command or subcommand in a definition.
struct Found {
    /// Its path.
    name: String,
    /// Its path in the user's language.
    shown: String,
    description: String,
    options: Vec<CommandOptionInfo>,
}

/// Every command and subcommand of `listed`, sorted by name, without what the
/// client knows about it (its ID and plugin name).
pub(crate) fn describe(listed: &[Listed], locale: Option<&str>) -> Vec<CommandInfo> {
    // discord: developers/interactions/application-commands.mdx,
    // "Application Command Option Type": 1 is a subcommand, 2 a group.
    const SUBCOMMAND: u64 = 1;
    const GROUP: u64 = 2;
    /// The command or subcommand `object` called `path`, for the user
    /// `shown`, or what is in it.
    fn walk(
        object: &Json,
        path: String,
        shown: String,
        locale: Option<&str>,
        out: &mut Vec<Found>,
    ) {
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
            let options = options
                .iter()
                .map(|option| CommandOptionInfo::read(option, locale));
            out.push(Found {
                name: path,
                shown,
                description: localized(object, "description", locale),
                options: options.collect(),
            });
            return;
        }
        for option in nested {
            let name = option
                .get("name")
                .and_then(Json::as_str)
                .unwrap_or_default();
            let local = localized(option, "name", locale);
            let (path, shown) = (format!("{path} {name}"), format!("{shown} {local}"));
            walk(option, path, shown, locale, out);
        }
    }
    let mut commands = Vec::new();
    for listed in listed {
        let spec = &listed.spec;
        let command = &listed.command;
        let mut found = Vec::new();
        let normalized = spec.normalized();
        let definition = normalized.as_value();
        walk(
            definition,
            spec.name().to_owned(),
            localized(definition, "name", locale),
            locale,
            &mut found,
        );
        // discord: developers/interactions/application-commands.mdx,
        // "Interaction Contexts".
        let contexts: Vec<InteractionContextType> = definition
            .get("contexts")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(Json::as_i64)
            .map(InteractionContextType::from_value)
            .collect();
        for found in found {
            let Found {
                name,
                shown,
                description,
                options,
            } = found;
            let path: Vec<&str> = match spec.kind() {
                CommandKind::Slash => name.split(' ').skip(1).collect(),
                _ => Vec::new(),
            };
            commands.push(CommandInfo {
                kind: spec.kind(),
                description,
                options,
                category: command.category(),
                help: command.help_at(&path),
                plugin: None,
                permissions: default_permissions(spec) | command.user_permissions_at(&path),
                hidden: command.is_hidden_at(&path),
                owners_only: command.is_owners_only_at(&path),
                prefix_only: command.is_prefix_only(),
                contexts: contexts.clone(),
                aliases: prefix_at(command, &path)
                    .map(|prefix| prefix.aliases)
                    .unwrap_or_default(),
                id: None,
                guilds: listed
                    .home
                    .as_ref()
                    .map(|home| home.all().collect())
                    .unwrap_or_default(),
                scope: listed.scope_at(&path),
                name,
                localized_name: shown,
            });
        }
    }
    commands.sort_by(|a, b| a.name.cmp(&b.name));
    commands
}

/// The permissions a member needs for Discord to show the command.
// discord: developers/interactions/application-commands.mdx, "Permissions":
// `default_member_permissions` "0" lets nobody but administrators use it.
pub(super) fn default_permissions(spec: &CommandSpec) -> Permissions {
    match spec.default_permissions() {
        None => Permissions::empty(),
        Some(none) if none.is_empty() => Permissions::ADMINISTRATOR,
        Some(permissions) => permissions,
    }
}

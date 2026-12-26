//! Subcommands added to a slash command group from elsewhere, such as a
//! plugin that adds `/admin backup` to the bot's `/admin`
//! (`App::extend_group`).
//!
//! The group hands a subcommand it does not know to [`Extensions`], after
//! its own checks, cooldown and concurrency limit. [`Extended`] stands in
//! for the group wherever the framework asks a command about itself.

use std::collections::HashMap;
use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_model::command::CommandSpec;
use rda_model::permissions::Permissions;

use super::IncomingInteraction;
use super::command::{Command, RequiredPermissions, ResponseSettings, subcommand_at};
use super::ctx::{Ctx, States};
use super::prefix::PrefixSpec;
use super::router::Catalog;
use super::scope::Scope;
use crate::error::Result;
use crate::setup::Owner;

// discord: developers/interactions/application-commands.mdx, "Application
// Command Object": a command has at most 25 options, subcommands included.
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
const MAX_SUBCOMMANDS: usize = 25;

/// A subcommand waiting for its group to be registered.
#[cfg_attr(
    not(all(feature = "gateway", not(target_arch = "wasm32"))),
    allow(dead_code)
)]
pub(super) struct Pending {
    pub(super) group: String,
    pub(super) command: Arc<dyn Command>,
    pub(super) owner: Owner,
}

/// A subcommand added to a group.
#[derive(Clone)]
pub(super) struct Added {
    pub(super) name: String,
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(super) command: Arc<dyn Command>,
    /// The scopes of its plugins that are not the group's as well,
    /// outermost first.
    pub(super) scopes: Vec<Scope>,
    /// The plugin scope that added it.
    pub(super) scope: Option<usize>,
    #[cfg_attr(
        not(all(feature = "gateway", not(target_arch = "wasm32"))),
        allow(dead_code)
    )]
    pub(super) owner: Owner,
}

/// The added subcommands of every group, by the names of both.
#[derive(Default)]
pub(super) struct Extensions(HashMap<String, HashMap<String, Arc<dyn Command>>>);

impl Extensions {
    pub(super) fn get(&self, group: &str, name: &str) -> Option<Arc<dyn Command>> {
        self.0.get(group)?.get(name).cloned()
    }

    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub(super) fn add(&mut self, group: &str, added: &[Added]) {
        let commands = self.0.entry(group.to_owned()).or_default();
        for added in added {
            commands.insert(added.name.clone(), Arc::clone(&added.command));
        }
    }
}

/// The subcommands by group, in the order they were added.
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(super) fn by_group(pending: Vec<Pending>) -> Vec<(String, Vec<Pending>)> {
    let mut groups: Vec<(String, Vec<Pending>)> = Vec::new();
    for pending in pending {
        match groups.iter_mut().find(|(group, _)| *group == pending.group) {
            Some((_, added)) => added.push(pending),
            None => groups.push((pending.group.clone(), vec![pending])),
        }
    }
    groups
}

/// The problems of subcommands whose group is not registered.
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(super) fn missing(group: &str, added: &[Pending]) -> Vec<String> {
    added
        .iter()
        .map(|pending| {
            format!(
                "{} adds the subcommand `{}` to the slash command group `{group}`, which is not \
                 registered; register the group with `commands(..)`",
                pending.owner,
                pending.command.spec().name()
            )
        })
        .collect()
}

/// The ones of `added` that `group`, registered by `owner`, can take; the
/// others go to `problems`.
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
pub(super) fn check(
    group: &dyn Command,
    owner: Owner,
    added: Vec<Added>,
    problems: &mut Vec<String>,
) -> Vec<Added> {
    let spec = group.spec();
    let name = spec.name().to_owned();
    if !group.takes_extensions() {
        for added in &added {
            problems.push(format!(
                "{} adds the subcommand `{}` to the command `{name}`, which is no group made with \
                 `#[group]` or `GroupBuilder`; only those take subcommands from elsewhere",
                added.owner, added.name
            ));
        }
        return Vec::new();
    }
    let mut taken: HashMap<String, Owner> = subcommands(&spec)
        .into_iter()
        .map(|name| (name, owner))
        .collect();
    let mut kept = Vec::new();
    for added in added {
        if let Some(first) = taken.get(&added.name) {
            problems.push(format!(
                "the group `{name}` has two subcommands named `{}`, one from {first} and one from \
                 {}; give one another name",
                added.name, added.owner
            ));
            continue;
        }
        taken.insert(added.name.clone(), added.owner);
        kept.push(added);
    }
    if taken.len() > MAX_SUBCOMMANDS {
        let mut plugins: Vec<String> = kept.iter().map(|added| added.owner.to_string()).collect();
        plugins.dedup();
        problems.push(format!(
            "the group `{name}` has {} subcommands with those added by {}; Discord allows \
             {MAX_SUBCOMMANDS}",
            taken.len(),
            plugins.join(", ")
        ));
        return Vec::new();
    }
    kept
}

/// The names of the subcommands and subcommand groups of `spec`.
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
fn subcommands(spec: &CommandSpec) -> Vec<String> {
    spec.normalized()
        .as_value()
        .get("options")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|option| Some(option.get("name")?.as_str()?.to_owned()))
        .collect()
}

/// A group with subcommands from elsewhere.
#[cfg_attr(
    not(all(feature = "gateway", not(target_arch = "wasm32"))),
    allow(dead_code)
)]
pub(super) struct Extended {
    group: Arc<dyn Command>,
    added: Vec<Added>,
}

#[cfg_attr(
    not(all(feature = "gateway", not(target_arch = "wasm32"))),
    allow(dead_code)
)]
impl Extended {
    pub(super) fn new(group: Arc<dyn Command>, added: Vec<Added>) -> Self {
        Self { group, added }
    }

    fn named(&self, name: &str) -> Option<&Added> {
        self.added.iter().find(|added| added.name == name)
    }

    /// The added subcommand `interaction` uses, if it uses one.
    fn used(&self, interaction: &IncomingInteraction, depth: usize) -> Option<&Added> {
        self.named(&subcommand_at(interaction, depth).ok()?)
    }
}

impl Command for Extended {
    fn spec(&self) -> CommandSpec {
        self.added.iter().fold(self.group.spec(), |spec, added| {
            spec.option(added.command.spec().into_option())
        })
    }

    fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        self.group.call(interaction)
    }

    fn autocomplete(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result> {
        self.group.autocomplete(interaction)
    }

    fn call_at(
        &self,
        interaction: IncomingInteraction,
        depth: usize,
    ) -> BoxFuture<'static, Result> {
        self.group.call_at(interaction, depth)
    }

    fn autocomplete_at(
        &self,
        interaction: IncomingInteraction,
        depth: usize,
    ) -> BoxFuture<'static, Result> {
        self.group.autocomplete_at(interaction, depth)
    }

    fn autocomplete_checks_at(&self, interaction: &IncomingInteraction, depth: usize) -> bool {
        // A group asks the added subcommand itself, through the states.
        match self.used(interaction, depth) {
            Some(added) => added.command.autocomplete_checks_at(interaction, depth + 1),
            None => self.group.autocomplete_checks_at(interaction, depth),
        }
    }

    fn settings(&self) -> ResponseSettings {
        self.group.settings()
    }

    fn settings_at(&self, interaction: &IncomingInteraction, depth: usize) -> ResponseSettings {
        match self.used(interaction, depth) {
            Some(added) => {
                let own = added.command.settings_at(interaction, depth + 1);
                own.or(self.group.settings())
            }
            None => self.group.settings_at(interaction, depth),
        }
    }

    fn permissions(&self) -> RequiredPermissions {
        self.group.permissions()
    }

    fn permissions_at(
        &self,
        interaction: &IncomingInteraction,
        depth: usize,
    ) -> RequiredPermissions {
        match self.used(interaction, depth) {
            Some(added) => {
                let own = added.command.permissions_at(interaction, depth + 1);
                self.group.permissions().union(own)
            }
            None => self.group.permissions_at(interaction, depth),
        }
    }

    fn scope(&self) -> Scope {
        self.group.scope()
    }

    fn scopes_at(&self, interaction: &IncomingInteraction, depth: usize) -> Vec<Scope> {
        let Some(added) = self.used(interaction, depth) else {
            return self.group.scopes_at(interaction, depth);
        };
        let mut scopes = vec![self.group.scope()];
        scopes.extend(added.scopes.iter().cloned());
        scopes.extend(added.command.scopes_at(interaction, depth + 1));
        scopes
    }

    fn prefix(&self) -> Option<PrefixSpec> {
        self.group.prefix()
    }

    fn is_prefix_only(&self) -> bool {
        self.group.is_prefix_only()
    }

    fn call_prefix(&self, ctx: Ctx) -> BoxFuture<'static, Result> {
        self.group.call_prefix(ctx)
    }

    fn prefix_subcommands(&self) -> Vec<Arc<dyn Command>> {
        // Whoever adds a subcommand need not know whether the group is used
        // from messages too: one without that form is a slash command only.
        let added = self.added.iter().map(|added| Arc::clone(&added.command));
        let mut all = self.group.prefix_subcommands();
        all.extend(added.filter(|command| command.prefix().is_some()));
        all
    }

    fn call_prefix_at(&self, ctx: Ctx, depth: usize) -> BoxFuture<'static, Result> {
        self.group.call_prefix_at(ctx, depth)
    }

    fn all_bot_permissions(&self) -> Permissions {
        let own = self.group.all_bot_permissions();
        self.added
            .iter()
            .fold(own, |all, added| all | added.command.all_bot_permissions())
    }

    fn needs_states(&self, needs: &mut super::needs::StateNeeds) {
        self.group.needs_states(needs);
        for added in &self.added {
            needs.subcommand(&*added.command);
        }
    }

    fn is_hidden(&self) -> bool {
        self.group.is_hidden()
    }

    fn category(&self) -> Option<String> {
        self.group.category()
    }

    fn help(&self) -> Option<String> {
        self.group.help()
    }

    fn help_at(&self, path: &[&str]) -> Option<String> {
        let added = path
            .split_first()
            .and_then(|(name, rest)| Some((self.named(name)?, rest)));
        match added {
            Some((added, rest)) => added.command.help_at(rest),
            None => self.group.help_at(path),
        }
    }

    fn is_hidden_at(&self, path: &[&str]) -> bool {
        match path
            .split_first()
            .and_then(|(name, rest)| Some((self.named(name)?, rest)))
        {
            Some((added, rest)) => self.group.is_hidden_at(&[]) || added.command.is_hidden_at(rest),
            None => self.group.is_hidden_at(path),
        }
    }

    fn is_owners_only_at(&self, path: &[&str]) -> bool {
        match path
            .split_first()
            .and_then(|(name, rest)| Some((self.named(name)?, rest)))
        {
            Some((added, rest)) => {
                self.group.permissions().owners_only || added.command.is_owners_only_at(rest)
            }
            None => self.group.is_owners_only_at(path),
        }
    }

    fn user_permissions_at(&self, path: &[&str]) -> Permissions {
        match path
            .split_first()
            .and_then(|(name, rest)| Some((self.named(name)?, rest)))
        {
            Some((added, rest)) => {
                self.group.permissions().user | added.command.user_permissions_at(rest)
            }
            None => self.group.user_permissions_at(path),
        }
    }

    fn takes_extensions(&self) -> bool {
        self.group.takes_extensions()
    }
}

/// The subcommand `name` added to the group used by `command`, when `depth`
/// is that of the group's own subcommands.
fn find(
    states: &States,
    command: Option<&str>,
    depth: usize,
    name: &str,
) -> Option<Arc<dyn Command>> {
    if depth != 0 {
        return None;
    }
    states.get::<Catalog>().ok()?.extension(command?, name)
}

/// The subcommand `name` that was added to the group `interaction` uses.
pub(crate) fn of_interaction(
    interaction: &IncomingInteraction,
    depth: usize,
    name: &str,
) -> Option<Arc<dyn Command>> {
    let command = interaction.core.name.as_deref();
    find(&interaction.states, command, depth, name)
}

/// The subcommand `name` that was added to the group the message of `ctx`
/// uses.
pub(crate) fn of_message(ctx: &Ctx, depth: usize, name: &str) -> Option<Arc<dyn Command>> {
    find(ctx.states(), ctx.command_name(), depth, name)
}

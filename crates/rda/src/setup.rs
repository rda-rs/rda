//! Registration shared by the gateway client builder and the HTTP-mode
//! bot builder: the [`IntoCommands`], [`IntoComponents`] and [`IntoModals`]
//! conversions, [`BuildError`] and the setup checks both builders run.

use std::any::TypeId;
use std::collections::HashMap;
use std::fmt;

use rda_model::command::{CommandKind, CommandSpec};
use rda_model::id::GuildId;
use rda_model::limits::{CONTEXT_MENU_COMMANDS, GLOBAL_CHAT_COMMANDS};
use rda_model::permissions::Permissions;

use crate::interaction::command::Command;
use crate::interaction::component::Component;
use crate::interaction::modal::ModalHandler;
use crate::interaction::router::Router;
use crate::interaction::view::VIEW_PREFIX;

mod registration;

pub(crate) use registration::Registration;

/// Commands to register: one command or a tuple of up to 64. Tuples nest,
/// so `((a, b), c)` works too, for larger sets.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a command",
    label = "expected a `#[command]` function",
    note = "put `#[command]` on the function; several commands go in as a tuple of up to 64, `(ping, ban)`, \
            and tuples nest. Buttons and menus belong in `.components(..)`, forms in `.modals(..)`"
)]
pub trait IntoCommands {
    /// Adds the commands to `router`.
    fn register_into(self, router: Router) -> Router;

    /// Every permission the commands may need the bot to have: the union
    /// of their [`Command::all_bot_permissions`], subcommands included.
    /// See [`PermissionsExt::from_commands`](crate::ext::PermissionsExt::from_commands).
    ///
    /// The default is no permissions, for implementations that declare
    /// none; commands and tuples of commands return their union.
    fn bot_permissions(&self) -> Permissions {
        Permissions::empty()
    }
}

impl<C: Command> IntoCommands for C {
    fn register_into(self, router: Router) -> Router {
        router.register(self)
    }

    fn bot_permissions(&self) -> Permissions {
        self.all_bot_permissions()
    }
}

/// Button and menu handlers to register: one `#[component]` or a tuple of up
/// to 64. Tuples nest, so `((a, b), c)` works too, for larger sets.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a button or menu handler",
    label = "expected a `#[component]` function",
    note = "put `#[component(\"..\")]` on the function; several handlers go in as a tuple of up to 64, and \
            tuples nest. `#[modal]` functions belong in `.modals(..)`, commands in `.commands(..)`"
)]
pub trait IntoComponents {
    /// Each handler, in order.
    fn into_components(self) -> Vec<Box<dyn Component>>;
}

impl<C: Component> IntoComponents for C {
    fn into_components(self) -> Vec<Box<dyn Component>> {
        vec![Box::new(self)]
    }
}

/// Form handlers to register: one `#[modal]` or a tuple of up to 64. Tuples
/// nest, so `((a, b), c)` works too, for larger sets.
///
/// Only form handlers fit; a button handler here would never run, so it does
/// not compile:
///
/// ```compile_fail,E0277
/// use rda::prelude::*;
///
/// #[component("vote")]
/// async fn vote(ctx: ComponentCtx) -> Result {
///     ctx.reply("Counted.").await?;
///     Ok(())
/// }
///
/// # #[cfg(feature = "http-mode")]
/// # use rda::http_mode::IntoModals;
/// # #[cfg(feature = "gateway")]
/// # use rda::client::IntoModals;
/// fn modals(handlers: impl IntoModals) {}
/// modals(vote);
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a form handler",
    label = "expected a `#[modal]` function",
    note = "put `#[modal(\"..\")]` on the function that gets the submitted form; several handlers go in as \
            a tuple of up to 64, and tuples nest. `#[component]` functions belong in `.components(..)`, \
            commands in `.commands(..)`"
)]
pub trait IntoModals {
    /// Each handler, in order.
    fn into_modals(self) -> Vec<Box<dyn ModalHandler>>;
}

impl<H: ModalHandler> IntoModals for H {
    fn into_modals(self) -> Vec<Box<dyn ModalHandler>> {
        vec![Box::new(self)]
    }
}

macro_rules! boxed {
    ($handler:ident) => {
        impl $handler for Box<dyn $handler> {
            fn prefix(&self) -> &'static str {
                (**self).prefix()
            }

            fn call(
                &self,
                interaction: crate::interaction::IncomingInteraction,
            ) -> rda_base::rt::BoxFuture<'static, crate::error::Result> {
                (**self).call(interaction)
            }

            fn settings(&self) -> crate::interaction::command::ResponseSettings {
                (**self).settings()
            }

            fn scope(&self) -> crate::interaction::scope::Scope {
                (**self).scope()
            }

            fn needs_states(&self, needs: &mut crate::interaction::needs::StateNeeds) {
                (**self).needs_states(needs);
            }
        }
    };
}

boxed!(Component);
boxed!(ModalHandler);

macro_rules! tuples {
    ($first:ident $($rest:ident)*) => {
        impl<$first: IntoCommands, $($rest: IntoCommands),*> IntoCommands for ($first, $($rest,)*) {
            #[allow(non_snake_case)]
            fn register_into(self, router: Router) -> Router {
                let ($first, $($rest,)*) = self;
                let router = $first.register_into(router);
                $(let router = $rest.register_into(router);)*
                router
            }

            #[allow(non_snake_case)]
            fn bot_permissions(&self) -> Permissions {
                let ($first, $($rest,)*) = self;
                $first.bot_permissions() $(| $rest.bot_permissions())*
            }
        }

        impl<$first: IntoComponents, $($rest: IntoComponents),*> IntoComponents for ($first, $($rest,)*) {
            #[allow(non_snake_case)]
            fn into_components(self) -> Vec<Box<dyn Component>> {
                let ($first, $($rest,)*) = self;
                #[allow(unused_mut)]
                let mut components = $first.into_components();
                $(components.extend($rest.into_components());)*
                components
            }
        }

        impl<$first: IntoModals, $($rest: IntoModals),*> IntoModals for ($first, $($rest,)*) {
            #[allow(non_snake_case)]
            fn into_modals(self) -> Vec<Box<dyn ModalHandler>> {
                let ($first, $($rest,)*) = self;
                #[allow(unused_mut)]
                let mut modals = $first.into_modals();
                $(modals.extend($rest.into_modals());)*
                modals
            }
        }

        tuples!($($rest)*);
    };
    () => {};
}

tuples!(
    A1 A2 A3 A4 A5 A6 A7 A8 A9 A10 A11 A12 A13 A14 A15 A16
    A17 A18 A19 A20 A21 A22 A23 A24 A25 A26 A27 A28 A29 A30 A31 A32
    A33 A34 A35 A36 A37 A38 A39 A40 A41 A42 A43 A44 A45 A46 A47 A48
    A49 A50 A51 A52 A53 A54 A55 A56 A57 A58 A59 A60 A61 A62 A63 A64
);

/// Everything wrong with a client setup, found by
/// `ClientBuilder::build` or `HttpBotBuilder::build`. Its message lists every problem, not just the
/// first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildError {
    problems: Vec<String>,
}

impl BuildError {
    /// An error listing `problems`.
    pub(crate) fn new(problems: Vec<String>) -> Self {
        Self { problems }
    }

    /// The problems, one sentence each.
    pub fn problems(&self) -> &[String] {
        &self.problems
    }
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the client setup has {} problem(s):",
            self.problems.len()
        )?;
        for problem in &self.problems {
            write!(f, "\n  - {problem}")?;
        }
        Ok(())
    }
}

impl std::error::Error for BuildError {}

/// Who registered something, for messages: a plugin by its name, or the
/// bot's own code.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Owner {
    pub(crate) plugin: Option<&'static str>,
    /// The router's scope of the plugin.
    pub(crate) scope: Option<usize>,
}

impl fmt::Display for Owner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.plugin {
            Some(plugin) => write!(f, "the plugin `{plugin}`"),
            None => f.write_str("the bot itself"),
        }
    }
}

/// ` (registered by the plugin `a` and the plugin `b`)`, or nothing when no
/// plugin is among `owners`: then the bot's author wrote all of it.
pub(crate) fn registered_by(owners: &[Owner]) -> String {
    if owners.iter().all(|owner| owner.plugin.is_none()) {
        return String::new();
    }
    let mut names: Vec<String> = Vec::new();
    for owner in owners.iter().map(ToString::to_string) {
        if !names.contains(&owner) {
            names.push(owner);
        }
    }
    let last = names.pop().unwrap_or_default();
    if names.is_empty() {
        return format!(" (registered by {last})");
    }
    format!(" (registered by {} and {last})", names.join(", "))
}

/// The static prefix of a registered component or modal, and whose it is.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Prefix {
    pub(crate) text: &'static str,
    pub(crate) owner: Owner,
}

/// What has a name that must be unique in the bot, next to commands and
/// custom IDs.
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum What {
    Job,
    #[cfg(feature = "flows")]
    Flow,
    View,
}

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
impl What {
    fn name(self) -> &'static str {
        match self {
            Self::Job => "jobs",
            #[cfg(feature = "flows")]
            Self::Flow => "flows",
            Self::View => "persistent Views",
        }
    }
}

/// Who registered what, kept while a bot is set up, so that a clash is
/// reported with the names of the plugins.
#[derive(Default)]
pub(crate) struct Registered {
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    names: HashMap<(What, String), Owner>,
    /// The settings types by their name in the store.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    settings: HashMap<&'static str, (TypeId, &'static str, Owner)>,
    values: HashMap<TypeId, Value>,
    /// The settings of a plugin's `Jobs` registry that apply to every job.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    job_settings: Vec<(Owner, Vec<&'static str>)>,
    /// What makes the build fail.
    pub(crate) problems: Vec<String>,
    /// What is only logged.
    notes: Vec<String>,
    /// The translations of the plugins.
    #[cfg(feature = "i18n")]
    pub(crate) locales: Vec<std::sync::Arc<crate::i18n::Locales>>,
}

/// Who set a value there is one of in the bot.
struct Value {
    owner: Owner,
    /// Whether plugins add to it, so that replacing it loses their parts.
    collected: bool,
}

impl Registered {
    /// Notes that `owner` sets the one value of type `T`, called `what` in
    /// messages. `encloses` says whether a scope is around another: whoever
    /// is around a plugin may replace what it set without a note.
    pub(crate) fn set_value<T: 'static>(
        &mut self,
        what: &str,
        owner: Owner,
        encloses: impl Fn(Option<usize>, Option<usize>) -> bool,
    ) {
        let value = Value {
            owner,
            collected: false,
        };
        let Some(before) = self.values.insert(TypeId::of::<T>(), value) else {
            return;
        };
        if before.collected {
            self.notes.push(format!(
                "{owner} replaced {what}, so what plugins had added to it is lost; set it before \
                 the plugins are added"
            ));
        } else if !encloses(owner.scope, before.owner.scope) {
            self.notes.push(format!(
                "{owner} replaced {what} that {} had set; both now use the later one. Give one \
                 of them a type of its own",
                before.owner
            ));
        }
    }

    /// Notes that `owner` adds to the value of type `T`.
    pub(crate) fn add_to_value<T: 'static>(&mut self, owner: Owner) {
        self.values
            .entry(TypeId::of::<T>())
            .or_insert(Value {
                owner,
                collected: true,
            })
            .collected = true;
    }

    /// Logs what is wrong but keeps no bot from running.
    pub(crate) fn log_notes(&self) {
        for note in &self.notes {
            tracing::warn!("{note}");
        }
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        for (owner, settings) in &self.job_settings {
            let others = self
                .names
                .iter()
                .any(|((what, _), other)| *what == What::Job && other != owner);
            if others {
                tracing::warn!(
                    "{owner} gave a `Jobs` registry with {}: the bot has one `Jobs`, so this \
                     applies to the jobs of the whole bot, or to none if another registry set it \
                     first. A plugin should register its job functions alone",
                    settings.join(", ")
                );
            }
        }
    }
}

#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
impl Registered {
    /// Whether anyone registered something of the kind `what`.
    #[cfg(feature = "http-mode")]
    pub(crate) fn has(&self, what: What) -> bool {
        self.names.keys().any(|(found, _)| *found == what)
    }

    /// Takes `name` for `owner`. When it is taken, notes the problem and
    /// returns `false`.
    pub(crate) fn claim(&mut self, what: What, name: &str, owner: Owner) -> bool {
        use std::collections::hash_map::Entry;
        match self.names.entry((what, name.to_owned())) {
            Entry::Vacant(free) => {
                free.insert(owner);
                true
            }
            Entry::Occupied(taken) => {
                self.problems.push(format!(
                    "two {} are named `{name}`{}; give one another name",
                    what.name(),
                    registered_by(&[*taken.get(), owner])
                ));
                false
            }
        }
    }

    /// Notes that `owner` keeps the settings type `T` under `name`.
    pub(crate) fn claim_settings<T: 'static>(&mut self, name: &'static str, owner: Owner) {
        let (id, type_name) = (TypeId::of::<T>(), std::any::type_name::<T>());
        let (first, first_type, first_owner) =
            *self.settings.entry(name).or_insert((id, type_name, owner));
        if first != id {
            self.problems.push(format!(
                "the settings types `{first_type}` and `{type_name}`{} are both named `{name}`, \
                 so each would overwrite what the other saved; give one another \
                 `ConfigSection::NAME`",
                registered_by(&[first_owner, owner])
            ));
        }
    }

    /// Takes `name`, in use already, for `owner` unless it was claimed.
    pub(crate) fn assume(&mut self, what: What, name: &str, owner: Owner) {
        self.names.entry((what, name.to_owned())).or_insert(owner);
    }

    /// Adds a line to log when the bot is built.
    pub(crate) fn note(&mut self, note: String) {
        self.notes.push(note);
    }

    /// Notes that the `Jobs` registry of the plugin `owner` has `settings`.
    pub(crate) fn job_settings(&mut self, owner: Owner, settings: Vec<&'static str>) {
        if owner.plugin.is_some() && !settings.is_empty() {
            self.job_settings.push((owner, settings));
        }
    }
}

/// Checks the commands that belong to certain servers, each with its servers:
/// their names must differ from each other and from the global ones, since
/// the name leads to the handler, and Discord's limits hold in every server.
#[cfg_attr(
    not(all(feature = "gateway", not(target_arch = "wasm32"))),
    allow(dead_code)
)]
pub(crate) fn check_guild_commands(router: &Router, problems: &mut Vec<String>) {
    let of_guilds = router.guild_specs();
    let mut guilds: Vec<GuildId> = Vec::new();
    for (index, (home, spec)) in of_guilds.iter().enumerate() {
        if spec.kind() == CommandKind::EntryPoint {
            // discord: interactions/application-commands.mdx, "Entry Point
            // Commands".
            problems.push(format!(
                "the entry point command `{}` cannot belong to a server; Discord takes it only \
                 as a global command",
                spec.name()
            ));
        }
        let same = |other: &CommandSpec| other.kind() == spec.kind() && other.name() == spec.name();
        let earlier = of_guilds[..index].iter().map(|(_, other)| other);
        if router.specs().iter().chain(earlier).any(same) {
            problems.push(format!(
                "`{}` is registered twice{}; a command of `guild_commands` needs a name no other \
                 command of the bot has (for several servers, give one call all of them)",
                spec.name(),
                registered_by(&router.owners_of(spec.name()))
            ));
        }
        for guild in home.all() {
            if !guilds.contains(&guild) {
                guilds.push(guild);
            }
        }
    }
    let mut found = Vec::new();
    for guild in guilds {
        let mut specs: Vec<CommandSpec> = Vec::new();
        for (home, spec) in of_guilds {
            let known =
                |other: &CommandSpec| other.kind() == spec.kind() && other.name() == spec.name();
            if home.contains(Some(guild)) && !specs.iter().any(known) {
                specs.push(spec.clone());
            }
        }
        check_specs(router, &specs, &mut found);
    }
    for problem in found {
        // The same mistake counts once, however many servers have it.
        if !problems.contains(&problem) {
            problems.push(problem);
        }
    }
}

/// Checks the commands that are registered everywhere.
pub(crate) fn check_commands(router: &Router, problems: &mut Vec<String>) {
    check_specs(router, router.specs(), problems);
}

fn check_specs(router: &Router, specs: &[CommandSpec], problems: &mut Vec<String>) {
    let mut seen: HashMap<(usize, &str), usize> = HashMap::new();
    let mut counts = [0usize; 3];
    let mut entry_points = 0usize;
    for spec in specs {
        if let Err(error) = spec.validate() {
            problems.push(format!("command `{}`: {error}", spec.name()));
        }
        let kind = match spec.kind() {
            CommandKind::Slash => 0,
            CommandKind::User => 1,
            CommandKind::Message => 2,
            _ => {
                entry_points += 1;
                3
            }
        };
        if kind < 3 {
            counts[kind] += 1;
        }
        *seen.entry((kind, spec.name())).or_default() += 1;
    }
    // discord: interactions/application-commands.mdx, "Entry Point
    // Commands": an app has one entry point command.
    if entry_points > 1 {
        problems.push(format!(
            "{entry_points} entry point commands are registered; an app has at most one"
        ));
    }
    let mut duplicates: Vec<_> = seen.into_iter().filter(|(_, count)| *count > 1).collect();
    duplicates.sort();
    for ((_, name), count) in duplicates {
        problems.push(format!(
            "`{name}` is registered {count} times{}; command names must be unique per kind",
            registered_by(&router.owners_of(name))
        ));
    }
    // discord: interactions/application-commands.mdx, "Registering a
    // Command": 100 slash commands, 15 user and 15 message commands.
    let limits = [
        ("slash", GLOBAL_CHAT_COMMANDS),
        ("user menu", CONTEXT_MENU_COMMANDS),
        ("message menu", CONTEXT_MENU_COMMANDS),
    ];
    for ((what, limit), count) in limits.into_iter().zip(counts) {
        if count > limit {
            problems.push(format!(
                "{count} {what} commands are registered; Discord allows {limit} (group related \
                 slash commands as subcommands with #[group])"
            ));
        }
    }
}

/// The start of the custom IDs of RDA's own components.
const OWN_PREFIX: &str = "rda:";

/// Refuses component and modal routes whose prefix starts with
/// [`VIEW_PREFIX`]: the worker hands every such custom ID to the
/// in-memory Views, so the route would never be reached. Warns about those
/// that start with [`OWN_PREFIX`].
pub(crate) fn check_view_prefixes(router: &Router, problems: &mut Vec<String>) {
    for (what, prefix) in router.custom_id_prefixes() {
        if prefix.starts_with(VIEW_PREFIX) {
            problems.push(format!(
                "the {what} prefix `{prefix}` starts with `{VIEW_PREFIX}`, which is kept for the \
                 custom IDs of in-memory Views, so it would never receive a click; give it \
                 another prefix"
            ));
        } else if prefix.starts_with(OWN_PREFIX) {
            tracing::warn!(
                "the {what} prefix `{prefix}` starts with `{OWN_PREFIX}`, which RDA uses for the \
                 buttons of its prompts and of `/help`, so the handler can get their clicks; give \
                 it another prefix (a later version of RDA will refuse this one)"
            );
        }
    }
}

pub(crate) fn check_prefixes(what: &str, prefixes: &[Prefix], problems: &mut Vec<String>) {
    for (index, first) in prefixes.iter().enumerate() {
        for second in &prefixes[index + 1..] {
            let owners = registered_by(&[first.owner, second.owner]);
            let (first, second) = (first.text, second.text);
            if first.starts_with(second) || second.starts_with(first) {
                problems.push(format!(
                    "the {what} templates starting `{first}` and `{second}` overlap{owners}: one \
                     prefix starts the other, so one would receive the other's custom IDs; give \
                     them distinct prefixes"
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interaction::IncomingInteraction;
    use crate::interaction::command::{Defer, ResponseSettings};

    struct Form;

    impl Component for Form {
        fn prefix(&self) -> &'static str {
            "form"
        }

        fn call(
            &self,
            _: IncomingInteraction,
        ) -> rda_base::rt::BoxFuture<'static, crate::error::Result> {
            Box::pin(async { Ok(()) })
        }

        fn settings(&self) -> ResponseSettings {
            ResponseSettings::new().defer(Defer::Off)
        }
    }

    #[test]
    fn a_registered_component_keeps_its_settings() {
        for component in (Form, Form).into_components() {
            assert_eq!(component.prefix(), "form");
            assert_eq!(Component::settings(&component), Form.settings());
        }
    }

    #[test]
    fn tuples_of_components_nest() {
        let components = ((Form, Form), Form, (Form, (Form,))).into_components();
        assert_eq!(components.len(), 5);
    }
}

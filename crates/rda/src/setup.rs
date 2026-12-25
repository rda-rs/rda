//! Registration shared by the gateway client builder and the HTTP-mode
//! bot builder: the [`IntoCommands`] and [`IntoComponents`] conversions,
//! [`BuildError`] and the setup checks both builders run.

use std::collections::HashMap;
use std::fmt;

use rda_model::command::{CommandKind, CommandSpec};
use rda_model::limits::{CONTEXT_MENU_COMMANDS, GLOBAL_CHAT_COMMANDS};
use rda_model::permissions::Permissions;

use crate::interaction::command::Command;
use crate::interaction::component::Component;
use crate::interaction::router::Router;
use crate::interaction::view::VIEW_PREFIX;

/// Commands to register: one command or a tuple of up to 64. Tuples nest,
/// so `((a, b), c)` works too, for larger sets.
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

/// Component handlers (or modal handlers) to register: one `#[component]`
/// / `#[modal]` or a tuple of up to 64.
pub trait IntoComponents {
    /// Each handler, in order.
    fn into_components(self) -> Vec<Box<dyn Component>>;
}

impl<C: Component> IntoComponents for C {
    fn into_components(self) -> Vec<Box<dyn Component>> {
        vec![Box::new(self)]
    }
}

impl Component for Box<dyn Component> {
    fn prefix(&self) -> &'static str {
        (**self).prefix()
    }

    fn call(
        &self,
        interaction: crate::interaction::IncomingInteraction,
    ) -> rda_base::rt::BoxFuture<'static, crate::error::Result> {
        (**self).call(interaction)
    }
}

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

        impl<$first: Component, $($rest: Component),*> IntoComponents for ($first, $($rest,)*) {
            #[allow(non_snake_case)]
            fn into_components(self) -> Vec<Box<dyn Component>> {
                let ($first, $($rest,)*) = self;
                vec![Box::new($first) as Box<dyn Component>, $(Box::new($rest)),*]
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

pub(crate) fn check_commands(specs: &[CommandSpec], problems: &mut Vec<String>) {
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
            "`{name}` is registered {count} times; command names must be unique per kind"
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

pub(crate) fn check_prefixes(what: &str, prefixes: &[&'static str], problems: &mut Vec<String>) {
    for (index, first) in prefixes.iter().enumerate() {
        for second in &prefixes[index + 1..] {
            if first.starts_with(second) || second.starts_with(first) {
                problems.push(format!(
                    "the {what} templates starting `{first}` and `{second}` overlap: one prefix \
                     starts the other, so one would receive the other's custom IDs; give them \
                     distinct prefixes"
                ));
            }
        }
    }
}

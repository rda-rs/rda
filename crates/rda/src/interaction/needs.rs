//! Which shared values the handlers take as [`State<T>`](super::ctx::State),
//! so that building a bot can warn about one that nothing provides, and not
//! only the first use of the handler.
//!
//! Every parameter type may name its values with the hidden
//! `needs_states` of its trait, and commands and components add up those of
//! their parameters. A type that names none is never warned about: an
//! `Option<State<T>>` does without the value, and a parameter type of the
//! bot's own may too.

#![cfg_attr(
    not(any(
        all(feature = "gateway", not(target_arch = "wasm32")),
        feature = "http-mode"
    )),
    allow(dead_code)
)]

use std::any::{TypeId, type_name};

use super::command::Command;
use super::ctx::States;

/// One value a handler cannot run without.
#[derive(Clone, Debug)]
struct Need {
    /// Where the handler is: `/config set` for a subcommand.
    path: String,
    id: TypeId,
    name: &'static str,
}

/// Collects the shared values one handler, or one command with its
/// subcommands, cannot run without. Public for the macros' code only.
#[derive(Debug)]
pub struct StateNeeds {
    path: String,
    found: Vec<Need>,
}

impl StateNeeds {
    /// For the handler at `path`.
    pub(crate) fn of(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            found: Vec::new(),
        }
    }

    /// Notes that the handler takes a `State<T>`.
    pub fn state<T: 'static>(&mut self) {
        self.found.push(Need {
            path: self.path.clone(),
            id: TypeId::of::<T>(),
            name: type_name::<T>(),
        });
    }

    /// Notes what the subcommand `command` takes.
    pub fn subcommand(&mut self, command: &dyn Command) {
        let outer = self.path.len();
        self.path.push(' ');
        self.path.push_str(command.spec().name());
        command.needs_states(self);
        self.path.truncate(outer);
    }
}

/// The shared values the registered handlers take.
#[derive(Clone, Debug, Default)]
pub(crate) struct Needs(Vec<(String, Need)>);

impl Needs {
    /// Adds what a handler takes; `label` names the handler, given its path.
    pub(crate) fn add(&mut self, needs: StateNeeds, label: impl Fn(&str) -> String) {
        let found = needs.found.into_iter();
        self.0.extend(found.map(|need| (label(&need.path), need)));
    }

    /// A warning for each handler and value that `states` does not have.
    pub(crate) fn missing(&self, states: &States) -> Vec<String> {
        let mut warnings = Vec::new();
        for (handler, need) in &self.0 {
            if states.contains(need.id) {
                continue;
            }
            let missing = States::missing(need.id, need.name);
            let warning = format!("{handler} cannot run: {missing}");
            // A group that plugins extend is registered twice.
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
        warnings
    }
}

#[cfg(test)]
mod tests {
    use super::super::builder::{CommandBuilder, GroupBuilder};
    use super::super::ctx::{Ctx, Extract, State};
    use super::*;
    use crate::error::Result;

    struct Db;
    struct Settings;

    /// A parameter of the bot's own that can do without its state.
    struct Lenient;

    impl Extract for Lenient {
        async fn extract(ctx: &Ctx) -> Result<Self> {
            let _ = ctx.state::<Db>();
            Ok(Self)
        }
    }

    fn missing(command: &dyn Command, states: &States) -> Vec<String> {
        let mut needs = StateNeeds::of(format!("/{}", command.spec().name()));
        command.needs_states(&mut needs);
        let mut all = Needs::default();
        all.add(needs, |path| format!("the command `{path}`"));
        all.missing(states)
    }

    #[test]
    fn a_missing_state_is_named_with_the_handler() {
        let command = CommandBuilder::slash("add", "Adds")
            .handler(async |_: Ctx, _: State<Db>, _: State<Settings>| Ok(()));
        let mut states = States::default();
        states.insert(Settings);
        let found = missing(&command, &states);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("`/add`"), "{found:?}");
        assert!(found[0].contains("::Db`"), "{found:?}");
        assert!(found[0].contains(".state(..)"), "{found:?}");
        states.insert(Db);
        assert!(missing(&command, &states).is_empty());
    }

    #[test]
    fn a_parameter_that_does_without_the_state_is_fine() {
        let command = CommandBuilder::slash("show", "Shows")
            .handler(async |_: Ctx, _: Option<State<Db>>, _: Lenient| Ok(()));
        assert!(missing(&command, &States::default()).is_empty());
    }

    #[test]
    fn a_subcommand_is_named_with_its_path() {
        let set = CommandBuilder::slash("set", "Sets").handler(async |_: Ctx, _: State<Db>| Ok(()));
        let show = CommandBuilder::slash("show", "Shows")
            .handler(async |_: Ctx, _: State<Settings>| Ok(()));
        let group = GroupBuilder::new("config", "Settings")
            .subcommand(set)
            .subcommand(show)
            .build();
        let found = missing(&group, &States::default());
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains("`/config set`"), "{found:?}");
        assert!(found[1].contains("`/config show`"), "{found:?}");
    }
}

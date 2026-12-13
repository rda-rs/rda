//! Commands, components and modals without macros: [`CommandBuilder`]
//! and [`ComponentBuilder`].
//!
//! `#[command]` covers most bots. The builder is for commands decided at
//! run time (from a config file, per server) and for code that avoids
//! procedural macros. The handler is an async function or closure taking a
//! [`Ctx`] and up to four [extractors](super::ctx::Extract), the same ones
//! `#[command]` parameters use; options are read with
//! [`Ctx::option`](super::ctx::Ctx::option).
//!
//! ```
//! use rda::interaction::builder::CommandBuilder;
//! use rda::interaction::ctx::Ctx;
//! use rda::model::command::{CommandOption, OptionKind};
//!
//! let roll = CommandBuilder::slash("roll", "Rolls a die")
//!     .option(
//!         CommandOption::new(OptionKind::Integer, "sides", "Number of sides")
//!             .value_range(Some(2.0), Some(100.0)),
//!     )
//!     .handler(async |ctx: Ctx| {
//!         let sides: Option<i64> = ctx.option("sides")?;
//!         ctx.reply(format!("Rolling a d{}", sides.unwrap_or(6))).await?;
//!         Ok(())
//!     });
//! # let _ = roll;
//! ```

use std::fmt;
use std::future::Future;
use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_model::command::{CommandOption, CommandSpec};

use super::Interaction;
use super::command::{Command, Defer, ResponseSettings};
use super::component::Component;
use super::cooldown::Cooldown;
use super::ctx::{Ctx, Entry, Extract};
use crate::error::Result;

/// Builds a [`Command`] from a definition and a handler. See the
/// [module documentation](self).
#[derive(Clone, Debug)]
#[must_use]
pub struct CommandBuilder {
    spec: CommandSpec,
    settings: ResponseSettings,
    cooldown: Option<Arc<Cooldown>>,
}

impl CommandBuilder {
    /// A slash command `/name`.
    pub fn slash(name: impl Into<String>, description: impl Into<String>) -> Self {
        Self::from_spec(CommandSpec::slash(name, description))
    }

    /// An entry `name` in a user's context menu (Apps).
    pub fn user_menu(name: impl Into<String>) -> Self {
        Self::from_spec(CommandSpec::user(name))
    }

    /// An entry `name` in a message's context menu (Apps).
    pub fn message_menu(name: impl Into<String>) -> Self {
        Self::from_spec(CommandSpec::message(name))
    }

    /// A builder for a definition made elsewhere, for settings
    /// `CommandSpec` has and this builder does not wrap (permissions,
    /// contexts, localizations).
    pub fn from_spec(spec: CommandSpec) -> Self {
        Self {
            spec,
            settings: ResponseSettings::new(),
            cooldown: None,
        }
    }

    /// Adds an option. Required options must come before optional ones.
    pub fn option(mut self, option: CommandOption) -> Self {
        self.spec = self.spec.option(option);
        self
    }

    /// Sets when an unanswered use is deferred (the `defer` key of
    /// `#[command]`).
    pub fn defer(mut self, defer: Defer) -> Self {
        self.settings = self.settings.defer(defer);
        self
    }

    /// Makes answers seen only by the user (the `ephemeral` key).
    pub fn ephemeral(mut self) -> Self {
        self.settings = self.settings.ephemeral(true);
        self
    }

    /// Limits how often the command may be used (the `cooldown` key).
    pub fn cooldown(mut self, cooldown: Cooldown) -> Self {
        self.cooldown = Some(Arc::new(cooldown));
        self
    }

    /// The definition so far.
    pub fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    /// Finishes the command with its handler.
    pub fn handler<M: 'static>(self, handler: impl CtxHandler<M>) -> BuiltCommand {
        BuiltCommand {
            spec: self.spec,
            settings: self.settings,
            cooldown: self.cooldown,
            handler: Arc::new(Erase(Arc::new(handler), std::marker::PhantomData)),
        }
    }
}

/// A command made by [`CommandBuilder::handler`]. Register it like a
/// `#[command]`.
#[derive(Clone)]
pub struct BuiltCommand {
    spec: CommandSpec,
    settings: ResponseSettings,
    cooldown: Option<Arc<Cooldown>>,
    handler: Arc<dyn Run>,
}

impl fmt::Debug for BuiltCommand {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuiltCommand")
            .field("spec", &self.spec)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

impl Command for BuiltCommand {
    fn spec(&self) -> CommandSpec {
        self.spec.clone()
    }

    fn call(&self, interaction: Interaction) -> BoxFuture<'static, Result> {
        let handler = Arc::clone(&self.handler);
        let cooldown = self.cooldown.clone();
        Box::pin(async move {
            let ctx = Ctx::new(interaction)?;
            if let Some(cooldown) = &cooldown {
                ctx.check_cooldown(cooldown)?;
            }
            handler.run(ctx).await
        })
    }

    fn settings(&self) -> ResponseSettings {
        self.settings
    }
}

/// An async function usable as a [`CommandBuilder`] or
/// [`ComponentBuilder`] handler: a context ([`Ctx`], or
/// [`ComponentCtx`](super::component::ComponentCtx) /
/// [`ModalCtx`](super::modal::ModalCtx) for components and modals)
/// followed by up to four [`Extract`] types. `Marker` tells the forms
/// apart and is inferred.
pub trait CtxHandler<Marker>: Send + Sync + 'static {
    /// Extracts the parameters and runs the handler.
    fn call(self: Arc<Self>, ctx: Ctx) -> BoxFuture<'static, Result>;
}

macro_rules! ctx_handler {
    ($($param:ident),*) => {
        impl<F, Fut, First, $($param,)*> CtxHandler<fn(First, $($param,)*)> for F
        where
            F: Fn(First, $($param,)*) -> Fut + Send + Sync + 'static,
            First: Entry + Send + 'static,
            Fut: Future<Output = Result> + Send + 'static,
            $($param: Extract + Send + 'static,)*
        {
            #[allow(non_snake_case)]
            fn call(self: Arc<Self>, ctx: Ctx) -> BoxFuture<'static, Result> {
                Box::pin(async move {
                    $(let $param = <$param as Extract>::extract(&ctx).await?;)*
                    self(First::from_ctx(ctx), $($param,)*).await
                })
            }
        }
    };
}

ctx_handler!();
ctx_handler!(A);
ctx_handler!(A, B);
ctx_handler!(A, B, C);
ctx_handler!(A, B, C, D);

/// Builds a component or modal handler without macros: the handler gets
/// every interaction whose custom ID starts with the prefix. Register the
/// result with
/// [`ClientBuilder::components`](crate::client::ClientBuilder::components)
/// or [`modals`](crate::client::ClientBuilder::modals), like a
/// `#[component]` or `#[modal]`.
///
/// The handler reads the rest of the ID itself, from
/// [`ComponentCtx::custom_id`](super::component::ComponentCtx::custom_id),
/// and a modal's fields with
/// [`ModalCtx::form`](super::modal::ModalCtx::form).
///
/// ```
/// use rda::interaction::builder::ComponentBuilder;
/// use rda::interaction::component::ComponentCtx;
///
/// let vote = ComponentBuilder::new("vote:").handler(async |ctx: ComponentCtx| {
///     let answer = ctx.custom_id().trim_start_matches("vote:").to_owned();
///     ctx.reply(format!("You voted {answer}")).await?;
///     Ok(())
/// });
/// # let _ = vote;
/// ```
#[derive(Clone, Copy, Debug)]
#[must_use]
pub struct ComponentBuilder {
    prefix: &'static str,
}

impl ComponentBuilder {
    /// Handles custom IDs starting with `prefix`. Give each handler a
    /// distinct prefix that no other prefix starts with, ending with a
    /// separator such as `:`; the client's `build` checks for overlaps.
    pub fn new(prefix: &'static str) -> Self {
        Self { prefix }
    }

    /// Finishes the handler.
    pub fn handler<M: 'static>(self, handler: impl CtxHandler<M>) -> BuiltComponent {
        BuiltComponent {
            prefix: self.prefix,
            handler: Arc::new(Erase(Arc::new(handler), std::marker::PhantomData)),
        }
    }
}

/// A component or modal handler made by [`ComponentBuilder::handler`].
#[derive(Clone)]
pub struct BuiltComponent {
    prefix: &'static str,
    handler: Arc<dyn Run>,
}

impl fmt::Debug for BuiltComponent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BuiltComponent")
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl Component for BuiltComponent {
    fn prefix(&self) -> &'static str {
        self.prefix
    }

    fn call(&self, interaction: Interaction) -> BoxFuture<'static, Result> {
        let handler = Arc::clone(&self.handler);
        Box::pin(async move { handler.run(Ctx::new(interaction)?).await })
    }
}

/// The handler with its marker erased.
trait Run: Send + Sync + 'static {
    fn run(&self, ctx: Ctx) -> BoxFuture<'static, Result>;
}

struct Erase<H, M>(H, std::marker::PhantomData<fn() -> M>);

impl<H, M> Run for Erase<Arc<H>, M>
where
    H: CtxHandler<M>,
    M: 'static,
{
    fn run(&self, ctx: Ctx) -> BoxFuture<'static, Result> {
        Arc::clone(&self.0).call(ctx)
    }
}

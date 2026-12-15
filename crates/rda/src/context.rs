//! Traits shared by the handler contexts, for helper functions that work
//! with any of them.
//!
//! Every context type has its own methods, and the ones these traits name
//! are also inherent methods of each type, so a handler never needs the
//! traits. They are for helpers written once for several kinds of
//! handlers:
//!
//! - [`Context`]: every context ([`Ctx`], [`ComponentCtx`], [`ModalCtx`],
//!   [`AutocompleteCtx`], [`ErrorCtx`], and with the gateway `EventCtx`,
//!   `TaskCtx`, `JobCtx` and `Flow`): the REST client and the shared
//!   state.
//! - [`InteractionContext`]: the contexts that answer a user ([`Ctx`],
//!   [`ComponentCtx`], [`ModalCtx`]): who used it, where, and the replies.
//! - [`CanOpenModal`]: the contexts whose answer may be a modal ([`Ctx`],
//!   [`ComponentCtx`]); a modal submission cannot answer with another
//!   modal.
//!
//! The traits are sealed: they are implemented by RDA's contexts only, so
//! methods can be added to them without breaking anyone.
//!
//! # Examples
//!
//! ```
//! use rda::prelude::*;
//!
//! struct Db;
//!
//! impl Db {
//!     fn greeting(&self) -> &'static str {
//!         "Welcome back!"
//!     }
//! }
//!
//! /// Answers with the greeting, from a command, a button or a modal.
//! async fn greet(ctx: &impl InteractionContext) -> Result {
//!     let db = ctx.state::<Db>()?;
//!     ctx.reply(db.greeting()).ephemeral().await?;
//!     Ok(())
//! }
//!
//! /// Greets you
//! #[command]
//! async fn hello(ctx: Ctx) -> Result {
//!     greet(&ctx).await
//! }
//!
//! #[component("greet")]
//! async fn greet_button(ctx: ComponentCtx) -> Result {
//!     greet(&ctx).await
//! }
//! # let _ = (hello, greet_button);
//! ```
//!
//! [`Ctx`]: crate::interaction::ctx::Ctx
//! [`ComponentCtx`]: crate::interaction::component::ComponentCtx
//! [`ModalCtx`]: crate::interaction::modal::ModalCtx
//! [`AutocompleteCtx`]: crate::interaction::autocomplete::AutocompleteCtx
//! [`ErrorCtx`]: crate::interaction::router::ErrorCtx

use std::future::Future;

use rda_base::rt::{MaybeSend, MaybeSync};
use rda_http::builders::Reply;
use rda_http::client::Http;
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::user::Locale;

use crate::error::Result;
use crate::interaction::autocomplete::AutocompleteCtx;
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::{Ctx, State};
use crate::interaction::modal::ModalCtx;
use crate::interaction::reply::ReplyBuilder;
use crate::interaction::router::ErrorCtx;

mod sealed {
    /// Keeps the context traits to RDA's own contexts.
    pub trait Sealed {}
}

/// What every handler context has: the REST client and the bot's shared
/// state. See the [module](self) for the types that implement it.
pub trait Context: sealed::Sealed + MaybeSend + MaybeSync + 'static {
    /// The REST client.
    ///
    /// Most contexts always have one, and their inherent `http()` returns
    /// it directly; `TaskCtx` and `JobCtx` have none when their runner or
    /// worker was started by hand without one, so the common form is a
    /// `Result`.
    ///
    /// # Errors
    ///
    /// An internal error when the context has no REST client: only for a
    /// task runner or job worker started without one.
    fn http(&self) -> Result<&Http>;

    /// The shared value of type `T`, given to the client with
    /// [`state`](crate::interaction::router::Router::state) (on the client
    /// builder or a router): the same value a `State<T>` handler parameter
    /// gets.
    ///
    /// # Errors
    ///
    /// An internal error when no value of type `T` was provided.
    fn state<T: MaybeSend + MaybeSync + 'static>(&self) -> Result<State<T>>;
}

/// What the contexts that answer a user have: who used the command,
/// component or modal, where, and the replies. Implemented by
/// [`Ctx`], [`ComponentCtx`] and [`ModalCtx`].
pub trait InteractionContext: Context {
    /// The user who used it.
    fn user_id(&self) -> UserId;

    /// The guild it was used in.
    ///
    /// # Errors
    ///
    /// A user error ("This only works in a server.") outside a guild, so
    /// `?` answers the user.
    fn guild_id(&self) -> Result<GuildId>;

    /// The channel it was used in, if Discord named one.
    fn channel_id(&self) -> Option<ChannelId>;

    /// The language the user has Discord set to; `None` when Discord sent
    /// none, and for a prefix command (see [`Ctx::locale`]).
    fn locale(&self) -> Option<&Locale>;

    /// Answers, whatever the state: the first answer, the deferred
    /// placeholder, or a followup once answered. Chain options on the
    /// returned [`ReplyBuilder`] and `.await` it; see [`Ctx::reply`].
    ///
    /// # Errors
    ///
    /// At the `.await`, as for [`Ctx::reply`].
    fn reply(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_>;

    /// Sends a followup message after the first answer; see
    /// [`Ctx::followup`].
    ///
    /// # Errors
    ///
    /// At the `.await`, as for [`Ctx::followup`].
    fn followup(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_>;

    /// Acknowledges the use and shows a loading state, for work that takes
    /// longer than 3 seconds; see [`Ctx::defer`].
    ///
    /// # Errors
    ///
    /// As for [`Ctx::defer`].
    fn defer(&self) -> impl Future<Output = Result> + MaybeSend + '_;
}

/// The contexts whose answer may be a modal: [`Ctx`] and
/// [`ComponentCtx`]. A modal submission ([`ModalCtx`]) cannot answer with
/// another modal, so it does not implement this.
pub trait CanOpenModal: InteractionContext {
    /// Opens the modal `M` and waits for the user to send it; see
    /// [`Ctx::modal`].
    #[cfg(feature = "gateway")]
    fn modal<M: crate::interaction::modal::Modal>(
        &self,
    ) -> crate::interaction::modal::ModalRequest<'_, M>;

    /// Opens `form` as the answer; see [`Ctx::show_modal`].
    ///
    /// # Errors
    ///
    /// As for [`Ctx::show_modal`].
    fn show_modal(
        &self,
        form: rda_http::builders::modal::Modal,
    ) -> impl Future<Output = Result> + MaybeSend + '_;
}

/// Implements [`Context`] for a type with inherent `http` and `state`
/// methods, `http` returning `&Http` (`infallible`) or a `Result`.
macro_rules! context {
    ($type:ty, infallible) => {
        impl sealed::Sealed for $type {}

        impl Context for $type {
            fn http(&self) -> Result<&Http> {
                Ok(<$type>::http(self))
            }

            fn state<T: MaybeSend + MaybeSync + 'static>(&self) -> Result<State<T>> {
                <$type>::state(self)
            }
        }
    };
    ($type:ty, fallible) => {
        impl sealed::Sealed for $type {}

        impl Context for $type {
            fn http(&self) -> Result<&Http> {
                <$type>::http(self)
            }

            fn state<T: MaybeSend + MaybeSync + 'static>(&self) -> Result<State<T>> {
                <$type>::state(self)
            }
        }
    };
}

context!(Ctx, infallible);
context!(ComponentCtx, infallible);
context!(ModalCtx, infallible);
context!(AutocompleteCtx, infallible);
context!(ErrorCtx, infallible);
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
context!(crate::event::EventCtx, infallible);
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
context!(crate::tasks::TaskCtx, fallible);
#[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
context!(crate::jobs::JobCtx, fallible);
#[cfg(all(feature = "flows", not(target_arch = "wasm32")))]
context!(crate::flow::Flow, infallible);

/// Implements [`InteractionContext`] (and with `modal`, [`CanOpenModal`])
/// for a type that is or derefs to a [`Ctx`].
macro_rules! interaction_context {
    ($type:ty $(, $modal:ident)?) => {
        impl InteractionContext for $type {
            fn user_id(&self) -> UserId {
                Ctx::user_id(self)
            }

            fn guild_id(&self) -> Result<GuildId> {
                Ctx::guild_id(self)
            }

            fn channel_id(&self) -> Option<ChannelId> {
                Ctx::channel_id(self)
            }

            fn locale(&self) -> Option<&Locale> {
                Ctx::locale(self)
            }

            fn reply(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_> {
                Ctx::reply(self, reply)
            }

            fn followup(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_> {
                Ctx::followup(self, reply)
            }

            fn defer(&self) -> impl Future<Output = Result> + MaybeSend + '_ {
                Ctx::defer(self)
            }
        }

        $(interaction_context!(@$modal $type);)?
    };
    (@modal $type:ty) => {
        impl CanOpenModal for $type {
            #[cfg(feature = "gateway")]
            fn modal<M: crate::interaction::modal::Modal>(
                &self,
            ) -> crate::interaction::modal::ModalRequest<'_, M> {
                Ctx::modal(self)
            }

            fn show_modal(
                &self,
                form: rda_http::builders::modal::Modal,
            ) -> impl Future<Output = Result> + MaybeSend + '_ {
                Ctx::show_modal(self, form)
            }
        }
    };
}

interaction_context!(Ctx, modal);
interaction_context!(ComponentCtx, modal);
interaction_context!(ModalCtx);

#[cfg(test)]
mod tests {
    use super::*;

    fn is_context<C: Context>() {}
    fn opens_modals<C: CanOpenModal>() {}

    #[test]
    fn every_context_is_one() {
        is_context::<Ctx>();
        is_context::<ComponentCtx>();
        is_context::<ModalCtx>();
        is_context::<AutocompleteCtx>();
        is_context::<ErrorCtx>();
        opens_modals::<Ctx>();
        opens_modals::<ComponentCtx>();
        #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
        {
            is_context::<crate::event::EventCtx>();
            is_context::<crate::tasks::TaskCtx>();
            is_context::<crate::jobs::JobCtx>();
        }
    }
}

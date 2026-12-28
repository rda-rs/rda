//! How the `#[command]` macro treats a parameter: as one option
//! ([`SlashOption`]) or as a flattened group ([`Args`]). The compiler picks
//! the one impl that applies, which the macro cannot do from tokens.

use rda_base::rt::{BoxFuture, MaybeSend};
use rda_model::command::CommandOption;

use super::super::ctx::{Ctx, Extract};
use super::super::modal::Modal;
use super::super::needs::StateNeeds;
use super::{Args, Focused, SlashOption};
use crate::error::Result;
use crate::interaction::autocomplete::{AutocompleteCtx, Suggestion};

/// Marks [`SlashOption`] parameters.
pub struct OptionMarker;
/// Marks [`Args`] parameters.
pub struct ArgsMarker;
/// Marks [`Extract`] parameters.
pub struct ExtractMarker;
/// Marks [`Modal`] form parameters.
pub struct ModalMarker;

/// A command parameter.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be a command parameter",
    label = "not an option or extractor type",
    note = "use a type implementing `SlashOption` (String, integers, f64, bool, IDs, \
            User, Member, Role, a channel type, Mentionable, Attachment, \
            `Message` (with the `cache` feature), a `#[derive(Choice)]` enum or `Option` \
            of these), a `#[derive(Args)]` struct \
            or an extractor (`State<T>` or a type implementing `Extract`)"
)]
pub trait Param<M>: Sized {
    /// The parameter's option definitions (none for extractors).
    fn param_options(name: &str, description: &str) -> Vec<CommandOption>;
    /// Reads the parameter for one use.
    ///
    /// # Errors
    ///
    /// As for [`Options::get`](super::Options::get) or
    /// [`Extract::extract`].
    fn param_read<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Self>>;
    /// Suggestions for `focused`, if the parameter completes it.
    fn param_complete<'a>(
        _ctx: &'a AutocompleteCtx,
        _focused: &'a Focused,
    ) -> Option<BoxFuture<'a, Result<Vec<Suggestion>>>> {
        None
    }
    /// Whether the parameter's option `option` opted out of the
    /// built-in checks on autocomplete.
    fn param_autocomplete_unchecked(_option: &str) -> bool {
        false
    }
    /// Names the shared values the parameter cannot do without.
    fn param_needs_states(_needs: &mut StateNeeds) {}
}

impl<T: SlashOption + MaybeSend + 'static> Param<OptionMarker> for T {
    fn param_options(name: &str, description: &str) -> Vec<CommandOption> {
        vec![T::option(name, description)]
    }

    fn param_read<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Self>> {
        let value = ctx.options().get(name);
        Box::pin(async move { value })
    }
}

impl<T: Args + MaybeSend + 'static> Param<ArgsMarker> for T {
    fn param_options(_: &str, _: &str) -> Vec<CommandOption> {
        T::options()
    }

    fn param_read<'a>(ctx: &'a Ctx, _: &'a str) -> BoxFuture<'a, Result<Self>> {
        let value = T::read(&ctx.options());
        Box::pin(async move { value })
    }

    fn param_complete<'a>(
        ctx: &'a AutocompleteCtx,
        focused: &'a Focused,
    ) -> Option<BoxFuture<'a, Result<Vec<Suggestion>>>> {
        T::complete(ctx, focused)
    }

    fn param_autocomplete_unchecked(option: &str) -> bool {
        T::autocomplete_unchecked(option)
    }
}

impl<T: Modal + MaybeSend + 'static> Param<ModalMarker> for T {
    fn param_options(_: &str, _: &str) -> Vec<CommandOption> {
        Vec::new()
    }

    fn param_read<'a>(ctx: &'a Ctx, _: &'a str) -> BoxFuture<'a, Result<Self>> {
        let form = match ctx.interaction() {
            Some(interaction) => T::read(interaction),
            None => Err(crate::Error::needs_interaction()),
        };
        Box::pin(async move { form })
    }
}

impl<T: Extract + MaybeSend + 'static> Param<ExtractMarker> for T {
    fn param_options(_: &str, _: &str) -> Vec<CommandOption> {
        Vec::new()
    }

    fn param_read<'a>(ctx: &'a Ctx, _: &'a str) -> BoxFuture<'a, Result<Self>> {
        Box::pin(T::extract(ctx))
    }

    fn param_needs_states(needs: &mut StateNeeds) {
        T::needs_states(needs);
    }
}

/// Marks message parameters: a STRING option with a message link or
/// ID, fetched when the command runs.
#[cfg(feature = "cache")]
pub struct MessageMarker;

/// A message, named in a STRING option by link or ID and fetched as in
/// a prefix command: only messages of the server the command was used
/// in that the user can read.
#[cfg(feature = "cache")]
impl Param<MessageMarker> for rda_model::message::Message {
    fn param_options(name: &str, description: &str) -> Vec<CommandOption> {
        vec![String::option(name, description)]
    }

    fn param_read<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Self>> {
        Box::pin(async move {
            let text: String = ctx.options().get(name)?;
            let label = format!("Option `{name}`");
            crate::interaction::prefix::read_message(ctx, text.trim(), &label)
                .await?
                .ok_or_else(|| {
                    let shown = text.replace('`', "'");
                    let mut error = super::OptionError::invalid_text(
                        crate::texts::OPTION_NOT_A_MESSAGE,
                        format!("is not a message link or ID: `{shown}`."),
                    );
                    error.name = name.to_owned();
                    error.into_error()
                })
        })
    }
}

/// An optional message; see the impl for `Message`.
#[cfg(feature = "cache")]
impl Param<MessageMarker> for Option<rda_model::message::Message> {
    fn param_options(name: &str, description: &str) -> Vec<CommandOption> {
        vec![Option::<String>::option(name, description)]
    }

    fn param_read<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Self>> {
        Box::pin(async move {
            match ctx.options().get::<Option<String>>(name)? {
                None => Ok(None),
                Some(_) => {
                    <rda_model::message::Message as Param<MessageMarker>>::param_read(ctx, name)
                        .await
                        .map(Some)
                }
            }
        })
    }
}

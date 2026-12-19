//! [`CleanContent`]: a text parameter whose mentions are made safe.

use std::fmt;
use std::ops::Deref;

use rda_base::rt::BoxFuture;
use rda_model::command::CommandOption;
use rda_model::format::ContentSafe;
use rda_model::utils::args::Args;

use super::command::SlashOption as _;
use super::command::param::Param;
use super::ctx::{Ctx, cache_from};
use super::prefix::param::{PrefixParam, PrefixRest, arg_error};
use crate::error::Result;
use crate::helpers::clean::CacheNames;

/// Marks [`CleanContent`] parameters.
pub struct CleanMarker;

/// A text parameter delivered with its mentions written as names: the
/// user's text with `<@id>`, `<@&id>` and `<#id>` turned into `@name` and
/// `#name`, and `@everyone` and `@here` neutralised, ready to repeat in a
/// message without pinging anyone.
///
/// Use it in place of `String` in a slash or prefix command, also as
/// `Option<CleanContent>` and with `#[option(rest)]`. It registers a
/// string option. The cleaning is
/// [`rda::helpers::content_safe`](crate::helpers::content_safe) with
/// every part on ([`ContentSafe::new`]), with names from the cache
/// registered as state (the client's own cache) in the guild the command
/// was used in; without a cache, every mention becomes `@unknown-user`,
/// `@unknown-role` or `#unknown-channel`. Markdown is kept.
///
/// Length bounds (`min_length`, `max_length`) and autocomplete are not
/// available on it; take a `String` and clean it with
/// [`CleanContent::new`] for those.
///
/// # Examples
///
/// ```no_run
/// use rda::interaction::CleanContent;
/// use rda::interaction::ctx::Ctx;
/// use rda::prelude::*;
///
/// /// Repeats the text.
/// #[command(prefix)]
/// async fn say(ctx: Ctx, #[option(rest)] text: CleanContent) -> rda::Result {
///     ctx.reply(text.into_string()).await?;
///     Ok(())
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CleanContent(String);

impl CleanContent {
    /// Cleans `text` as a parameter of the command in `ctx` would be.
    pub fn new(ctx: &Ctx, text: &str) -> Self {
        let options = ContentSafe::new();
        let guild = ctx.maybe_guild_id();
        Self(match cache_from(ctx.states()) {
            Ok(cache) => rda_model::format::content_safe(
                text,
                &options,
                &CacheNames {
                    cache: &cache,
                    guild,
                },
            ),
            Err(_) => rda_model::format::content_safe(text, &options, &()),
        })
    }

    /// The cleaned text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The cleaned text, owned.
    pub fn into_string(self) -> String {
        self.0
    }
}

impl Deref for CleanContent {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for CleanContent {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for CleanContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<CleanContent> for String {
    fn from(content: CleanContent) -> Self {
        content.0
    }
}

impl Param<CleanMarker> for CleanContent {
    fn param_options(name: &str, description: &str) -> Vec<CommandOption> {
        vec![String::option(name, description)]
    }

    fn param_read<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Self>> {
        let value = ctx.options().get::<String>(name);
        Box::pin(async move { value.map(|text| Self::new(ctx, &text)) })
    }
}

impl Param<CleanMarker> for Option<CleanContent> {
    fn param_options(name: &str, description: &str) -> Vec<CommandOption> {
        vec![Option::<String>::option(name, description)]
    }

    fn param_read<'a>(ctx: &'a Ctx, name: &'a str) -> BoxFuture<'a, Result<Self>> {
        let value = ctx.options().get::<Option<String>>(name);
        Box::pin(async move { Ok(value?.map(|text| CleanContent::new(ctx, &text))) })
    }
}

impl PrefixParam<CleanMarker> for CleanContent {
    fn prefix_read<'a>(ctx: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>> {
        let value = args.parse::<String>().map_err(arg_error);
        Box::pin(async move { value.map(|text| Self::new(ctx, &text)) })
    }
}

impl PrefixParam<CleanMarker> for Option<CleanContent> {
    fn prefix_read<'a>(ctx: &'a Ctx, args: &'a mut Args<'_>) -> BoxFuture<'a, Result<Self>> {
        let value = args.optional::<String>().map_err(arg_error);
        Box::pin(async move { Ok(value?.map(|text| CleanContent::new(ctx, &text))) })
    }
}

impl PrefixRest<CleanMarker> for CleanContent {
    fn prefix_rest(ctx: &Ctx, args: &mut Args<'_>) -> Result<Self> {
        let text = <String as PrefixRest<_>>::prefix_rest(ctx, args)?;
        Ok(Self::new(ctx, &text))
    }
}

impl PrefixRest<CleanMarker> for Option<CleanContent> {
    fn prefix_rest(ctx: &Ctx, args: &mut Args<'_>) -> Result<Self> {
        let text = <Option<String> as PrefixRest<_>>::prefix_rest(ctx, args)?;
        Ok(text.map(|text| CleanContent::new(ctx, &text)))
    }
}

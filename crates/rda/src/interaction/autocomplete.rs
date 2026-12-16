//! Autocomplete: suggestions while a user types an option.
//!
//! Discord sends an autocomplete request for an option with autocomplete
//! enabled whenever its text changes. A completer named with
//! `#[option(autocomplete = path)]` is an
//! `async fn(ctx: AutocompleteCtx, typed: String) -> impl IntoSuggestions`:
//! it gets what was typed so far, can read the other options' partial
//! values with [`AutocompleteCtx::option`], and returns up to 25
//! suggestions. Hand-written handlers answer through [`suggest`]. Autocomplete requests
//! cannot be deferred: the answer must come within about 2.5 seconds, and a
//! late one is dropped (Discord shows only the latest request anyway).
//!
//! Discord does not force the user to pick a suggestion; any text can be
//! submitted, so the command still validates the final value.

use std::sync::Arc;

use rda_base::rt::{MaybeSend, MaybeSync};
use rda_http::api::ApplicationCommandAutocompleteCallbackRequest;
use rda_model::command::ChoiceValue;
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::interaction::InteractionCallbackType;
use rda_model::raw::RawValue;
use rda_model::str::Str;

use super::command::{Focused, Options, SlashOption};
use super::ctx::{Ctx, State};
use super::{IncomingInteraction, Responder, ResponseError};
use crate::error::{Error, Result};

/// The context of an autocomplete completer. It cannot answer: the
/// completer's return value is the answer.
#[derive(Clone, Debug)]
pub struct AutocompleteCtx {
    ctx: Ctx,
    /// The request; the same interaction `ctx` answers.
    interaction: Arc<IncomingInteraction>,
}

impl AutocompleteCtx {
    /// The context for an autocomplete `interaction`.
    ///
    /// # Errors
    ///
    /// As for [`Ctx::new`].
    pub fn new(interaction: IncomingInteraction) -> Result<Self> {
        Self::from_command_ctx(Ctx::new(interaction)?)
    }

    /// The autocomplete request.
    pub fn interaction(&self) -> &IncomingInteraction {
        &self.interaction
    }

    /// The context for the autocomplete request `ctx` answers.
    ///
    /// # Errors
    ///
    /// [`Error::needs_interaction`] when `ctx` answers a prefix command.
    pub(crate) fn from_command_ctx(ctx: Ctx) -> Result<Self> {
        let interaction = ctx
            .shared_interaction()
            .cloned()
            .ok_or_else(Error::needs_interaction)?;
        Ok(Self { ctx, interaction })
    }

    /// The command context underneath, for checks shared with command
    /// middleware. Not public: an autocomplete request cannot be
    /// answered through it.
    pub(crate) fn ctx(&self) -> &Ctx {
        &self.ctx
    }

    /// The autocomplete request, taken out of the context: without
    /// copying if this is the only clone.
    pub(crate) fn into_interaction(self) -> IncomingInteraction {
        let Self { ctx, interaction } = self;
        // The context holds the other reference to the request.
        drop(ctx);
        Arc::try_unwrap(interaction).unwrap_or_else(|shared| (*shared).clone())
    }

    /// The option being typed and its text so far (empty if Discord named
    /// none, which it always does).
    pub fn focused(&self) -> Focused {
        self.ctx.options().focused().unwrap_or_default()
    }

    /// The partial value of option `name` (usually a sibling of the focused
    /// one), or `None` if it is not filled in yet or not a valid `T`.
    pub fn option<T: SlashOption>(&self, name: &str) -> Option<T> {
        self.ctx.options().partial(name)
    }

    /// All options, for anything [`option`](Self::option) does not cover.
    pub fn options(&self) -> Options<'_> {
        self.ctx.options()
    }

    /// The user typing.
    pub fn user_id(&self) -> UserId {
        self.ctx.user_id()
    }

    /// The guild the command is used in.
    ///
    /// # Errors
    ///
    /// As for [`Ctx::guild_id`].
    pub fn guild_id(&self) -> Result<GuildId> {
        self.ctx.guild_id()
    }

    /// The channel the command is used in, if Discord named one.
    pub fn channel_id(&self) -> Option<ChannelId> {
        self.ctx.channel_id()
    }

    /// The REST client, for Discord calls the context has no helper for
    /// (see [`Ctx::http`]).
    pub fn http(&self) -> &rda_http::client::Http {
        self.ctx.http()
    }

    /// A shared value (see [`Ctx::state`]).
    ///
    /// # Errors
    ///
    /// As for [`Ctx::state`].
    pub fn state<T: MaybeSend + MaybeSync + 'static>(&self) -> Result<State<T>> {
        self.ctx.state()
    }
}

// discord: developers/interactions/receiving-and-responding.mdx,
// "Autocomplete" (max 25 choices) and application-commands.mdx, choice
// names are 1-100 characters.
/// The most suggestions Discord shows; more are dropped.
pub const MAX_SUGGESTIONS: usize = 25;
const MAX_NAME_CHARS: usize = 100;
const MAX_VALUE_CHARS: usize = 100;

/// One suggestion: the text shown and the value the option gets. Made
/// with [`Suggestion::new`] or [`Suggestion::text`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct Suggestion {
    /// What the user sees (cut to 100 characters; a suggestion with an
    /// empty name is not sent).
    pub name: String,
    /// The value submitted when it is picked; its type must match the
    /// option's type. A text value longer than 100 characters is not
    /// sent, since a shortened value would be another value.
    pub value: ChoiceValue,
}

impl Suggestion {
    /// A suggestion showing `name` with `value`.
    pub fn new(name: impl Into<String>, value: ChoiceValue) -> Self {
        Self {
            name: name.into(),
            value,
        }
    }

    /// A text suggestion whose value is its name.
    pub fn text(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            value: ChoiceValue::String(text.clone()),
            name: text,
        }
    }
}

/// What an autocomplete handler can return: `Vec<String>`, `Vec<&str>`,
/// `Vec<(name, i64)>`, `Vec<(name, f64)>`, `Vec<(name, String)>` or
/// `Vec<Suggestion>`.
pub trait IntoSuggestions {
    /// The suggestions, in order.
    fn into_suggestions(self) -> Vec<Suggestion>;
}

impl IntoSuggestions for Vec<Suggestion> {
    fn into_suggestions(self) -> Vec<Suggestion> {
        self
    }
}

impl IntoSuggestions for Vec<String> {
    fn into_suggestions(self) -> Vec<Suggestion> {
        self.into_iter().map(Suggestion::text).collect()
    }
}

impl IntoSuggestions for Vec<&str> {
    fn into_suggestions(self) -> Vec<Suggestion> {
        self.into_iter().map(Suggestion::text).collect()
    }
}

macro_rules! pair_suggestions {
    ($($value:ty => $variant:ident),* $(,)?) => {$(
        impl<N: Into<String>> IntoSuggestions for Vec<(N, $value)> {
            fn into_suggestions(self) -> Vec<Suggestion> {
                self.into_iter()
                    .map(|(name, value)| Suggestion::new(name, ChoiceValue::$variant(value.into())))
                    .collect()
            }
        }
    )*};
}

pair_suggestions!(i64 => Integer, f64 => Number, String => String);

/// Whether Discord accepts `suggestion` as an autocomplete choice: a name
/// (cut to 100 characters later, so only an empty one is wrong) and, for
/// text, a value of at most 100 characters. A value cannot be cut like a
/// name: the cut value would be a different one.
// discord: developers/interactions/application-commands.mdx, "Application
// Command Option Choice Structure": name 1-100 characters, value "up to
// 100 characters if string".
fn is_sendable(suggestion: &Suggestion) -> bool {
    let value_fits = match &suggestion.value {
        ChoiceValue::String(text) => text.chars().count() <= MAX_VALUE_CHARS,
        ChoiceValue::Integer(_) | ChoiceValue::Number(_) => true,
    };
    !suggestion.name.is_empty() && value_fits
}

/// The callback body for `suggestions`: the first 25 that Discord accepts
/// (see [`is_sendable`]), names cut to 100 characters.
fn body(suggestions: impl IntoSuggestions) -> ApplicationCommandAutocompleteCallbackRequest {
    let choices = suggestions
        .into_suggestions()
        .into_iter()
        .filter(is_sendable)
        .take(MAX_SUGGESTIONS)
        .map(|suggestion| {
            let name: String = suggestion.name.chars().take(MAX_NAME_CHARS).collect();
            let value = match suggestion.value {
                ChoiceValue::String(text) => RawValue::String(Str::from(text)),
                ChoiceValue::Integer(number) => RawValue::Int(number),
                ChoiceValue::Number(number) => RawValue::Float(number),
            };
            RawValue::Object(vec![
                (Str::from("name"), RawValue::String(Str::from(name))),
                (Str::from("value"), value),
            ])
        })
        .collect();
    let data = RawValue::Object(vec![(Str::from("choices"), RawValue::Array(choices))]);
    ApplicationCommandAutocompleteCallbackRequest::new(
        data,
        InteractionCallbackType::ApplicationCommandAutocompleteResult,
    )
}

/// Answers an autocomplete request with `suggestions`: at most 25 are
/// sent, names cut to 100 characters. Suggestions Discord would reject
/// the whole answer for are left out: an empty name, or a text value
/// longer than 100 characters.
///
/// # Errors
///
/// As for [`Responder::autocomplete`].
pub async fn suggest(
    responder: &Responder,
    suggestions: impl IntoSuggestions,
) -> Result<(), ResponseError> {
    responder.autocomplete(body(suggestions)).await
}

/// Answers an autocomplete request that failed a built-in check (see
/// [`Command::autocomplete_checks_at`](super::command::Command::autocomplete_checks_at))
/// with no suggestions. The user sees an empty list, never the error:
/// only choices can answer autocomplete, and an error would tell a user
/// who may not run the command why. A user error (missing permissions,
/// not an owner, a failed check) is logged at debug level, anything else
/// (a check that broke) as a warning.
///
/// # Errors
///
/// As for [`Responder::autocomplete`].
pub(crate) async fn withhold_suggestions(
    interaction: &IncomingInteraction,
    error: crate::Error,
) -> Result<(), ResponseError> {
    let command = interaction.core.name.as_deref().unwrap_or("?");
    if error.is_user() {
        tracing::debug!(command, %error, "autocomplete refused by a check");
    } else {
        tracing::warn!(command, %error, "an autocomplete check failed");
    }
    suggest(&interaction.responder, Vec::<Suggestion>::new()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_are_capped_and_typed() {
        let many: Vec<String> = (0..30).map(|i| format!("city {i}")).collect();
        let json = serde_json::to_string(&body(many)).unwrap();
        assert_eq!(json.matches(r#""name""#).count(), MAX_SUGGESTIONS);
        assert!(json.contains(r#""type":8"#), "{json}");

        let long = vec![("x".repeat(150), 7_i64)];
        let json = serde_json::to_string(&body(long)).unwrap();
        assert!(
            json.contains(&format!(r#""name":"{}","value":7"#, "x".repeat(100))),
            "{json}"
        );
    }

    #[test]
    fn suggestions_discord_rejects_are_left_out() {
        let mut suggestions = vec![
            (String::new(), "empty".to_owned()),
            ("Long".to_owned(), "v".repeat(101)),
            ("Fits".to_owned(), "v".repeat(100)),
        ];
        suggestions.extend((0..30).map(|i| (format!("city {i}"), format!("c{i}"))));
        let json = serde_json::to_string(&body(suggestions)).unwrap();
        assert!(!json.contains(r#""name":"","#), "{json}");
        assert!(!json.contains("Long") && !json.contains("empty"), "{json}");
        assert!(json.contains("Fits"), "{json}");
        assert_eq!(
            json.matches(r#""name""#).count(),
            MAX_SUGGESTIONS,
            "the dropped ones do not count toward the 25"
        );
    }
}

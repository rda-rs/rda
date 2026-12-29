//! Autocomplete: suggestions while a user types an option.
//!
//! Discord sends an autocomplete request for an option with autocomplete
//! enabled whenever its text changes. A completer named with
//! `#[option(autocomplete = path)]` is an
//! `async fn(ctx: AutocompleteCtx, typed: String) -> impl IntoSuggestions`:
//! it gets what was typed so far, can read the partial values of the other
//! options with [`AutocompleteCtx::partial`], and returns up to 25
//! suggestions; [`filter`] picks them from a list. Hand-written handlers
//! answer through [`suggest`]. Autocomplete requests cannot be deferred: the
//! answer must come within about 2.5 seconds, and a late one is dropped
//! (Discord shows only the latest request anyway).
//!
//! Discord does not force the user to pick a suggestion; any text can be
//! submitted, so the command still validates the final value.

use std::sync::Arc;

use rda_base::rt::{MaybeSend, MaybeSync};
use rda_http::api::AutocompleteInteractionCallbackRequest;
use rda_model::command::ChoiceValue;
use rda_model::id::{ChannelId, GuildId, UserId};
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

    /// The name of the command being typed, without its subcommands. For a
    /// completer of several commands, such as the one of
    /// [`Router::unknown_autocomplete`](super::router::Router::unknown_autocomplete).
    pub fn command_name(&self) -> &str {
        self.interaction().core.name.as_deref().unwrap_or_default()
    }

    /// The option being typed and its text so far (empty if Discord named
    /// none, which it always does).
    pub fn focused(&self) -> Focused {
        self.ctx.options().focused().unwrap_or_default()
    }

    /// The partial value of option `name` (usually a sibling of the focused
    /// one), or `None` if it is not filled in yet or not a valid `T`.
    ///
    /// `T` is any option type and is read exactly as a command parameter
    /// of that type would be: a `#[derive(Choice)]` enum, a number, a
    /// [`Duration`](std::time::Duration), a resolved user or channel, and
    /// so on. Unlike the command, it never fails: a value that does not
    /// parse yet reads as `None`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::interaction::autocomplete::AutocompleteCtx;
    ///
    /// #[derive(rda::Choice, Clone, Copy)]
    /// enum Kind {
    ///     Fruit,
    ///     Vegetable,
    /// }
    ///
    /// async fn complete_name(ctx: AutocompleteCtx, typed: String) -> Vec<&'static str> {
    ///     let list: &[&'static str] = match ctx.partial::<Kind>("kind") {
    ///         Some(Kind::Vegetable) => &["Carrot", "Leek"],
    ///         _ => &["Apple", "Banana"],
    ///     };
    ///     rda::interaction::autocomplete::filter(list.iter().copied(), &typed)
    /// }
    /// ```
    pub fn partial<T: SlashOption>(&self, name: &str) -> Option<T> {
        self.ctx.options().partial(name)
    }

    /// All options, for anything [`partial`](Self::partial) does not cover.
    pub fn options(&self) -> Options<'_> {
        self.ctx.options()
    }

    /// The user typing.
    pub fn user_id(&self) -> UserId {
        self.ctx.user_id()
    }

    /// The user typing, as Discord sent it with the request; see
    /// [`Ctx::user`].
    pub fn user(&self) -> &rda_model::user::User {
        self.ctx.user()
    }

    /// The server membership of the user typing, for example to suggest
    /// only what their roles allow; see [`Ctx::member`].
    ///
    /// # Errors
    ///
    /// As for [`Ctx::member`]: a user error in a DM.
    pub fn member(&self) -> Result<&super::resolved::Member> {
        self.ctx.member()
    }

    /// The language the user has Discord set to, to suggest translated
    /// names; see [`Ctx::locale`].
    pub fn locale(&self) -> Option<&rda_model::user::Locale> {
        self.ctx.locale()
    }

    /// The guild's preferred language; see [`Ctx::guild_locale`].
    pub fn guild_locale(&self) -> Option<&rda_model::user::Locale> {
        self.ctx.guild_locale()
    }

    /// The guild the command is used in.
    ///
    /// # Errors
    ///
    /// As for [`Ctx::guild_id`].
    pub fn guild_id(&self) -> Result<GuildId> {
        self.ctx.guild_id()
    }

    /// The channel the command is used in.
    pub fn channel_id(&self) -> ChannelId {
        self.ctx.channel_id()
    }

    /// The REST client, for Discord calls the context has no helper for
    /// (see [`Ctx::http`]).
    pub fn http(&self) -> crate::context::ContextHttp<'_> {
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

/// The candidates that match what the user typed, best matches first:
/// those starting with `typed`, then those containing it elsewhere, each
/// group in the candidates' order. Matching ignores case; an empty
/// `typed` matches everything. At most [`MAX_SUGGESTIONS`] (25, Discord's
/// limit) are returned.
///
/// The common completer body: return the result directly, since
/// `Vec<&str>` and `Vec<String>` are [`IntoSuggestions`]. For candidates
/// that are not text (pairs, structs), use [`filter_by`].
///
/// Lower-level equivalent: filter the candidates yourself and answer with
/// [`suggest`].
///
/// # Examples
///
/// ```
/// use rda::interaction::autocomplete::filter;
///
/// let fruits = ["Apple", "Pineapple", "Apricot", "Banana"];
/// assert_eq!(filter(fruits, "ap"), ["Apple", "Apricot", "Pineapple"]);
/// assert_eq!(filter(fruits, "").len(), 4);
/// ```
///
/// In a completer:
///
/// ```no_run
/// use rda::interaction::autocomplete::{AutocompleteCtx, filter};
///
/// const FRUITS: &[&str] = &["Apple", "Apricot", "Banana"];
///
/// async fn complete_fruit(_ctx: AutocompleteCtx, typed: String) -> Vec<&'static str> {
///     filter(FRUITS.iter().copied(), &typed)
/// }
/// ```
pub fn filter<I>(candidates: I, typed: &str) -> Vec<I::Item>
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    filter_by(candidates, typed, |candidate| candidate.as_ref())
}

/// [`filter`] for candidates that are not text: `name` gives the text of
/// each candidate to match `typed` against (usually what the user sees).
///
/// # Examples
///
/// ```
/// use rda::interaction::autocomplete::filter_by;
///
/// const ZONES: &[(&str, &str)] = &[
///     ("Berlin (Europe)", "Europe/Berlin"),
///     ("Tokyo (Asia)", "Asia/Tokyo"),
/// ];
/// let found = filter_by(ZONES.iter().copied(), "asia", |(name, _)| name);
/// assert_eq!(found, [("Tokyo (Asia)", "Asia/Tokyo")]);
/// ```
pub fn filter_by<I, F>(candidates: I, typed: &str, mut name: F) -> Vec<I::Item>
where
    I: IntoIterator,
    F: FnMut(&I::Item) -> &str,
{
    let typed = typed.to_lowercase();
    let mut starts = Vec::new();
    let mut contains = Vec::new();
    for candidate in candidates {
        let text = name(&candidate).to_lowercase();
        if text.starts_with(&typed) {
            // Enough prefix matches: nothing later can rank higher.
            if starts.len() < MAX_SUGGESTIONS {
                starts.push(candidate);
            }
        } else if contains.len() + starts.len() < MAX_SUGGESTIONS && text.contains(&typed) {
            contains.push(candidate);
        }
    }
    starts.extend(contains);
    starts.truncate(MAX_SUGGESTIONS);
    starts
}

/// What an autocomplete handler can return: `Vec<String>`, `Vec<&str>`,
/// `Vec<(name, value)>` with an `i64`, `f64`, `String` or `&str` as the value,
/// `Vec<Suggestion>`, or an [`rda::Result`](crate::Result) of one of these.
///
/// With a `Result` the handler can use `?`. An error shows the user an empty
/// list, since a request for suggestions cannot be answered with anything
/// else. It goes to the command's [error handlers](super::scope) and the log
/// like the error of a command.
///
/// # Examples
///
/// ```
/// use rda::interaction::autocomplete::{AutocompleteCtx, filter};
/// use rda::prelude::*;
///
/// struct Tags(Vec<String>);
///
/// async fn complete_tag(ctx: AutocompleteCtx, typed: String) -> Result<Vec<String>> {
///     let State(tags) = ctx.state::<Tags>()?;
///     Ok(filter(tags.0.iter().cloned(), &typed))
/// }
///
/// /// Shows a saved text
/// #[command]
/// async fn tag(
///     ctx: Ctx,
///     #[option(desc = "Its name", autocomplete = complete_tag)]
///     name: String,
/// ) -> Result {
///     ctx.reply(name).await?;
///     Ok(())
/// }
/// # let _ = tag;
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be the suggestions of an autocomplete function",
    label = "not a list of suggestions",
    note = "return a `Vec` of `String`, `&str`, `Suggestion` or a pair of a name and an `i64`, \
            `f64`, `String` or `&str`; or an `rda::Result` of such a `Vec`"
)]
pub trait IntoSuggestions {
    /// The suggestions, in order; none in place of an error.
    fn into_suggestions(self) -> Vec<Suggestion>;

    /// The suggestions, in order, or the error that kept the handler from
    /// finding them. What RDA calls. The provided version never fails.
    ///
    /// # Errors
    ///
    /// The handler's own error, when it returned a `Result`.
    fn try_into_suggestions(self) -> Result<Vec<Suggestion>>
    where
        Self: Sized,
    {
        Ok(self.into_suggestions())
    }
}

impl<T: IntoSuggestions> IntoSuggestions for Result<T> {
    fn into_suggestions(self) -> Vec<Suggestion> {
        self.map(T::into_suggestions).unwrap_or_default()
    }

    fn try_into_suggestions(self) -> Result<Vec<Suggestion>> {
        self?.try_into_suggestions()
    }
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

pair_suggestions!(i64 => Integer, f64 => Number, String => String, &str => String);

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
        _ => true,
    };
    !suggestion.name.is_empty() && value_fits
}

/// The callback body for `suggestions`: the first 25 that Discord accepts
/// (see [`is_sendable`]), names cut to 100 characters.
fn body(suggestions: impl IntoSuggestions) -> AutocompleteInteractionCallbackRequest {
    let choices = suggestions
        .into_suggestions()
        .into_iter()
        .filter(is_sendable)
        .take(MAX_SUGGESTIONS)
        .map(|suggestion| {
            let name: String = suggestion.name.chars().take(MAX_NAME_CHARS).collect();
            RawValue::Object(vec![
                (Str::from("name"), RawValue::String(Str::from(name))),
                (Str::from("value"), suggestion.value.into()),
            ])
        })
        .collect();
    let data = RawValue::Object(vec![(Str::from("choices"), RawValue::Array(choices))]);
    AutocompleteInteractionCallbackRequest::new(data)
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
    fn filter_ranks_prefixes_first_and_caps() {
        let names = ["Grape", "Apple", "pineapple", "APRICOT", "Banana"];
        assert_eq!(
            filter(names, "AP"),
            ["Apple", "APRICOT", "Grape", "pineapple"]
        );
        assert_eq!(filter(names, "xyz"), Vec::<&str>::new());
        assert_eq!(filter(names, ""), names);
        // Non-ASCII letters match regardless of case too.
        assert_eq!(filter(["Über", "Unter"], "üb"), ["Über"]);

        let many: Vec<String> = (0..40).map(|i| format!("item {i:02} x")).collect();
        let mut with_prefix = many.clone();
        with_prefix.push("x first".to_owned());
        let found = filter(with_prefix, "x");
        assert_eq!(found.len(), MAX_SUGGESTIONS);
        assert_eq!(
            found[0], "x first",
            "a later prefix match still ranks first"
        );

        let pairs = [("Tokyo", 1_i64), ("Kyoto", 2)];
        assert_eq!(
            filter_by(pairs, "kyo", |(name, _)| name),
            [("Kyoto", 2), ("Tokyo", 1)]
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

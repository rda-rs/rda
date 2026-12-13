//! Autocomplete: suggestions while a user types an option.
//!
//! Discord sends an autocomplete request for an option with autocomplete
//! enabled whenever its text changes. The handler reads what was typed so
//! far ([`Options::focused`](super::command::Options::focused)), optionally
//! the other options' partial values
//! ([`Options::partial`](super::command::Options::partial)), and answers
//! with up to 25 suggestions through [`suggest`]. Autocomplete requests
//! cannot be deferred: the answer must come within about 2.5 seconds, and a
//! late one is dropped (Discord shows only the latest request anyway).
//!
//! Discord does not force the user to pick a suggestion; any text can be
//! submitted, so the command still validates the final value.

use rda_http::api::ApplicationCommandAutocompleteCallbackRequest;
use rda_model::command::ChoiceValue;
use rda_model::interaction::InteractionCallbackType;
use rda_model::raw::RawValue;
use rda_model::str::Str;

use super::{Responder, ResponseError};

// discord: developers/interactions/receiving-and-responding.mdx,
// "Autocomplete" (max 25 choices) and application-commands.mdx, choice
// names are 1-100 characters.
/// The most suggestions Discord shows; more are dropped.
pub const MAX_SUGGESTIONS: usize = 25;
const MAX_NAME_CHARS: usize = 100;

/// One suggestion: the text shown and the value the option gets.
#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    /// What the user sees (cut to 100 characters).
    pub name: String,
    /// The value submitted when it is picked; its type must match the
    /// option's type.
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

/// The callback body for `suggestions`: at most 25, names cut to 100
/// characters.
fn body(suggestions: impl IntoSuggestions) -> ApplicationCommandAutocompleteCallbackRequest {
    let choices = suggestions
        .into_suggestions()
        .into_iter()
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

/// Answers an autocomplete request with `suggestions` (at most 25 are
/// sent, names cut to 100 characters).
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
}

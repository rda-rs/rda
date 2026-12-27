//! Typed modals: a struct describes the form, and a submission is read
//! back into it.
//!
//! `#[derive(rda::Modal)]` on a struct with named fields generates
//! [`Modal`]: [`Modal::form`] builds the form to show, and
//! [`Modal::read`] parses a submission. A `#[rda::modal("feedback:{ticket}")]`
//! handler is routed like a component and gets the parsed form as a
//! parameter:
//!
//! ```
//! use rda::interaction::ctx::Ctx;
//! use rda::interaction::modal::{Modal, ModalCtx};
//!
//! #[derive(rda::Modal)]
//! #[modal(title = "Feedback")]
//! struct Feedback {
//!     #[input(label = "Subject", max_length = 100)]
//!     subject: String,
//!     #[input(label = "Details", paragraph, placeholder = "What happened?")]
//!     details: Option<String>,
//! }
//!
//! #[rda::modal("feedback:{ticket}")]
//! async fn feedback_sent(ctx: ModalCtx, form: Feedback, ticket: u64) -> rda::Result {
//!     ctx.reply(format!("Ticket {ticket}: thanks for “{}”", form.subject)).await?;
//!     Ok(())
//! }
//!
//! /// Sends feedback
//! #[rda::command]
//! async fn feedback(ctx: Ctx) -> rda::Result {
//!     ctx.show_modal(Feedback::form(feedback_sent::id(7))).await
//! }
//! ```
//!
//! Field types: `String` is a required text input, `Option<String>` an
//! optional one (`None` when left empty). Every type with [`ModalField`]
//! works too: numbers, durations, a checkbox, pickers for users, roles, channels, files and
//! colors, and the variants of a `#[derive(rda::Choice)]` enum.

#[cfg(feature = "gateway")]
use std::future::IntoFuture;
use std::ops::Deref;
use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "gateway")]
use rda_base::rt::MaybeSend;
use rda_http::builders::Reply;
use rda_http::builders::component::{Select, SelectOption};
use rda_http::builders::modal::{
    Checkbox, CheckboxGroup, ChoiceOption, ColorPicker, FileUpload, Modal as Form, ModalInput,
    RadioGroup, TextInput,
};
use rda_model::channel::ChannelType;
use rda_model::color::Color;
use rda_model::guild::GuildRole;
use rda_model::id::{ChannelId, EmojiId, RoleId, UserId};
use rda_model::interaction::{ModalComponent, ModalSubmitData, Parsed, SelectValue};
use rda_model::message::Attachment;
use rda_model::timestamp::Timestamp;
use rda_model::user::User;
use rda_model::utils::args::{AnyEmoji, FromArg, InviteCode, MessageLink};

use super::IncomingInteraction;
use super::component::ComponentId;
use super::ctx::{Ctx, Entry};
use super::reply::{ReplyBuilder, ReplyKind};
use super::resolved::{
    CategoryChannel, ForumChannel, Member, ResolvedChannel, TextChannel, Thread, VoiceChannel,
};
use crate::error::{Error, Result};
#[cfg(feature = "gateway")]
use crate::sync::{Either, first};
use crate::texts::{self, Value};

/// A typed modal form; derive it with `#[derive(rda::Modal)]`.
pub trait Modal: Sized {
    /// The form, with the custom ID its submission is routed by (from a
    /// `#[rda::modal]` handler's generated `id(..)`).
    fn form(custom_id: ComponentId) -> Form;

    /// The form with each input filled in from `self` (empty values left
    /// empty), for editing something the user entered before. The default
    /// is the empty [`form`](Self::form); `#[derive(Modal)]` fills it in.
    fn prefilled(&self, custom_id: ComponentId) -> Form {
        let _ = self;
        Self::form(custom_id)
    }

    /// Reads a submission of this form.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when a required field is missing: the form
    /// sent and the struct no longer match.
    fn read(submission: &IncomingInteraction) -> Result<Self>;
}

/// A type a `#[derive(rda::Modal)]` field can have, besides `String` and
/// `Option<String>`: it knows which input to show and how to read it back.
///
/// | Type | Input |
/// |---|---|
/// | `bool` | a checkbox |
/// | integers and `f64` | a text box for a number |
/// | `Duration` | a text box for a time such as `1h30m` |
/// | [`Timestamp`] | a text box for a point in time, as `<t:..>` or RFC 3339 |
/// | [`AnyEmoji`] | a text box for an emoji |
/// | `EmojiId` | a text box for a server's own emoji, or its ID |
/// | [`InviteCode`] | a text box for an invite, as a code or a link |
/// | [`MessageLink`] | a text box for the link of a message |
/// | `UserId`, `RoleId`, `ChannelId` | a menu to pick one |
/// | `Vec<UserId>`, `Vec<RoleId>`, `Vec<ChannelId>` | a menu to pick up to 25, or none |
/// | [`Attachment`] | an upload of one file |
/// | `Vec<Attachment>` | an upload of up to 10 files, or none |
/// | [`Color`] | a color picker |
/// | a `#[derive(rda::Choice)]` enum of strings | radio buttons for 2 to 10 variants, else a menu |
/// | `Vec` of such an enum | checkboxes for up to 10 variants, else a menu; any number of them, or none |
/// | `Option` of any of these | the same input, which may be left empty |
///
/// Implement it for your own type to give it an input.
///
/// [`Attachment`]: rda_model::message::Attachment
/// [`Color`]: rda_model::color::Color
///
/// # Examples
///
/// ```
/// use rda::model::id::UserId;
/// use rda::model::message::Attachment;
///
/// #[derive(rda::Choice)]
/// enum Severity {
///     Low,
///     High,
/// }
///
/// #[derive(rda::Modal)]
/// #[modal(title = "Report")]
/// struct Report {
///     #[input(label = "Who is it about?")]
///     user: UserId,
///     #[input(label = "How bad is it?")]
///     severity: Severity,
///     #[input(label = "Screenshots", description = "Up to ten files")]
///     proof: Vec<Attachment>,
///     #[input(label = "Stay anonymous")]
///     anonymous: bool,
///     #[input(label = "What happened?", paragraph)]
///     details: Option<String>,
/// }
/// # let _ = Report::form;
/// # use rda::interaction::modal::Modal;
/// ```
#[diagnostic::on_unimplemented(
    message = "`{Self}` cannot be a modal field",
    label = "not a modal field type",
    note = "modal fields are `String`, `bool`, integers, `f64`, `Duration`, `Timestamp`, `Color`, \
            `UserId`, `RoleId`, `ChannelId`, `Attachment`, `AnyEmoji`, `EmojiId`, `InviteCode`, \
            `MessageLink`, a `#[derive(Choice)]` enum of strings, an `Option` of these, or a \
            `Vec` of IDs, attachments or such enums"
)]
pub trait ModalField: Sized {
    /// The input to show, which sends `custom_id`; filled in with
    /// `current` where there is a value (an upload cannot be filled in).
    fn input(custom_id: &str, current: Option<&Self>) -> ModalInput;

    /// Reads the input `custom_id` from a submission: `None` when the user
    /// left it empty or the submission does not have it. `label` is the
    /// label the input has in the form; name it in an error about what the
    /// user entered.
    ///
    /// # Errors
    ///
    /// A user [`Error`] when the user entered something the type does not
    /// take, and an internal one when what was submitted cannot be read.
    fn read(submission: &ModalSubmitData, custom_id: &str, label: &str) -> Result<Option<Self>>;
}

impl<T: ModalField> ModalField for Option<T> {
    fn input(custom_id: &str, current: Option<&Self>) -> ModalInput {
        match T::input(custom_id, current.and_then(Option::as_ref)) {
            ModalInput::TextInput(input) => input.optional().into(),
            ModalInput::Select(input) => input.optional().into(),
            ModalInput::FileUpload(input) => input.optional().into(),
            ModalInput::RadioGroup(input) => input.optional().into(),
            ModalInput::CheckboxGroup(input) => input.optional().into(),
            ModalInput::ColorPicker(input) => input.optional().into(),
            // A checkbox always has an answer.
            input => input,
        }
    }

    fn read(submission: &ModalSubmitData, custom_id: &str, label: &str) -> Result<Option<Self>> {
        T::read(submission, custom_id, label).map(Some)
    }
}

/// Reads the text of `custom_id` as a `T`; `None` when it was left empty.
fn parsed<T: FromArg>(
    submission: &ModalSubmitData,
    custom_id: &str,
    wrong: impl FnOnce(&str) -> Error,
) -> Result<Option<T>> {
    let text = submission
        .component(custom_id)
        .and_then(ModalComponent::text);
    match text.map(str::trim) {
        None | Some("") => Ok(None),
        Some(text) => T::from_arg(text).map(Some).map_err(|_| wrong(text)),
    }
}

/// The user error for `input` in the field `label`, which is not a `T`.
fn not_a<T: FromArg>(label: &str, input: &str) -> Error {
    let input = input.replace('`', "'");
    Error::user_text_with(
        texts::FIELD_INVALID,
        &format!("{label}: `{input}` is not {}.", T::EXPECTED),
        vec![
            ("field", Value::Text(label.to_owned())),
            ("input", Value::Text(input)),
            ("expected", Value::Text(T::EXPECTED.to_owned())),
        ],
    )
}

macro_rules! number_fields {
    ($($number:ty),*) => {$(
        /// A text box; the user error for anything else than such a number
        /// names the field.
        impl ModalField for $number {
            fn input(custom_id: &str, current: Option<&Self>) -> ModalInput {
                // The longest of them, and room for a mistake to be named.
                let input = TextInput::short(custom_id.to_owned()).max_length(40);
                match current {
                    Some(number) => input.value(number.to_string()).into(),
                    None => input.into(),
                }
            }

            fn read(
                submission: &ModalSubmitData,
                custom_id: &str,
                label: &str,
            ) -> Result<Option<Self>> {
                parsed(submission, custom_id, |input| not_a::<Self>(label, input))
            }
        }

        impl Bounded for $number {
            type Bound = Self;

            fn bound(&self) -> Option<&Self> {
                Some(self)
            }

            fn show(bound: &Self) -> String {
                bound.to_string()
            }
        }
    )*};
}

number_fields!(i8, i16, i32, i64, u8, u16, u32, u64, f64);

/// A text box for a time such as `10m`, `2h` or `1h30m`, as in a command's
/// option; the user error for anything else names the field.
impl ModalField for Duration {
    fn input(custom_id: &str, current: Option<&Self>) -> ModalInput {
        let input = TextInput::short(custom_id.to_owned())
            .placeholder("1h30m")
            .max_length(100);
        match current {
            Some(duration) => input.value(rda_model::format::duration(*duration)).into(),
            None => input.into(),
        }
    }

    fn read(submission: &ModalSubmitData, custom_id: &str, label: &str) -> Result<Option<Self>> {
        parsed(submission, custom_id, |_| {
            Error::user_text_with(
                texts::INVALID_DURATION,
                &format!("`{label}` is not a duration such as `10m`, `2h` or `1h30m`."),
                vec![("option", Value::Text(label.to_owned()))],
            )
        })
    }
}

/// A text box for an emoji: a Unicode emoji, or a custom one as `<:name:id>`.
/// The user error for anything else names the field.
impl ModalField for AnyEmoji {
    fn input(custom_id: &str, current: Option<&Self>) -> ModalInput {
        let input = TextInput::short(custom_id.to_owned()).max_length(100);
        match current {
            Some(emoji) => input.value(emoji.to_string()).into(),
            None => input.into(),
        }
    }

    fn read(submission: &ModalSubmitData, custom_id: &str, label: &str) -> Result<Option<Self>> {
        parsed(submission, custom_id, |_| {
            Error::user_text_with(
                texts::INVALID_EMOJI,
                &format!("`{label}` is not an emoji."),
                vec![("option", Value::Text(label.to_owned()))],
            )
        })
    }
}

/// A text box whose text is read with `FromArg`, as a command's option of the
/// same type; the user error for anything else names the field.
macro_rules! text_fields {
    ($($(#[$doc:meta])* $type:ty {
        placeholder: $placeholder:expr,
        error: $key:expr, $words:literal $(,)?
    })*) => {$(
        $(#[$doc])*
        impl ModalField for $type {
            fn input(custom_id: &str, current: Option<&Self>) -> ModalInput {
                let input = TextInput::short(custom_id.to_owned())
                    .placeholder($placeholder)
                    .max_length(200);
                match current {
                    Some(value) => input.value(value.to_string()).into(),
                    None => input.into(),
                }
            }

            fn read(
                submission: &ModalSubmitData,
                custom_id: &str,
                label: &str,
            ) -> Result<Option<Self>> {
                parsed(submission, custom_id, |_| {
                    Error::user_text_with(
                        $key,
                        &format!("`{label}` {}", $words),
                        vec![("option", Value::Text(label.to_owned()))],
                    )
                })
            }
        }
    )*};
}

text_fields! {
    /// A text box for a point in time: `<t:1766700000>`, or a time in RFC
    /// 3339 with its offset, such as `2027-01-31T18:00:00Z`. For "in two
    /// hours", take a `Duration`.
    Timestamp {
        placeholder: "2027-01-31T18:00:00Z",
        error: texts::INVALID_TIME, "is not a time such as `<t:1766700000>`.",
    }
    /// A text box for a custom emoji (`<:name:id>`) or its ID. A Unicode
    /// emoji has none: to take both, use [`AnyEmoji`].
    EmojiId {
        placeholder: "<:name:id>",
        error: texts::INVALID_CUSTOM_EMOJI, "is not a server's own emoji.",
    }
    /// A text box for an invite: its code or its link. It says nothing about
    /// whether the invite works.
    InviteCode {
        placeholder: "https://discord.gg/abc",
        error: texts::INVALID_INVITE, "is not an invite such as `https://discord.gg/abc`.",
    }
    /// A text box for the link of a message, as "Copy Message Link" gives
    /// it.
    MessageLink {
        placeholder: "https://discord.com/channels/123/456/789",
        error: texts::OPTION_NOT_A_MESSAGE,
        "is not a message link such as `https://discord.com/channels/123/456/789`.",
    }
}

/// An enum of string choices, which `#[derive(Choice)]` makes. For
/// `Vec<T>` as a form field; not a public API.
#[doc(hidden)]
pub trait StringChoice: Sized {
    /// The name and value of each choice.
    const OPTIONS: &'static [(&'static str, &'static str)];

    /// The value of this choice.
    fn value(&self) -> &'static str;

    /// The choice with `value`.
    fn from_value(value: &str) -> Option<Self>;
}

/// Checkboxes for the choices of a `#[derive(Choice)]` enum of up to 10
/// variants, else a menu to pick several from; an empty list when the user
/// picks none.
impl<T: StringChoice> ModalField for Vec<T> {
    fn input(custom_id: &str, current: Option<&Self>) -> ModalInput {
        let picked = |value: &str| {
            current
                .into_iter()
                .flatten()
                .any(|choice| choice.value() == value)
        };
        if T::OPTIONS.len() <= 10 {
            let options = T::OPTIONS
                .iter()
                .map(|(name, value)| ChoiceOption::new(*name, *value).selected_if(picked(value)));
            return CheckboxGroup::new(custom_id.to_owned(), options)
                .min(0)
                .optional()
                .into();
        }
        let options = T::OPTIONS
            .iter()
            .map(|(name, value)| SelectOption::new(*name, *value).selected_if(picked(value)));
        Select::string(custom_id.to_owned())
            .options(options)
            .min(0)
            .max(u8::try_from(T::OPTIONS.len()).unwrap_or(25))
            .optional()
            .into()
    }

    fn read(submission: &ModalSubmitData, custom_id: &str, _: &str) -> Result<Option<Self>> {
        let values = submission
            .component(custom_id)
            .map(ModalComponent::values)
            .unwrap_or_default();
        // A form opened by an earlier version of the bot may have a choice
        // that is gone since.
        let choices = values.iter().filter_map(|value| T::from_value(value));
        Ok(Some(choices.collect()))
    }
}

/// A modal field that `min` and `max` can limit. For the generated code of
/// `#[derive(Modal)]`; not a public API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "`{Self}` has no `min` and `max`",
    label = "neither a number nor a duration"
)]
pub trait Bounded {
    /// The type of the limits.
    type Bound: PartialOrd;

    /// The value to compare, if the field was filled in.
    fn bound(&self) -> Option<&Self::Bound>;

    /// The limit, for the user.
    fn show(bound: &Self::Bound) -> String;
}

impl Bounded for Duration {
    type Bound = Self;

    fn bound(&self) -> Option<&Self> {
        Some(self)
    }

    fn show(bound: &Self) -> String {
        rda_model::format::duration(*bound)
    }
}

impl<T: Bounded> Bounded for Option<T> {
    type Bound = T::Bound;

    fn bound(&self) -> Option<&T::Bound> {
        self.as_ref()?.bound()
    }

    fn show(bound: &T::Bound) -> String {
        T::show(bound)
    }
}

/// `value` of the field `label`, or a user error when it is out of bounds.
///
/// # Errors
///
/// A user [`Error`] that names the limit.
pub(crate) fn within<T: Bounded>(
    value: T,
    label: &str,
    min: Option<T::Bound>,
    max: Option<T::Bound>,
) -> Result<T> {
    let error = |key, bound, limit: String, words: &str| {
        Error::user_text_with(
            key,
            &format!("`{label}` must be {words} {limit}."),
            vec![
                ("option", Value::Text(label.to_owned())),
                (bound, Value::Text(limit)),
            ],
        )
    };
    let Some(entered) = value.bound() else {
        return Ok(value);
    };
    if let Some(min) = min.filter(|min| entered < min) {
        return Err(error(
            texts::VALUE_TOO_SMALL,
            "min",
            T::show(&min),
            "at least",
        ));
    }
    if let Some(max) = max.filter(|max| entered > max) {
        return Err(error(
            texts::VALUE_TOO_LARGE,
            "max",
            T::show(&max),
            "at most",
        ));
    }
    Ok(value)
}

/// `input` with the grey text it shows while it is empty; inputs without a
/// text have none.
pub(crate) fn with_placeholder(input: ModalInput, text: &'static str) -> ModalInput {
    match input {
        ModalInput::TextInput(input) => input.placeholder(text).into(),
        ModalInput::Select(input) => input.placeholder(text).into(),
        input => input,
    }
}

/// `input` offering only channels of `types`. For the generated code of
/// `#[derive(Modal)]`, which allows it for channel fields only.
pub(crate) fn with_channel_types(input: ModalInput, types: &[ChannelType]) -> ModalInput {
    match input {
        ModalInput::Select(input) => input.channel_types(types.iter().copied()).into(),
        input => input,
    }
}

/// `input` offering only files of `types`. For the generated code of
/// `#[derive(Modal)]`, which allows it for file fields only.
pub(crate) fn with_file_types(input: ModalInput, types: &[&'static str]) -> ModalInput {
    match input {
        ModalInput::FileUpload(input) => input.file_types(types.iter().copied()).into(),
        input => input,
    }
}

/// `input`, which takes several values, with bounds for how many. With a
/// least number of one or more the field must be filled in. For the generated
/// code of `#[derive(Modal)]`, which allows it for `Vec` fields only.
pub(crate) fn with_count(input: ModalInput, min: Option<u8>, max: Option<u8>) -> ModalInput {
    macro_rules! counted {
        ($input:expr) => {{
            let mut input = $input;
            if let Some(min) = min {
                input = input.min(min).optional_if(min == 0);
            }
            if let Some(max) = max {
                input = input.max(max);
            }
            input.into()
        }};
    }
    match input {
        ModalInput::Select(input) => counted!(input),
        ModalInput::FileUpload(input) => counted!(input),
        ModalInput::CheckboxGroup(input) => counted!(input),
        input => input,
    }
}

impl ModalField for bool {
    fn input(custom_id: &str, current: Option<&Self>) -> ModalInput {
        Checkbox::new(custom_id.to_owned())
            .checked_if(current.copied().unwrap_or_default())
            .into()
    }

    fn read(submission: &ModalSubmitData, custom_id: &str, _: &str) -> Result<Option<Self>> {
        Ok(match submission.component(custom_id) {
            Some(ModalComponent::Checkbox { value, .. }) => Some(*value),
            _ => None,
        })
    }
}

impl ModalField for Color {
    fn input(custom_id: &str, current: Option<&Self>) -> ModalInput {
        let picker = ColorPicker::new(custom_id.to_owned());
        match current {
            Some(color) => picker.initial(*color).into(),
            None => picker.into(),
        }
    }

    fn read(submission: &ModalSubmitData, custom_id: &str, _: &str) -> Result<Option<Self>> {
        Ok(match submission.component(custom_id) {
            Some(ModalComponent::ColorPicker { value, .. }) => *value,
            _ => None,
        })
    }
}

impl ModalField for Attachment {
    fn input(custom_id: &str, _current: Option<&Self>) -> ModalInput {
        FileUpload::new(custom_id.to_owned()).into()
    }

    fn read(submission: &ModalSubmitData, custom_id: &str, _: &str) -> Result<Option<Self>> {
        Ok(uploaded(submission, custom_id)?.into_iter().next())
    }
}

impl ModalField for Vec<Attachment> {
    fn input(custom_id: &str, _current: Option<&Self>) -> ModalInput {
        FileUpload::new(custom_id.to_owned())
            .min(0)
            .max(10)
            .optional()
            .into()
    }

    fn read(submission: &ModalSubmitData, custom_id: &str, _: &str) -> Result<Option<Self>> {
        uploaded(submission, custom_id).map(Some)
    }
}

/// The select menu fields: one ID, or any number of them.
macro_rules! id_fields {
    ($($id:ty => $menu:ident),* $(,)?) => {$(
        impl ModalField for $id {
            fn input(custom_id: &str, current: Option<&Self>) -> ModalInput {
                Select::$menu(custom_id.to_owned())
                    .default_values(current.copied())
                    .into()
            }

            fn read(submission: &ModalSubmitData, custom_id: &str, label: &str) -> Result<Option<Self>> {
                Ok(Vec::<$id>::read(submission, custom_id, label)?
                    .and_then(|picked| picked.into_iter().next()))
            }
        }

        impl ModalField for Vec<$id> {
            fn input(custom_id: &str, current: Option<&Self>) -> ModalInput {
                Select::$menu(custom_id.to_owned())
                    .min(0)
                    .max(25)
                    .optional()
                    .default_values(current.into_iter().flatten().copied())
                    .into()
            }

            fn read(submission: &ModalSubmitData, custom_id: &str, _: &str) -> Result<Option<Self>> {
                let values = submission
                    .component(custom_id)
                    .map(ModalComponent::values)
                    .unwrap_or_default();
                values
                    .iter()
                    .map(|value| {
                        value.parse().map_err(|_| {
                            Error::internal(format!(
                                "`{value}`, submitted for `{custom_id}`, is not an ID"
                            ))
                        })
                    })
                    .collect::<Result<_>>()
                    .map(Some)
            }
        }
    )*};
}

id_fields! {
    UserId => users,
    RoleId => roles,
    ChannelId => channels,
}

/// The object fields: what the user picked, which Discord sends along with
/// its ID. The menu starts with the object of an earlier value.
macro_rules! object_fields {
    ($($object:ty => $menu:ident, $id:expr $(, $types:expr)?);* $(;)?) => {$(
        impl ModalField for $object {
            fn input(custom_id: &str, current: Option<&Self>) -> ModalInput {
                Select::$menu(custom_id.to_owned())
                    $(.channel_types($types.iter().copied()))?
                    .default_values(current.map($id))
                    .into()
            }

            fn read(submission: &ModalSubmitData, custom_id: &str, _: &str) -> Result<Option<Self>> {
                Ok(picked(submission, custom_id)?.into_iter().next())
            }
        }

        impl ModalField for Vec<$object> {
            fn input(custom_id: &str, current: Option<&Self>) -> ModalInput {
                Select::$menu(custom_id.to_owned())
                    $(.channel_types($types.iter().copied()))?
                    .min(0)
                    .max(25)
                    .optional()
                    .default_values(current.into_iter().flatten().map($id))
                    .into()
            }

            fn read(submission: &ModalSubmitData, custom_id: &str, _: &str) -> Result<Option<Self>> {
                picked(submission, custom_id).map(Some)
            }
        }
    )*};
}

object_fields! {
    User => users, |user| user.id;
    Member => users, |member| member.user.id;
    GuildRole => roles, |role| role.id;
    ResolvedChannel => channels, |channel| channel.id;
    TextChannel => channels, |channel| channel.id, TextChannel::TYPES;
    VoiceChannel => channels, |channel| channel.id, VoiceChannel::TYPES;
    Thread => channels, |channel| channel.id, Thread::TYPES;
    ForumChannel => channels, |channel| channel.id, ForumChannel::TYPES;
    CategoryChannel => channels, |channel| channel.id, CategoryChannel::TYPES;
}

/// The objects picked in the menu `custom_id`.
fn picked<T: SelectValue>(submission: &ModalSubmitData, custom_id: &str) -> Result<Vec<T>> {
    let values = submission
        .component(custom_id)
        .map(ModalComponent::values)
        .unwrap_or_default();
    let resolved = &submission.resolved;
    values
        .iter()
        .map(|value| super::component::chosen(value, resolved))
        .collect()
}

/// The input of a `#[derive(Choice)]` enum: radio buttons where they fit,
/// else a menu. `options` are the names and values of the variants.
// discord: developers/components/reference.mdx, "Radio Group Structure": 2
// to 10 options.
pub(crate) fn choice_input(
    custom_id: &str,
    options: &[(&'static str, &'static str)],
    current: Option<&str>,
) -> ModalInput {
    if (2..=10).contains(&options.len()) {
        let options = options.iter().map(|(name, value)| {
            ChoiceOption::new(*name, *value).selected_if(current == Some(*value))
        });
        return RadioGroup::new(custom_id.to_owned(), options).into();
    }
    let options = options
        .iter()
        .map(|(name, value)| SelectOption::new(*name, *value).selected_if(current == Some(*value)));
    Select::string(custom_id.to_owned()).options(options).into()
}

/// The value picked in an input made by [`choice_input`].
pub(crate) fn chosen<'a>(submission: &'a ModalSubmitData, custom_id: &str) -> Option<&'a str> {
    let input = submission.component(custom_id)?;
    input
        .text()
        .or_else(|| input.values().first().map(String::as_str))
}

/// Reads a derived form's field.
///
/// # Errors
///
/// The field's own error, or an internal [`Error`] when a required field is
/// missing.
pub(crate) fn field<T: ModalField>(submission: &IncomingInteraction, custom_id: &str) -> Result<T> {
    labelled_field(submission, custom_id, custom_id)
}

/// [`field`], with the input's label for errors about what was entered.
///
/// # Errors
///
/// As for [`field`], and a user error when the form the user filled in was
/// opened before the input was added to it.
pub(crate) fn labelled_field<T: ModalField>(
    submission: &IncomingInteraction,
    custom_id: &str,
    label: &str,
) -> Result<T> {
    let Some(data) = submission.data().as_modal_submit() else {
        return Err(missing(custom_id));
    };
    let value = T::read(data, custom_id, label)?;
    if value.is_some() && data.component(custom_id).is_none() {
        not_in_form(custom_id, &T::input(custom_id, None))?;
    }
    value.ok_or_else(|| missing(custom_id))
}

fn warn_not_in_form(custom_id: &str) {
    tracing::warn!(
        field = custom_id,
        "a submitted form does not have this input; was it opened before the input was added?"
    );
}

/// Reports an optional input that the submitted form does not have: the user
/// opened it before the input was added. Reading it as "no answer" could
/// clear a setting the user never saw.
///
/// # Errors
///
/// A user error for the kinds of inputs that Discord always sends, also
/// without an answer. For the others its documentation does not say so, and
/// they only get a warning in the log.
// discord: developers/components/reference.mdx, "Radio Group Interaction
// Response Structure" (`value` is `null` without a choice), "Checkbox Group
// Interaction Response Structure" (`values` is empty), "Checkbox Interaction
// Response Structure" (`value` is `false`).
fn not_in_form(custom_id: &str, input: &ModalInput) -> Result<()> {
    warn_not_in_form(custom_id);
    if matches!(
        input,
        ModalInput::RadioGroup(_) | ModalInput::CheckboxGroup(_) | ModalInput::Checkbox(_)
    ) {
        return Err(Error::user_text(
            texts::FORM_OUTDATED,
            "This form is out of date. Please open it again.",
        ));
    }
    Ok(())
}

/// The error for a required field the submission does not have.
fn missing(custom_id: &str) -> Error {
    Error::internal(format!(
        "the modal submission has no field `{custom_id}`; does the form still match?"
    ))
}

/// The files uploaded with the input `custom_id`, in the user's order.
fn uploaded(submission: &ModalSubmitData, custom_id: &str) -> Result<Vec<Attachment>> {
    let Some(ModalComponent::FileUpload { values, .. }) = submission.component(custom_id) else {
        return Ok(Vec::new());
    };
    values
        .iter()
        .map(|id| {
            let entry = submission.resolved.attachments.get(id);
            match entry {
                Some(Parsed::Value(file)) => Ok(file.clone()),
                Some(Parsed::Unparsed(_)) => Err(Error::internal(format!(
                    "the uploaded file {id} of `{custom_id}` could not be read"
                ))),
                None => Err(Error::internal(format!(
                    "the uploaded file {id} of `{custom_id}` is missing from the resolved data"
                ))),
            }
        })
        .collect()
}

/// The submitted input with `custom_id`, if the submission has it: in a
/// label or, in the older layout, in an action row.
fn submitted<'a>(
    submission: &'a IncomingInteraction,
    custom_id: &str,
) -> Option<&'a ModalComponent> {
    submission.data().as_modal_submit()?.component(custom_id)
}

/// The text submitted for the input `custom_id` (a text input's text, a
/// radio group's choice), if the submission has it.
pub(crate) fn submitted_text<'a>(
    submission: &'a IncomingInteraction,
    custom_id: &str,
) -> Option<&'a str> {
    submitted(submission, custom_id)?.text()
}

/// The `values` submitted for `custom_id` (selects and checkbox groups);
/// empty when missing.
fn submitted_values<'a>(submission: &'a IncomingInteraction, custom_id: &str) -> Vec<&'a str> {
    submitted(submission, custom_id)
        .map(|input| input.values().iter().map(String::as_str).collect())
        .unwrap_or_default()
}

/// Reads a required text field.
///
/// # Errors
///
/// An internal [`Error`] when the submission does not have it.
pub(crate) fn required_text(submission: &IncomingInteraction, custom_id: &str) -> Result<String> {
    submitted_text(submission, custom_id)
        .map(str::to_owned)
        .ok_or_else(|| missing(custom_id))
}

/// Reads an optional text field: `None` when missing or left empty.
pub(crate) fn optional_text(submission: &IncomingInteraction, custom_id: &str) -> Option<String> {
    if submitted(submission, custom_id).is_none() {
        warn_not_in_form(custom_id);
    }
    submitted_text(submission, custom_id)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The context of a modal submission: a [`Ctx`] (it derefs to one) plus
/// the form.
#[derive(Clone, Debug)]
pub struct ModalCtx {
    ctx: Ctx,
    /// The submission; the same interaction `ctx` answers.
    interaction: Arc<IncomingInteraction>,
}

impl ModalCtx {
    /// The context of the submission `ctx` answers.
    ///
    /// # Errors
    ///
    /// [`Error::needs_interaction`] when `ctx` answers a prefix command.
    pub(crate) fn new(ctx: Ctx) -> Result<Self> {
        let interaction = ctx
            .shared_interaction()
            .cloned()
            .ok_or_else(Error::needs_interaction)?;
        Ok(Self { ctx, interaction })
    }

    /// The submission itself: the raw interaction, for anything the other
    /// methods do not cover.
    pub fn interaction(&self) -> &IncomingInteraction {
        &self.interaction
    }

    /// The typed submission: the custom ID, every submitted component
    /// (rows, labels and inputs) and the resolved objects. `None` only
    /// when Discord sent data RDA could not read at all.
    pub fn data(&self) -> Option<&ModalSubmitData> {
        self.interaction.data().as_modal_submit()
    }

    /// The modal's custom ID.
    pub fn custom_id(&self) -> &str {
        self.interaction
            .core
            .custom_id
            .as_deref()
            .unwrap_or_default()
    }

    /// The submission read as form `M`. Prefer an `M` parameter.
    ///
    /// # Errors
    ///
    /// As for [`Modal::read`].
    pub fn form<M: Modal>(&self) -> Result<M> {
        M::read(&self.interaction)
    }

    /// The text typed into the text input `custom_id`: `None` when the
    /// form has no such input or it was left empty.
    pub fn text(&self, custom_id: &str) -> Option<&str> {
        submitted_text(&self.interaction, custom_id).filter(|text| !text.is_empty())
    }

    /// The values chosen in the select menu or checkbox group `custom_id`
    /// (option values, or the IDs of users, roles and channels); empty
    /// when nothing was chosen or the form has no such input.
    pub fn values(&self, custom_id: &str) -> Vec<&str> {
        submitted_values(&self.interaction, custom_id)
    }

    /// The option chosen in the radio group `custom_id`: `None` when none
    /// was chosen or the form has no such group.
    pub fn choice(&self, custom_id: &str) -> Option<&str> {
        submitted_text(&self.interaction, custom_id)
    }

    /// Whether the checkbox `custom_id` was checked (`false` when the form
    /// has no such checkbox).
    pub fn checked(&self, custom_id: &str) -> bool {
        matches!(
            submitted(&self.interaction, custom_id),
            Some(ModalComponent::Checkbox { value: true, .. })
        )
    }

    /// The color chosen in the color picker `custom_id`: `None` when none
    /// was chosen or the form has no such picker.
    pub fn color(&self, custom_id: &str) -> Option<rda_model::color::Color> {
        match submitted(&self.interaction, custom_id)? {
            ModalComponent::ColorPicker { value, .. } => *value,
            _ => None,
        }
    }

    /// The files uploaded with the file upload `custom_id`, in the order
    /// the user chose them; empty when none were uploaded.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when a submitted file is missing from the
    /// interaction's resolved data or cannot be read.
    pub fn files(&self, custom_id: &str) -> Result<Vec<rda_model::message::Attachment>> {
        self.data()
            .map_or_else(|| Ok(Vec::new()), |data| uploaded(data, custom_id))
    }

    /// The message of the component that opened the modal, as it was when the user clicked: its
    /// text, embeds and components. Discord sends it with the interaction, so
    /// this makes no request and works for ephemeral messages too.
    ///
    /// `None` for a modal a command opened, and when RDA could not read what
    /// Discord sent.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// #[derive(rda::Modal)]
    /// #[modal(title = "Why not?")]
    /// struct Reason {
    ///     #[input(label = "Reason")]
    ///     reason: String,
    /// }
    ///
    /// /// Takes the reason for turning a request down
    /// #[modal("request:deny")]
    /// async fn deny(ctx: ModalCtx, form: Reason) -> Result {
    ///     let request = ctx.message().map(|message| message.content.to_string());
    ///     ctx.reply(format!("{}: {}", request.unwrap_or_default(), form.reason))
    ///         .await?;
    ///     Ok(())
    /// }
    /// ```
    pub fn message(&self) -> Option<&rda_model::message::Message> {
        self.interaction.message()
    }

    /// Edits the message of the component that opened the modal, as the
    /// answer to the submission. Only for modals opened from a component.
    ///
    /// Chain more options on the returned [`ReplyBuilder`] and `.await` it
    /// to send; the result is a [`ReplyHandle`](super::ReplyHandle) to the
    /// changed message.
    ///
    /// # Errors
    ///
    /// At the `.await`: as for [`Responder::update`](super::Responder::update).
    pub fn update(&self, reply: impl Into<Reply>) -> ReplyBuilder<'_> {
        ReplyBuilder::ctx(&self.ctx, ReplyKind::Update, reply.into())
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
    pub fn state<T: rda_base::rt::MaybeSend + rda_base::rt::MaybeSync + 'static>(
        &self,
    ) -> Result<super::ctx::State<T>> {
        self.ctx.state()
    }

    /// The plain context.
    pub fn into_ctx(self) -> Ctx {
        self.ctx
    }
}

#[cfg(feature = "gateway")]
/// The default time [`Ctx::modal`] waits for the submission.
pub const DEFAULT_MODAL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The longest a modal can be waited for: an interaction token lasts 15
/// minutes.
// discord: developers/interactions/receiving-and-responding.mdx,
// "Interaction tokens are valid for 15 minutes".
#[cfg(feature = "gateway")]
const MAX_MODAL_TIMEOUT: Duration = Duration::from_secs(15 * 60);

#[cfg(feature = "gateway")]
impl Ctx {
    /// Opens the modal `M` and waits for the user to send it: `.await`
    /// gives the filled-in form and a [`ModalCtx`] to answer the
    /// submission with. Waits ten minutes by default; set another time
    /// with [`timeout`](ModalRequest::timeout).
    ///
    /// Answer the submission, with the `ModalCtx`: the user sent the form
    /// and waits there. Its answers are ephemeral by default when the
    /// command's are. When the handler fails before that, the error is the
    /// answer.
    ///
    /// The modal must be the first answer (Discord's rule): open it before
    /// anything else, within 3 seconds. Use [`show_modal`](Ctx::show_modal)
    /// with a `#[modal]` handler instead when the submission should be
    /// handled even after a restart.
    ///
    /// ```ignore
    /// let (form, ctx) = ctx.modal::<Feedback>().timeout(mins(5)).await?;
    /// ctx.reply(format!("Thanks for “{}”", form.subject)).await?;
    /// ```
    pub fn modal<M: Modal>(&self) -> ModalRequest<'_, M> {
        ModalRequest {
            ctx: self,
            timeout: DEFAULT_MODAL_TIMEOUT,
            prefill: None,
        }
    }
}

/// A modal to open and wait for: see [`Ctx::modal`].
#[cfg(feature = "gateway")]
#[must_use = "a modal request does nothing until it is awaited"]
pub struct ModalRequest<'a, M> {
    ctx: &'a Ctx,
    timeout: Duration,
    prefill: Option<M>,
}

#[cfg(feature = "gateway")]
impl<M> ModalRequest<'_, M> {
    /// How long to wait for the submission, at most 15 minutes, and not past
    /// the handler's own time limit (14 minutes).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout.min(MAX_MODAL_TIMEOUT);
        self
    }

    /// Opens the form filled in with `values` (see [`Modal::prefilled`]).
    pub fn prefill(mut self, values: M) -> Self {
        self.prefill = Some(values);
        self
    }
}

#[cfg(feature = "gateway")]
impl<'a, M: Modal + MaybeSend + 'a> IntoFuture for ModalRequest<'a, M> {
    type Output = Result<(M, ModalCtx)>;
    type IntoFuture = rda_base::rt::BoxFuture<'a, Self::Output>;

    /// # Errors
    ///
    /// [`ErrorKind::WaitTimedOut`](crate::error::ErrorKind::WaitTimedOut) when the
    /// user does not send the modal in time (nothing is shown to them), or
    /// when they closed the form, once that shows: in an action of a View by
    /// their next click on the View, and in a command whose `concurrency`
    /// limit is full by their next use of it;
    /// [`ErrorKind::ModalTooLate`](crate::error::ErrorKind::ModalTooLate)
    /// when the interaction was already answered;
    /// [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction)
    /// for a prefix command, which cannot open a modal; an internal error
    /// outside a gateway client, which alone can receive the submission.
    ///
    /// The error of [`Modal::read`] when the submission does not match
    /// `M`: a user error for a value the user can correct (text in a number
    /// field, a number over its `max`), an internal one when the form sent
    /// and the struct differ. The submission has been answered then, since
    /// no handler receives it: with the user error's message, or with the
    /// short failure note a failed handler gets. The returned error is for
    /// logging and the error handlers; returning it from the handler shows
    /// the user nothing more.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let interaction = self
                .ctx
                .interaction()
                .ok_or_else(Error::needs_interaction)?;
            let waiters = interaction.waiters.as_ref().ok_or_else(|| {
                Error::internal(
                    "awaiting a modal needs the gateway client's collectors; use \
                     `show_modal` with a `#[modal]` handler instead",
                )
            })?;
            // Unique per interaction, and outside any template's prefix
            // ("rda:" is reserved for the library).
            let custom_id = format!("rda:modal:{}", interaction.core.id);
            // Registered before the modal opens, so a fast submission is
            // not missed.
            let mut subscription = super::collect::modal_subscription(
                waiters,
                &custom_id,
                self.ctx.user_id(),
                self.timeout,
            )?;
            let id = ComponentId::new(custom_id);
            let form = match &self.prefill {
                Some(values) => values.prefilled(id),
                None => M::form(id),
            };
            self.ctx.show_modal(form).await?;
            // Discord does not tell when the user closes the form. In an
            // action of a View their next click on the View does, and with
            // a concurrency limit their next use of the command.
            let now = waiters.clock().mono();
            let user = self.ctx.user_id();
            let used = self.ctx.this_use().form.open(user, now);
            let view = interaction
                .view_click
                .as_ref()
                .map(|click| click.form.open(user, now));
            let closed = async {
                match &view {
                    Some(view) => {
                        first(view.given_up(), used.given_up()).await;
                    }
                    None => used.given_up().await,
                }
            };
            let answer = crate::waiting::waiting(first(subscription.next(), closed));
            let submitted = match answer.await {
                Either::Left(submitted) => submitted,
                Either::Right(()) => {
                    return Err(Error::timed_out(
                        "the user closed the modal and did something else",
                    ));
                }
            };
            drop((used, view));
            let mut submitted = submitted
                .ok_or_else(|| Error::timed_out("the user did not send the modal in time"))?;
            super::one_use::Taker::of(self.ctx).hand_over(&mut submitted);
            let form = match M::read(&submitted) {
                Ok(form) => form,
                Err(error) => {
                    // Nobody else answers a submission a wait took: tell
                    // the user instead of leaving them on "thinking…".
                    let translator =
                        crate::texts::Translator::new(&submitted.states, &submitted.payload);
                    if error.user_message().is_none() {
                        submitted.responder.answer_failure(&translator).await;
                        return Err(error);
                    }
                    // A value the user can correct: say which, here, where
                    // they sent it.
                    super::router::present(&submitted.responder, &error, &translator).await;
                    return Err(error.shown());
                }
            };
            let ctx = ModalCtx::new(Ctx::new(submitted)?)?;
            Ok((form, ctx))
        })
    }
}

impl Deref for ModalCtx {
    type Target = Ctx;

    fn deref(&self) -> &Ctx {
        &self.ctx
    }
}

impl Entry for ModalCtx {}

impl super::ctx::sealed::EntryImpl for ModalCtx {
    fn from_ctx(ctx: Ctx) -> Result<Self> {
        Self::new(ctx)
    }
}

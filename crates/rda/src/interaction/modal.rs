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
//! optional one (`None` when left empty).

use std::ops::Deref;

use rda_http::builders::Reply;
use rda_http::builders::modal::Modal as Form;
use rda_model::message::Message;
use rda_model::raw::RawValue;

use super::Interaction;
use super::component::ComponentId;
use super::ctx::{Ctx, Entry};
use crate::error::{Error, Result};

/// A typed modal form; derive it with `#[derive(rda::Modal)]`.
pub trait Modal: Sized {
    /// The form, with the custom ID its submission is routed by (from a
    /// `#[rda::modal]` handler's generated `id(..)`).
    fn form(custom_id: ComponentId) -> Form;

    /// Reads a submission of this form.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when a required field is missing: the form
    /// sent and the struct no longer match.
    fn read(submission: &Interaction) -> Result<Self>;
}

// discord: developers/interactions/receiving-and-responding.mdx, "Modal
// Submit Data Structure", and components/reference.mdx, "Label Interaction
// Response Structure": each top-level component is a Label (18) holding
// one `component`, or an Action Row (1) holding `components` (the older
// layout); a Text Input (4) answers with its `custom_id` and `value`.
/// The text submitted for the input `custom_id`, if the submission has it.
#[doc(hidden)]
pub fn submitted_text<'a>(submission: &'a Interaction, custom_id: &str) -> Option<&'a str> {
    let components = match submission.payload.get("data")?.get("components")? {
        RawValue::Array(components) => components,
        _ => return None,
    };
    let children = components.iter().flat_map(|top| {
        let nested = match top.get("components") {
            Some(RawValue::Array(children)) => children.iter().collect(),
            _ => Vec::new(),
        };
        top.get("component").into_iter().chain(nested)
    });
    children
        .filter(|child| child.get("custom_id").and_then(RawValue::as_str) == Some(custom_id))
        .find_map(|child| child.get("value").and_then(RawValue::as_str))
}

/// Reads a required text field.
///
/// # Errors
///
/// An internal [`Error`] when the submission does not have it.
#[doc(hidden)]
pub fn required_text(submission: &Interaction, custom_id: &str) -> Result<String> {
    submitted_text(submission, custom_id)
        .map(str::to_owned)
        .ok_or_else(|| {
            Error::internal(format!(
                "the modal submission has no field `{custom_id}`; does the form still match?"
            ))
        })
}

/// Reads an optional text field: `None` when missing or left empty.
#[doc(hidden)]
pub fn optional_text(submission: &Interaction, custom_id: &str) -> Option<String> {
    submitted_text(submission, custom_id)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// The context of a modal submission: a [`Ctx`] (it derefs to one) plus
/// the form.
#[derive(Clone, Debug)]
pub struct ModalCtx(Ctx);

impl ModalCtx {
    /// The modal's custom ID.
    pub fn custom_id(&self) -> &str {
        self.0
            .interaction()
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
        M::read(self.0.interaction())
    }

    /// Edits the message of the component that opened the modal, as the
    /// answer to the submission. Only for modals opened from a component.
    ///
    /// # Errors
    ///
    /// As for [`Responder::update`](super::Responder::update).
    pub async fn update(&self, reply: impl Into<Reply>) -> Result<Option<Message>> {
        Ok(self.0.interaction().responder.update(reply.into()).await?)
    }

    /// The plain context.
    pub fn into_ctx(self) -> Ctx {
        self.0
    }
}

impl Deref for ModalCtx {
    type Target = Ctx;

    fn deref(&self) -> &Ctx {
        &self.0
    }
}

impl Entry for ModalCtx {
    fn from_ctx(ctx: Ctx) -> Self {
        Self(ctx)
    }
}

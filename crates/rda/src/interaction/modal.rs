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

use std::future::IntoFuture;
use std::ops::Deref;
use std::time::Duration;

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
    fn read(submission: &Interaction) -> Result<Self>;
}

// discord: developers/interactions/receiving-and-responding.mdx, "Modal
// Submit Data Structure", and components/reference.mdx, "Label Interaction
// Response Structure": each top-level component is a Label (18) holding
// one `component`, or an Action Row (1) holding `components` (the older
// layout); a Text Input (4) answers with its `custom_id` and `value`.
/// The submitted component with `custom_id`, if the submission has it.
fn submitted<'a>(submission: &'a Interaction, custom_id: &str) -> Option<&'a RawValue> {
    let components = match submission.payload.get("data")?.get("components")? {
        RawValue::Array(components) => components,
        _ => return None,
    };
    let mut children = components.iter().flat_map(|top| {
        let nested = match top.get("components") {
            Some(RawValue::Array(children)) => children.iter().collect(),
            _ => Vec::new(),
        };
        top.get("component").into_iter().chain(nested)
    });
    children.find(|child| child.get("custom_id").and_then(RawValue::as_str) == Some(custom_id))
}

/// The text submitted for the input `custom_id`, if the submission has it.
#[doc(hidden)]
pub fn submitted_text<'a>(submission: &'a Interaction, custom_id: &str) -> Option<&'a str> {
    submitted(submission, custom_id)?
        .get("value")
        .and_then(RawValue::as_str)
}

// discord: developers/components/reference.mdx, the "Interaction Response
// Structure" of each modal component: selects, checkbox groups and file
// uploads send `values` (strings; file uploads send attachment IDs found
// in `data.resolved.attachments`), a radio group sends `value` (a string
// or null), a checkbox sends `value` (a boolean).
/// The `values` strings submitted for `custom_id`; empty when missing.
fn submitted_values<'a>(submission: &'a Interaction, custom_id: &str) -> Vec<&'a str> {
    match submitted(submission, custom_id).and_then(|child| child.get("values")) {
        Some(RawValue::Array(values)) => values.iter().filter_map(RawValue::as_str).collect(),
        _ => Vec::new(),
    }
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

    /// The text typed into the text input `custom_id`: `None` when the
    /// form has no such input or it was left empty.
    pub fn text(&self, custom_id: &str) -> Option<&str> {
        submitted_text(self.0.interaction(), custom_id).filter(|text| !text.is_empty())
    }

    /// The values chosen in the select menu or checkbox group `custom_id`
    /// (option values, or the IDs of users, roles and channels); empty
    /// when nothing was chosen or the form has no such input.
    pub fn values(&self, custom_id: &str) -> Vec<&str> {
        submitted_values(self.0.interaction(), custom_id)
    }

    /// The option chosen in the radio group `custom_id`: `None` when none
    /// was chosen or the form has no such group.
    pub fn choice(&self, custom_id: &str) -> Option<&str> {
        submitted_text(self.0.interaction(), custom_id)
    }

    /// Whether the checkbox `custom_id` was checked (`false` when the form
    /// has no such checkbox).
    pub fn checked(&self, custom_id: &str) -> bool {
        submitted(self.0.interaction(), custom_id)
            .and_then(|child| child.get("value"))
            .is_some_and(|value| matches!(value, RawValue::Bool(true)))
    }

    /// The files uploaded with the file upload `custom_id`, in the order
    /// the user chose them; empty when none were uploaded.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when a submitted file is missing from the
    /// interaction's resolved data or cannot be read.
    pub fn files(&self, custom_id: &str) -> Result<Vec<rda_model::message::Attachment>> {
        let interaction = self.0.interaction();
        let resolved = interaction
            .payload
            .get("data")
            .and_then(|data| data.get("resolved"))
            .and_then(|resolved| resolved.get("attachments"));
        submitted_values(interaction, custom_id)
            .into_iter()
            .map(|id| {
                let raw = resolved.and_then(|attachments| attachments.get(id)).ok_or_else(|| {
                    Error::internal(format!(
                        "the uploaded file {id} of `{custom_id}` is missing from the resolved data"
                    ))
                })?;
                raw.clone().into_typed().map_err(|error| {
                    Error::internal(format!("the uploaded file {id} could not be read: {error}"))
                })
            })
            .collect()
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

/// The default time [`Ctx::modal`] waits for the submission.
pub const DEFAULT_MODAL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The longest a modal can be waited for: an interaction token lasts 15
/// minutes.
// discord: developers/interactions/receiving-and-responding.mdx,
// "Interaction tokens are valid for 15 minutes".
const MAX_MODAL_TIMEOUT: Duration = Duration::from_secs(15 * 60);

impl Ctx {
    /// Opens the modal `M` and waits for the user to send it: `.await`
    /// gives the filled-in form and a [`ModalCtx`] to answer the
    /// submission with. Waits ten minutes by default; set another time
    /// with [`timeout`](ModalRequest::timeout).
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
#[must_use = "a modal request does nothing until it is awaited"]
pub struct ModalRequest<'a, M> {
    ctx: &'a Ctx,
    timeout: Duration,
    prefill: Option<M>,
}

impl<M> ModalRequest<'_, M> {
    /// How long to wait for the submission, at most 15 minutes.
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

impl<'a, M: Modal + Send + 'a> IntoFuture for ModalRequest<'a, M> {
    type Output = Result<(M, ModalCtx)>;
    type IntoFuture = rda_base::rt::BoxFuture<'a, Self::Output>;

    /// # Errors
    ///
    /// [`ErrorKind::TimedOut`](crate::error::ErrorKind::TimedOut) when the
    /// user does not send the modal in time (nothing is shown to them);
    /// [`ErrorKind::ModalTooLate`](crate::error::ErrorKind::ModalTooLate)
    /// when the interaction was already answered; an internal error
    /// outside a gateway client, which alone can receive the submission.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let interaction = self.ctx.interaction();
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
            let submitted = subscription
                .next()
                .await
                .ok_or_else(|| Error::timed_out("the user did not send the modal in time"))?;
            let ctx = ModalCtx(Ctx::new(submitted)?);
            let form = ctx.form::<M>()?;
            Ok((form, ctx))
        })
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

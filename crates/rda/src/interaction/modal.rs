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

#[cfg(feature = "gateway")]
use std::future::IntoFuture;
use std::ops::Deref;
use std::sync::Arc;
#[cfg(feature = "gateway")]
use std::time::Duration;

#[cfg(feature = "gateway")]
use rda_base::rt::MaybeSend;
use rda_http::builders::Reply;
use rda_http::builders::modal::Modal as Form;
use rda_model::id::AttachmentId;
use rda_model::interaction::{ModalComponent, ModalSubmitData, Parsed};

use super::IncomingInteraction;
use super::component::ComponentId;
use super::ctx::{Ctx, Entry};
use super::reply::{ReplyBuilder, ReplyKind};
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
    fn read(submission: &IncomingInteraction) -> Result<Self>;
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

/// The `values` submitted for `custom_id` (selects, checkbox groups,
/// file uploads); empty when missing.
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
        .ok_or_else(|| {
            Error::internal(format!(
                "the modal submission has no field `{custom_id}`; does the form still match?"
            ))
        })
}

/// Reads an optional text field: `None` when missing or left empty.
pub(crate) fn optional_text(submission: &IncomingInteraction, custom_id: &str) -> Option<String> {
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
        let interaction = &self.interaction;
        let attachments = self.data().map(|data| &data.resolved.attachments);
        submitted_values(interaction, custom_id)
            .into_iter()
            .map(|id| {
                let entry = id
                    .parse::<AttachmentId>()
                    .ok()
                    .and_then(|id| attachments?.get(&id));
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

#[cfg(feature = "gateway")]
impl<'a, M: Modal + MaybeSend + 'a> IntoFuture for ModalRequest<'a, M> {
    type Output = Result<(M, ModalCtx)>;
    type IntoFuture = rda_base::rt::BoxFuture<'a, Self::Output>;

    /// # Errors
    ///
    /// [`ErrorKind::WaitTimedOut`](crate::error::ErrorKind::WaitTimedOut) when the
    /// user does not send the modal in time (nothing is shown to them);
    /// [`ErrorKind::ModalTooLate`](crate::error::ErrorKind::ModalTooLate)
    /// when the interaction was already answered;
    /// [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction)
    /// for a prefix command, which cannot open a modal; an internal error
    /// outside a gateway client, which alone can receive the submission.
    ///
    /// The error of [`Modal::read`] when the submission does not match
    /// `M` (the form sent and the struct differ). The submission has been
    /// answered then, with the same short ephemeral failure note a failed
    /// handler gets, since no handler receives it; the returned error is
    /// for logging and the error handlers.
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
            let mut submitted = subscription
                .next()
                .await
                .ok_or_else(|| Error::timed_out("the user did not send the modal in time"))?;
            // The worker hands waits the submission before a router fills
            // in its shared values; give it the handler's, for `state` and
            // translations.
            submitted.states = interaction.states.clone();
            let form = match M::read(&submitted) {
                Ok(form) => form,
                Err(error) => {
                    // Nobody else answers a submission a wait took: tell
                    // the user instead of leaving them on "thinking…".
                    let translator =
                        crate::texts::Translator::new(&submitted.states, &submitted.payload);
                    submitted.responder.answer_failure(&translator).await;
                    return Err(error);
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

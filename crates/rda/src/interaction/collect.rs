//! Collectors: waiting, inside a handler, for the next click on a message
//! or the submission of a modal.
//!
//! A collector registers with the client's waiter registry the moment it is
//! created, so a click that arrives before the first `next().await` is not
//! lost. The [`InteractionWorker`](super::InteractionWorker) offers every
//! interaction to the registry before any handler sees it; an interaction a
//! collector takes does not reach the handler. Collectors always have a
//! timeout (at most 15 minutes) and unregister when dropped.
//!
//! The interactions a collector returns still need an answer: use their
//! [`responder`](super::Interaction::responder) (the automatic defer covers
//! them like any other interaction).

use std::time::Duration;

use rda_gateway::waiter::{
    CapacityExceeded, EndReason, Mode, Registry, Subscription, WaitKey, WaitOptions,
};
use rda_model::id::{MessageId, UserId};
use rda_model::interaction::InteractionType;

use super::Interaction;

/// The default time a collector waits: five minutes.
pub const DEFAULT_COLLECTOR_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Collects component interactions (button clicks, select choices) on one
/// message.
#[derive(Debug)]
pub struct ComponentCollector {
    subscription: Subscription<Interaction>,
}

/// What a [`ComponentCollector`] accepts.
#[derive(Clone, Debug)]
#[must_use]
pub struct CollectorOptions {
    user: Option<UserId>,
    timeout: Duration,
    max: Option<u32>,
}

impl Default for CollectorOptions {
    fn default() -> Self {
        Self {
            user: None,
            timeout: DEFAULT_COLLECTOR_TIMEOUT,
            max: None,
        }
    }
}

impl CollectorOptions {
    /// Every component interaction on the message, for five minutes.
    pub fn new() -> Self {
        Self::default()
    }

    /// Only interactions from `user`; others go on to the handlers.
    pub fn user(mut self, user: UserId) -> Self {
        self.user = Some(user);
        self
    }

    /// Waits at most `timeout` (at most 15 minutes).
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Ends after `max` interactions.
    pub fn max(mut self, max: u32) -> Self {
        self.max = Some(max);
        self
    }
}

impl ComponentCollector {
    /// Starts collecting component interactions on `message`.
    ///
    /// # Errors
    ///
    /// [`CapacityExceeded`] when too many collectors are open.
    pub fn new(
        waiters: &Registry<Interaction>,
        message: MessageId,
        options: CollectorOptions,
    ) -> Result<Self, CapacityExceeded> {
        let user = options.user;
        let mut wait = WaitOptions::new(
            Mode::Exclusive,
            vec![WaitKey::Message(message)],
            options.timeout,
        )
        .filter(move |interaction: &Interaction| {
            let core = &interaction.core;
            core.kind == InteractionType::MessageComponent
                && core.message_id == Some(message)
                && user.is_none_or(|user| core.user_id == Some(user))
        });
        if let Some(user) = user {
            wait = wait.user(user);
        }
        if let Some(max) = options.max {
            wait = wait.max_items(max);
        }
        Ok(Self {
            subscription: waiters.subscribe(wait)?,
        })
    }

    /// The next interaction, or `None` once the collector ended (see
    /// [`end_reason`](Self::end_reason)).
    pub async fn next(&mut self) -> Option<Interaction> {
        self.subscription.next().await
    }

    /// Why the collector ended, once it has.
    pub fn end_reason(&self) -> Option<EndReason> {
        self.subscription.end_reason()
    }
}

/// Waits for the next component interaction on `message`, from `user` if
/// given. `None` when `timeout` passes first.
///
/// # Errors
///
/// [`CapacityExceeded`] when too many collectors are open.
pub async fn wait_for_component(
    waiters: &Registry<Interaction>,
    message: MessageId,
    user: Option<UserId>,
    timeout: Duration,
) -> Result<Option<Interaction>, CapacityExceeded> {
    let mut options = CollectorOptions::new().timeout(timeout).max(1);
    if let Some(user) = user {
        options = options.user(user);
    }
    let mut collector = ComponentCollector::new(waiters, message, options)?;
    Ok(collector.next().await)
}

/// Waits for `user` to submit the modal with `custom_id`. `None` when
/// `timeout` passes first (the user closed the modal, or never sent it).
///
/// Register the wait before opening the modal, or open it and call this
/// right away: the registration happens when this function is called.
///
/// # Errors
///
/// [`CapacityExceeded`] when too many collectors are open.
pub async fn wait_for_modal(
    waiters: &Registry<Interaction>,
    custom_id: &str,
    user: UserId,
    timeout: Duration,
) -> Result<Option<Interaction>, CapacityExceeded> {
    let mut subscription = modal_subscription(waiters, custom_id, user, timeout)?;
    Ok(subscription.next().await)
}

/// Registers a wait for `user` to submit the modal with `custom_id`, at
/// once; the submission is the subscription's next item.
pub(crate) fn modal_subscription(
    waiters: &Registry<Interaction>,
    custom_id: &str,
    user: UserId,
    timeout: Duration,
) -> Result<Subscription<Interaction>, CapacityExceeded> {
    let expected = custom_id.to_owned();
    let wait = WaitOptions::new(
        Mode::Exclusive,
        vec![WaitKey::CustomId(custom_id.to_owned())],
        timeout,
    )
    .user(user)
    .max_items(1)
    .filter(move |interaction: &Interaction| {
        let core = &interaction.core;
        core.kind == InteractionType::ModalSubmit
            && core.custom_id.as_deref() == Some(expected.as_str())
            && core.user_id == Some(user)
    });
    waiters.subscribe(wait)
}

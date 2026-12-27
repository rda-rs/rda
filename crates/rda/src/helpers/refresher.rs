//! Keeping a busy message up to date: [`Refresher`] edits a message at most
//! once per interval, however often its content changes.
//!
//! A poll, a sign-up list or a giveaway changes with every click. Editing
//! the message each time soon runs into Discord's rate limit, and then
//! every edit waits its turn although only the last one matters. A
//! refresher edits at once when the message was left alone for a while,
//! then waits, and shows everything that changed in the meantime with one
//! more edit.
//!
//! ```no_run
//! use rda::helpers::refresher::Refresher;
//! use rda::prelude::*;
//!
//! # #[derive(Clone)]
//! # struct Db;
//! # impl Db {
//! #     async fn sign_up(&self, _event: u64, _user: UserId) -> Result { Ok(()) }
//! #     async fn count(&self, _event: u64) -> Result<u32> { Ok(1) }
//! # }
//! #[component("join:{event}")]
//! async fn join(
//!     ctx: ComponentCtx,
//!     event: u64,
//!     db: State<Db>,
//!     messages: State<Refresher>,
//! ) -> Result {
//!     db.sign_up(event, ctx.user().id).await?;
//!     ctx.reply("You are in!").ephemeral().await?;
//!     if let Some(message) = ctx.message() {
//!         messages.refresh(&ctx, message, async move {
//!             let count = db.count(event).await?;
//!             Ok(Reply::new().content(format!("{count} people are coming.")))
//!         })?;
//!     }
//!     Ok(())
//! }
//!
//! # fn main() -> Result {
//! Client::from_env()?
//!     .state(Refresher::new(secs(5)))
//! #   .state(Db)
//!     .components(join)
//! #   ;
//! # Ok(()) }
//! ```
//!
//! Load the content inside the `async` block, as above: the block runs
//! right before the edit, so it sees every change up to then.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_base::time::Clock as _;
use rda_http::builders::Reply;
use rda_http::error::codes;
use rda_model::id::{ChannelId, MessageId};

use super::typing::race;
use crate::context::Context;
use crate::error::Result;
use crate::ext::{AsMessage, MessageRef, edit_message, outgoing_of};

/// What loads the content of an edit. It does nothing until it is awaited,
/// so one that is replaced by a newer one costs nothing.
type Render = BoxFuture<'static, Result<Reply>>;

/// What to do about a message that is gone.
trait Gone: Fn(MessageRef) -> BoxFuture<'static, Result> + MaybeSend + MaybeSync {}

impl<F: Fn(MessageRef) -> BoxFuture<'static, Result> + MaybeSend + MaybeSync> Gone for F {}

/// The messages that a task looks after now, each with the edit that comes
/// next, if one is asked for.
type Messages = Mutex<HashMap<(ChannelId, MessageId), Option<Render>>>;

/// Edits messages at most once per interval, each time with their newest
/// content. See the [module docs](self).
///
/// Give one to the client with `ClientBuilder::state` and take it in the
/// handlers as `State<Refresher>`. Clones share the messages they look
/// after. It remembers a message only while edits are under way, in this
/// process: several processes that change the same message each keep to
/// the interval on their own.
#[derive(Clone)]
pub struct Refresher {
    every: Duration,
    messages: Arc<Messages>,
    gone: Option<Arc<dyn Gone>>,
}

impl Refresher {
    /// A refresher that leaves at least `every` between two edits of the
    /// same message. Five seconds are a good start: Discord allows only a
    /// few edits in a row, and shares them among the messages of a channel.
    /// With zero, edits still never overlap, and those asked for during one
    /// are done together.
    pub fn new(every: Duration) -> Self {
        Self {
            every,
            messages: Arc::default(),
            gone: None,
        }
    }

    /// Runs `forget` when a message to edit turns out to be deleted, or its
    /// channel: the place to drop what the bot stored about it, such as the
    /// row of a poll. Otherwise the bot tries to edit a message that is no
    /// longer there with every change.
    ///
    /// It gets the message, and runs in the task that wanted to edit it,
    /// once for all the edits that were waiting. If it fails, the error is
    /// logged.
    ///
    /// A message the bot may no longer see or edit is not gone; that stays
    /// in the log.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::helpers::refresher::Refresher;
    /// use rda::prelude::*;
    ///
    /// # #[derive(Clone)]
    /// # struct Db;
    /// # impl Db {
    /// #     async fn forget_poll(&self, _message: MessageId) -> Result { Ok(()) }
    /// # }
    /// fn refresher(db: Db) -> Refresher {
    ///     Refresher::new(secs(5)).on_gone(move |message| {
    ///         let db = db.clone();
    ///         async move { db.forget_poll(message.id).await }
    ///     })
    /// }
    /// # let _ = refresher(Db);
    /// ```
    #[must_use]
    pub fn on_gone<Fut>(
        mut self,
        forget: impl Fn(MessageRef) -> Fut + MaybeSend + MaybeSync + 'static,
    ) -> Self
    where
        Fut: Future<Output = Result> + MaybeSend + 'static,
    {
        self.gone = Some(Arc::new(
            move |message: MessageRef| -> BoxFuture<'static, Result> { Box::pin(forget(message)) },
        ));
        self
    }

    /// Edits `message` with the reply that `content` gives, soon: at once
    /// when the message was not edited within the interval, and otherwise
    /// when the interval is over. When this is called again before that,
    /// only the newest `content` runs. The last call is always carried out,
    /// also when the bot shuts down in between: the shutdown waits for it,
    /// as for every task of the client.
    ///
    /// This returns without waiting for the edit, which runs in a task of
    /// the client that `via` belongs to and passes its outgoing middleware.
    /// The edit changes only what the reply sets, as
    /// [`MessageExt::edit`](crate::ext::MessageExt::edit) does. If
    /// `content` or the edit fails, the error is logged and the message
    /// stays as it is until the next call. When the message or its channel
    /// was deleted, the edits still waiting are dropped; see
    /// [`on_gone`](Self::on_gone).
    ///
    /// # Errors
    ///
    /// An internal error when `via` belongs to no client (a task runner or
    /// job worker started by hand), so there is nothing to run the task.
    ///
    /// # Panics
    ///
    /// On native targets, when called outside a tokio runtime; handlers
    /// always run inside one.
    pub fn refresh(
        &self,
        via: &impl Context,
        message: &(impl AsMessage + ?Sized),
        content: impl Future<Output = Result<Reply>> + MaybeSend + 'static,
    ) -> Result {
        let message = message.message_ref();
        let key = (message.channel_id, message.id);
        let content: Render = Box::pin(content);
        let replaced = lock(&self.messages).insert(key, Some(content));
        if replaced.is_some() {
            // The message has a task, which takes the content in time. The
            // older content is dropped here, after the lock.
            return Ok(());
        }
        // From here on the map is cleaned up even if the task never runs.
        let mut turn = Turn {
            messages: Arc::clone(&self.messages),
            key,
            done: false,
        };
        let (every, gone) = (self.every, self.gone.clone());
        let (http, outgoing) = (via.http().clone(), outgoing_of(via));
        let clock = Arc::clone(http.clock());
        let stop = via.cancelled();
        via.spawn(async move {
            let mut stop = pin!(stop);
            let mut stopping = false;
            while let Some(content) = turn.next() {
                let (channel, message) = key;
                // Apart from the edit: the content may ask Discord for
                // another message, which says nothing about this one.
                let edited = match content.await {
                    Ok(reply) => {
                        let (http, outgoing) = (http.clone(), outgoing.clone());
                        let edit = edit_message(http, outgoing, channel, message, reply);
                        edit.await.map(drop)
                    }
                    Err(error) => {
                        tracing::warn!(%error, %channel, %message, "the new content of a message could not be made");
                        Ok(())
                    }
                };
                if let Err(error) = edited {
                    // discord: developers/topics/opcodes-and-status-codes.mdx,
                    // "JSON Error Codes": 10008 and 10003.
                    if matches!(
                        error.discord_code(),
                        Some(codes::UNKNOWN_MESSAGE | codes::UNKNOWN_CHANNEL)
                    ) {
                        tracing::debug!(%channel, %message, "a message to refresh is gone");
                        if let Some(gone) = gone
                            && let Err(error) = gone(MessageRef::new(channel, message)).await
                        {
                            tracing::warn!(%error, %channel, %message, "a deleted message could not be forgotten");
                        }
                        // The turn ends here, and drops what was asked for
                        // meanwhile.
                        return;
                    }
                    tracing::warn!(%error, %channel, %message, "a message could not be refreshed");
                }
                if !stopping {
                    let stopped = async {
                        stop.as_mut().await;
                        stopping = true;
                    };
                    race(async { clock.sleep(every).await }, stopped).await;
                }
            }
        })?;
        Ok(())
    }
}

impl fmt::Debug for Refresher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Refresher")
            .field("every", &self.every)
            .field("messages", &lock(&self.messages).len())
            .finish()
    }
}

fn lock(messages: &Messages) -> MutexGuard<'_, HashMap<(ChannelId, MessageId), Option<Render>>> {
    messages.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The right of one task to look after a message.
struct Turn {
    messages: Arc<Messages>,
    key: (ChannelId, MessageId),
    /// The entry is gone; one of this key now belongs to another task.
    done: bool,
}

impl Turn {
    /// The edit to do next. Without one the turn is over, in the same step,
    /// so that a call right after it starts a new task.
    fn next(&mut self) -> Option<Render> {
        if self.done {
            return None;
        }
        let mut messages = lock(&self.messages);
        let next = messages.get_mut(&self.key).and_then(Option::take);
        if next.is_none() {
            messages.remove(&self.key);
            self.done = true;
        }
        next
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        if !self.done {
            // The message is gone, the task was cut off, or the content
            // panicked.
            let left = lock(&self.messages).remove(&self.key);
            drop(left);
        }
    }
}

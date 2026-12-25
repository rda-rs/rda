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

use rda_base::rt::{BoxFuture, MaybeSend};
use rda_base::time::Clock as _;
use rda_http::builders::Reply;
use rda_http::error::codes;
use rda_model::id::{ChannelId, MessageId};

use super::typing::race;
use crate::context::Context;
use crate::error::Result;
use crate::ext::{AsMessage, edit_message, outgoing_of};

/// What loads the content of an edit. It does nothing until it is awaited,
/// so one that is replaced by a newer one costs nothing.
type Render = BoxFuture<'static, Result<Reply>>;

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
        }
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
    /// stays as it is until the next call.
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
        let every = self.every;
        let (http, outgoing) = (via.http().clone(), outgoing_of(via));
        let clock = Arc::clone(http.clock());
        let stop = via.cancelled();
        via.spawn(async move {
            let mut stop = pin!(stop);
            let mut stopping = false;
            while let Some(content) = turn.next() {
                let edit = async {
                    let reply = content.await?;
                    edit_message(http.clone(), outgoing.clone(), key.0, key.1, reply).await
                };
                if let Err(error) = edit.await {
                    let (channel, message) = key;
                    if error.discord_code() == Some(codes::UNKNOWN_MESSAGE) {
                        tracing::debug!(%channel, %message, "a message to refresh is gone");
                    } else {
                        tracing::warn!(%error, %channel, %message, "a message could not be refreshed");
                    }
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
            // The task was cut off, or the content panicked.
            let left = lock(&self.messages).remove(&self.key);
            drop(left);
        }
    }
}

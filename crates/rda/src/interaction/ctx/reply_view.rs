//! The request that answers with a View.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::{BoxFuture, MaybeSend};
use rda_http::builders::Reply;
use rda_model::id::UserId;

use super::{ChangeReply, Ctx};
use crate::error::{Error, Result};

/// A View about to be sent, from [`Ctx::reply_view`]: say who may click it,
/// then `.await` it for its [`ViewHandle`](crate::interaction::view::ViewHandle).
#[must_use = "a View opens only when it is awaited"]
pub struct ReplyView<'a, V> {
    pub(super) ctx: &'a Ctx,
    pub(super) view: V,
    pub(super) owner: Option<UserId>,
    pub(super) changes: Vec<ChangeReply<'a>>,
}

impl<V> fmt::Debug for ReplyView<'_, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReplyView")
            .field("owner", &self.owner)
            .finish_non_exhaustive()
    }
}

impl<'a, V> ReplyView<'a, V> {
    /// Lets everyone who sees the message click. To let only some of them,
    /// give the View a [`check`](crate::interaction::view::View::check) as well.
    pub fn anyone(mut self) -> Self {
        self.owner = None;
        self
    }

    /// Lets `user` click instead of the invoking user: others get "This
    /// menu isn't yours.".
    pub fn user(mut self, user: impl Into<rda_model::id::UserId>) -> Self {
        self.owner = Some(user.into());
        self
    }

    /// Shows the message only to the invoking user.
    pub fn ephemeral(self) -> Self {
        self.with(Reply::ephemeral)
    }

    /// Changes the first render before it is sent, for what
    /// [`Ui`](crate::interaction::view::Ui) does not have, such as who it pings. Later
    /// renders do not get the change.
    pub fn with(mut self, change: impl FnOnce(Reply) -> Reply + MaybeSend + 'a) -> Self {
        self.changes.push(Box::new(change));
        self
    }
}

impl<'a, V: crate::interaction::view::View> IntoFuture for ReplyView<'a, V> {
    type Output = Result<crate::interaction::view::ViewHandle<V>>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    /// Opens the View and sends it.
    ///
    /// # Errors
    ///
    /// As for [`Ctx::reply_view`].
    fn into_future(self) -> Self::IntoFuture {
        let Self {
            ctx,
            view,
            owner,
            changes,
        } = self;
        let opened = ctx
            .views()
            .and_then(|views| {
                let (id, reply) = views.open_slot(view, owner, Some(ctx.states().clone()))?;
                Ok((views, id, reply))
            })
            .map(|(views, id, mut reply)| {
                for change in changes {
                    reply = change(reply);
                }
                (views, id, reply)
            });
        Box::pin(async move {
            let (views, id, reply) = opened?;
            // Before it is sent: a click may close it at once.
            let handle = views.handle(id).ok_or_else(|| {
                Error::internal("the View's time without clicks was over before it was sent")
            })?;
            ctx.send_view(views, id, reply).await?;
            Ok(handle)
        })
    }
}

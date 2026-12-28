//! Methods on user IDs.

use rda_base::rt::BoxFuture;
use rda_http::builders::Reply;
use rda_model::id::UserId;
use rda_model::user::User;

use super::{AsHttp, SendMessage, To};
use crate::error::Result;

/// Methods on [`UserId`].
///
/// Only RDA implements this trait.
pub trait UserIdExt: crate::sealed::Sealed {
    /// Sends the user a direct message, opening the DM channel first.
    /// Fails when the user does not accept DMs from the bot or shares no
    /// server with it, which is common: handle that error (see
    /// [`Error::is_dm_closed`]) rather than relying on DMs.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let sent = ctx.user_id().send(&ctx, "Here is your invite code.").await;
    /// if let Err(error) = sent {
    ///     if !error.is_dm_closed() {
    ///         return Err(error);
    ///     }
    ///     ctx.reply("Your DMs are closed; open them and try again.")
    ///         .ephemeral()
    ///         .await?;
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// Sent through a context, the message passes the client's outgoing
    /// middleware first (as [`OutgoingKind::ChannelMessage`]), before the
    /// DM channel is opened; see the [module docs](super).
    ///
    /// [`Error::is_dm_closed`]: crate::error::Error::is_dm_closed
    /// [`OutgoingKind::ChannelMessage`]: crate::middleware::OutgoingKind::ChannelMessage
    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage;

    /// Fetches the user from Discord, always with a request: their
    /// username, display name, avatar and banner as they are now. To take
    /// a cached copy when there is one, use the context's resolver,
    /// `ctx.resolve().user(id)` (`Resolver::user`, feature `cache`).
    ///
    /// Lower-level equivalent: [`Api::get_user`](rda_http::client::Api::get_user).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, id: rda::model::id::UserId) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let user = id.fetch(&ctx).await?;
    /// ctx.reply(format!("That is {}.", user.display_name())).await?;
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// When Discord rejects the request: `404` (error code 10013) for an
    /// unknown user.
    // discord: developers/resources/user.mdx, "Get User".
    fn fetch(self, via: &impl AsHttp) -> BoxFuture<'static, Result<User>>;
}

impl UserIdExt for UserId {
    fn fetch(self, via: &impl AsHttp) -> BoxFuture<'static, Result<User>> {
        let http = via.as_http().clone();
        Box::pin(async move { Ok(http.api().get_user(self).await?) })
    }

    fn send(self, via: &impl AsHttp, reply: impl Into<Reply>) -> SendMessage {
        SendMessage::new(via, To::User(self), reply.into())
    }
}

//! Waiting for messages and clicks, and opening Views.

#[cfg(feature = "gateway")]
use rda_base::rt::MaybeSend;
use rda_http::builders::Reply;

use super::super::reply::ReplyHandle;
use super::{Ctx, ReplyView, Source};
use crate::error::{Error, Result};

impl Ctx {
    /// Waits for the first gateway event of type `E` that `filter`
    /// accepts, such as the user's next message; see
    /// [`EventCtx::wait_for`](crate::event::EventCtx::wait_for). Needs a
    /// gateway [`Client`](crate::client::Client); the event's intents must
    /// be enabled.
    #[cfg(feature = "gateway")]
    pub fn wait_for<E, F>(&self, filter: F) -> crate::event::WaitFor<E>
    where
        E: crate::event::Event,
        F: Fn(&E) -> bool + MaybeSend + 'static,
    {
        crate::event::wait_for(self.states(), filter)
    }

    /// Waits for the next message the invoking user sends in this channel,
    /// for a command that asks something in chat. `.await` gives the
    /// message, or `None` when the time runs out (set it with
    /// [`timeout`](crate::event::WaitFor::timeout)).
    ///
    /// The message is not taken away from anybody: every wait of the user in
    /// this channel gets it, so when they use the command twice, one message
    /// answers both. Add `concurrency = per_member(1)` to a command that asks
    /// in chat. The bot's handlers get the message too, and an answer that
    /// starts with the prefix (`!stop`) also runs that command.
    ///
    /// The wait starts at the call, so call it before you ask. The client
    /// needs the intent for messages (`GUILD_MESSAGES`, or
    /// `DIRECT_MESSAGES` in DMs), and `MESSAGE_CONTENT` to read the text in
    /// a server. To ask without that intent, open a
    /// [modal](Self::show_modal).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Guess the number
    /// #[command]
    /// async fn guess(ctx: Ctx) -> Result {
    ///     let answer = ctx.wait_for_message().timeout(secs(30));
    ///     ctx.reply("I think of a number from 1 to 10. Which one?").await?;
    ///     match answer.await? {
    ///         Some(message) if message.content.trim() == "7" => {
    ///             message.reply("Right!").await?;
    ///         }
    ///         Some(message) => {
    ///             message.reply("No, it was 7.").await?;
    ///         }
    ///         None => {
    ///             ctx.followup("Too slow!").await?;
    ///         }
    ///     }
    ///     Ok(())
    /// }
    /// ```
    #[cfg(feature = "gateway")]
    pub fn wait_for_message(&self) -> crate::event::WaitFor<crate::event::MessageCreate> {
        let (user, channel) = (self.user_id(), self.channel_id());
        self.wait_for(move |message: &crate::event::MessageCreate| {
            message.author.id == user && message.channel_id == channel
        })
    }

    /// Collects every gateway event of type `E` that `filter` accepts
    /// until a limit is reached; see
    /// [`EventCtx::collect`](crate::event::EventCtx::collect).
    #[cfg(feature = "gateway")]
    pub fn collect<E, F>(&self, filter: F) -> crate::event::Collect<E>
    where
        E: crate::event::Event,
        F: Fn(&E) -> bool + MaybeSend + 'static,
    {
        crate::event::collect(self.states(), filter)
    }

    #[cfg(feature = "gateway")]
    /// Waits for the next click (or select choice) on `source`: a sent
    /// [`Message`] or its ID (any component on it), or a custom ID (that
    /// component on any message); see
    /// [`ComponentSource`](crate::interaction::collect::ComponentSource). `.await` gives
    /// the click as a [`ComponentCtx`](crate::interaction::component::ComponentCtx) to
    /// answer, or `None` when the time ran out (five minutes unless set
    /// with [`timeout`](crate::interaction::collect::WaitForComponent::timeout)) or the
    /// client shut down.
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Rolls a die until you stop
    /// #[command]
    /// async fn roll(ctx: Ctx) -> Result {
    ///     let again = Component::row([Button::primary("Again", "roll-again")]);
    ///     let sent = ctx
    ///         .reply("You rolled a 4.")
    ///         .component(again)
    ///         .await?
    ///         .message()
    ///         .await?;
    ///     // Only the user who ran the command; others' clicks go on to
    ///     // the handlers.
    ///     if let Some(click) = ctx
    ///         .wait_for_component(&sent)
    ///         .only_invoker()
    ///         .timeout(secs(30))
    ///         .await?
    ///     {
    ///         click.update("You rolled a 2.").await?;
    ///     }
    ///     Ok(())
    /// }
    /// ```
    ///
    /// The wait is registered at the `.await`, with every filter set by
    /// then, so no click is taken under a filter that was still being
    /// set; clicks before that go to the handlers. Its timeout counts
    /// from this call. A click the wait takes does not reach any
    /// `#[component]` handler. Without a user filter
    /// ([`only_invoker`](crate::interaction::collect::WaitForComponent::only_invoker) or
    /// [`user`](crate::interaction::collect::WaitForComponent::user)) anyone's click
    /// counts. The wait counts against the invoking user's limit of open
    /// waits (16 by default).
    ///
    /// A wait by custom ID takes the clicks on every message with that
    /// custom ID, also those sent by other uses of the same command at
    /// the same time. Wait on the sent message, as above, or put
    /// something unique to this use (such as the interaction's ID) into
    /// the custom ID.
    ///
    /// Errors (outside a gateway client, too many open waits) surface at
    /// the `.await`.
    ///
    /// [`Message`]: rda_model::message::Message
    pub fn wait_for_component(
        &self,
        source: impl Into<crate::interaction::collect::ComponentSource>,
    ) -> crate::interaction::collect::WaitForComponent {
        crate::interaction::collect::WaitForComponent::new(self, source.into())
    }

    #[cfg(feature = "gateway")]
    /// Collects clicks (and select choices) on `source` until a limit is
    /// reached: [`max`](crate::interaction::collect::CollectComponents::max) clicks,
    /// the [`timeout`](crate::interaction::collect::CollectComponents::timeout)
    /// (default five minutes), an
    /// [`idle`](crate::interaction::collect::CollectComponents::idle) gap, or the
    /// client's shutdown. Like [`wait_for_component`](Self::wait_for_component)
    /// it takes clicks before the handlers do, from its registration at
    /// the `.await` or [`stream`](crate::interaction::collect::CollectComponents::stream)
    /// on, and accepts the same filters; a collection by custom ID is
    /// shared by every message with that custom ID in the same way.
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Counts clicks for a minute
    /// #[command]
    /// async fn clicker(ctx: Ctx) -> Result {
    ///     let button = Component::row([Button::primary("Click", "clicker-click")]);
    ///     let sent = ctx
    ///         .reply("Clicks: 0")
    ///         .component(button)
    ///         .await?
    ///         .message()
    ///         .await?;
    ///     let mut clicks = ctx
    ///         .collect_components(&sent)
    ///         .timeout(mins(1))
    ///         .max(100)
    ///         .stream()?;
    ///     let mut count = 0;
    ///     while let Some(click) = clicks.next().await {
    ///         count += 1;
    ///         click.update(format!("Clicks: {count}")).await?;
    ///     }
    ///     Ok(())
    /// }
    /// ```
    ///
    /// Errors (outside a gateway client, too many open waits) surface at
    /// the `.await` or at [`stream`](crate::interaction::collect::CollectComponents::stream).
    pub fn collect_components(
        &self,
        source: impl Into<crate::interaction::collect::ComponentSource>,
    ) -> crate::interaction::collect::CollectComponents {
        crate::interaction::collect::CollectComponents::new(self, source.into())
    }

    /// The client's open in-memory Views, for counting them or for opening
    /// one whose render you send yourself, such as in another channel.
    /// [`reply_view`](Self::reply_view) covers the rest, a View anyone may
    /// click included.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when the interaction did not come through an
    /// interaction worker (every [`Client`] has one), or for a prefix
    /// command when no client is running. A prefix command's View works
    /// like a slash command's: each click is an interaction of its own,
    /// which the View's action answers.
    ///
    #[cfg_attr(feature = "gateway", doc = "[`Client`]: crate::client::Client")]
    #[cfg_attr(not(feature = "gateway"), doc = "[`Client`]: crate#feature-flags")]
    pub fn views(&self) -> Result<crate::interaction::view::Views> {
        let views = match &self.source {
            Source::Interaction(interaction) => interaction.views.clone(),
            Source::Message(source) => {
                crate::interaction::background::components_of(&source.states)
                    .map(|found| found.views)
            }
        };
        let views = views.map(|views| views.opened_by(self.opener().cloned()));
        views.ok_or_else(|| {
            Error::internal(
                "Views need the interaction worker's View store; run the bot with `Client`",
            )
        })
    }

    /// Opens `view`, owned by the invoking user (others' clicks get an
    /// ephemeral "This menu isn't yours."), and returns its first render
    /// to send: change it before sending, for example to make it
    /// ephemeral with `.ephemeral()`, then pass it to
    /// [`reply`](Self::reply) or a component's `update`. The View's
    /// actions see the same shared values as this handler.
    ///
    /// The View closes after five minutes without clicks (or its own
    /// [`timeout`](crate::interaction::view::View::timeout)), and with the process; a
    /// View whose render is never sent closes the same way.
    ///
    /// # Errors
    ///
    /// As for [`views`](Self::views), and an internal error when the
    /// render names an action that is not the View's.
    pub fn open_view(&self, view: impl crate::interaction::view::View) -> Result<Reply> {
        let views = self.views()?;
        views.open_with_states(view, Some(self.user_id()), Some(self.states().clone()))
    }

    /// Opens `view` and answers with its first render, once awaited. Clicks
    /// on its components run the View's actions, one at a time, and update the
    /// message to the new render.
    ///
    /// The View is the invoking user's: others get "This menu isn't yours.".
    /// Before the `.await`, [`anyone`](ReplyView::anyone) lets everyone click,
    /// [`ephemeral`](ReplyView::ephemeral) shows it to the user only, and
    /// [`with`](ReplyView::with) changes the message.
    ///
    /// The [`ViewHandle`](crate::interaction::view::ViewHandle) it gives changes the View
    /// from outside its actions, closes it, waits for its end, and has its
    /// [`message`](crate::interaction::view::ViewHandle::message). Drop it when you need
    /// none of that: the View stays open.
    ///
    /// # Errors
    ///
    /// At the `.await`: as for [`views`](Self::views) and
    /// [`reply`](Self::reply). When the reply cannot be sent, the View is
    /// closed again, since nobody can click it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// struct Duel {
    ///     players: [UserId; 2],
    ///     moves: u32,
    /// }
    ///
    /// #[view(timeout = mins(2), disable_on_timeout)]
    /// impl Duel {
    ///     fn render(&self, ui: &mut Ui<Self>) {
    ///         ui.content(format!("Moves: {}", self.moves)).button("Move", Self::go);
    ///     }
    ///
    ///     #[check]
    ///     fn players_only(&self, ctx: &ComponentCtx) -> Result {
    ///         ensure!(self.players.contains(&ctx.user_id()), "You are not playing.");
    ///         Ok(())
    ///     }
    ///
    ///     #[action]
    ///     async fn go(&mut self, _ctx: ComponentCtx) -> Result {
    ///         self.moves += 1;
    ///         Ok(())
    ///     }
    /// }
    ///
    /// /// Challenges somebody
    /// #[command]
    /// async fn duel(ctx: Ctx, opponent: UserId) -> Result {
    ///     let players = [ctx.user_id(), opponent];
    ///     ctx.reply_view(Duel { players, moves: 0 }).anyone().await?;
    ///     Ok(())
    /// }
    /// # let _ = duel;
    /// ```
    pub fn reply_view<V: crate::interaction::view::View>(&self, view: V) -> ReplyView<'_, V> {
        ReplyView {
            ctx: self,
            view,
            owner: Some(self.user_id()),
            changes: Vec::new(),
        }
    }

    /// Answers with `reply`, the first render of View `id`; closes the View
    /// again when that fails.
    pub(super) async fn send_view(
        &self,
        views: crate::interaction::view::Views,
        id: u64,
        reply: Reply,
    ) -> Result<ReplyHandle> {
        let sent = self.reply(reply).await;
        match &sent {
            Ok(_) => {
                if let Some(run) = self.run() {
                    run.owns_view(views, id);
                }
            }
            Err(_) => views.close(id),
        }
        sent
    }
}

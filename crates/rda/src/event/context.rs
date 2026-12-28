//! What a handler gets beside the event.

use std::fmt;
#[cfg(feature = "cache")]
use std::sync::Arc;
use std::time::Duration;

use rda_http::client::Http;
use rda_model::gateway::DedupKey;
use rda_model::id::UserId;

use super::{Collect, Event, WaitFor, audit, collect, wait_for};
use crate::error::{Error, Result};
use crate::interaction::ctx::{State, States};
use crate::middleware::{Chain, point};

/// What an event handler can use besides the event: the REST client and
/// the shared state.
#[derive(Clone)]
pub struct EventCtx {
    pub(super) http: Http,
    pub(super) states: States,
    pub(super) shard: u32,
    pub(super) outgoing: Chain<point::Outgoing>,
    /// The bot's user ID, from `READY`.
    pub(super) bot: Option<UserId>,
    /// The bot's application, from `READY`.
    pub(super) application: Option<rda_model::id::ApplicationId>,
    /// Whether the event is a message of the bot itself that the client
    /// leaves out.
    pub(super) own_message: bool,
    /// The event the handler runs for.
    pub(super) event: audit::EventMark,
    /// Whether the event may have been handled before.
    pub(super) replay: bool,
    /// The event's own key, for one of a gateway session.
    pub(super) dedup: Option<DedupKey>,
}

impl EventCtx {
    /// The bot's own user ID; `None` only before the first shard is ready.
    pub fn bot_user_id(&self) -> Option<UserId> {
        self.bot
    }

    /// Whether `message` mentions the bot: with its `@name`, or as a reply
    /// to one of its messages that pings it. Mentions through a role,
    /// `@everyone` or `@here` do not count.
    ///
    /// Discord fills in the text of a message that mentions the bot even
    /// without the `MESSAGE_CONTENT` intent, so a bot can answer mentions
    /// without that intent.
    ///
    /// ```ignore
    /// .on(async |message: MessageCreate, ctx: EventCtx| {
    ///     if ctx.is_mentioned(&message) && !message.author.is_bot() {
    ///         message.reply("Try `/help`.").await?;
    ///     }
    ///     Ok(())
    /// })
    /// ```
    // discord: developers/events/gateway.mdx, "Message Content Intent".
    pub fn is_mentioned(&self, message: &rda_model::gateway::MessageCreate) -> bool {
        self.bot.is_some_and(|bot| message.mentions_user(bot))
    }

    /// The REST client, for Discord calls the context has no helper for.
    ///
    /// The client is the raw transport layer: it knows nothing of the
    /// client that runs this handler. Messages sent with it directly
    /// (`channel.send(ctx.http(), ..)` or `ctx.http().api()`) skip the
    /// client's outgoing middleware and with it the client-wide
    /// `allowed_mentions` default, so they ping nobody unless the message
    /// itself allows it; and the helpers called with it skip the
    /// permission preflight. Pass the context to the helpers instead
    /// (`channel.send(&ctx, ..)`, see [`ext`](crate::ext)) to keep both.
    pub fn http(&self) -> &Http {
        &self.http
    }

    /// The shards this process runs, by number: whether each is ready and
    /// how fast Discord answers it (see [`shards`](crate::shards)). Empty
    /// when no gateway client runs this handler.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn shards(&self) -> Vec<crate::shards::ShardInfo> {
        crate::shards::list_from(self.states())
    }

    /// The time between the shard that received this event's last heartbeat and
    /// Discord's answer, the number a `/ping` command shows; the average of
    /// all shards when that one has none yet. `None` until the first answer, within about 41
    /// seconds of connecting, and when no gateway client runs this handler.
    #[cfg(all(feature = "gateway", not(target_arch = "wasm32")))]
    pub fn latency(&self) -> Option<Duration> {
        crate::shards::latency_at(self.states(), self.shard)
    }

    /// The shared values of the client.
    pub(crate) fn states(&self) -> &States {
        &self.states
    }

    /// The client's outgoing middleware; `None` when there are none.
    pub(crate) fn outgoing(&self) -> Option<&Chain<point::Outgoing>> {
        (!self.outgoing.is_empty()).then_some(&self.outgoing)
    }

    /// The shard that received the event.
    pub fn shard(&self) -> u32 {
        self.shard
    }

    /// Whether this event may have been handled before: it arrived again
    /// after a restart that resumed the session (see `rda::persist`), or,
    /// for a worker behind a broker, it was handed out before to a worker
    /// that did not finish it.
    ///
    /// After such a restart Discord repeats every event from the oldest
    /// one that was unfinished at the shutdown, so most repeated events
    /// *were* handled and some were not: `true` says "look before you do it
    /// again", not "skip this". The events that arrived while the bot was
    /// down come after them and are not repeats. Use
    /// [`once`](Self::once) to do something once in either case, and this
    /// method to skip what is only useful at the time, such as a greeting.
    ///
    /// Always `false` without saved sessions, and for the events the client
    /// makes itself, such as [`Shutdown`] and [`ShardDisconnected`]. A
    /// connection that breaks and resumes while the bot runs repeats
    /// nothing.
    ///
    /// ```ignore
    /// .on(async |message: MessageCreate, ctx: EventCtx| {
    ///     if message.content == "!ping" && !ctx.is_replay() {
    ///         message.reply("Pong").await?;
    ///     }
    ///     Ok(())
    /// })
    /// ```
    ///
    /// [`Shutdown`]: super::Shutdown
    /// [`ShardDisconnected`]: super::ShardDisconnected
    pub fn is_replay(&self) -> bool {
        self.replay
    }

    /// The cached custom model `M` of member `user` in guild `guild`: a
    /// slim member representation registered with
    /// [`CachePolicy::member_model`](rda_cache::CachePolicy::member_model).
    /// `None` with the cache off, when `M` was never registered, or when
    /// its member policy did not select the member.
    ///
    /// Lower-level equivalent: take `Arc<Cache>` as a parameter and call
    /// [`Cache::member_model`](rda_cache::Cache::member_model).
    #[cfg(feature = "cache")]
    pub fn member_model<M: rda_cache::CacheModel<rda_cache::CachedMember>>(
        &self,
        guild: rda_model::id::GuildId,
        user: rda_model::id::UserId,
    ) -> Option<Arc<M>> {
        crate::interaction::ctx::cache_from(&self.states)
            .ok()?
            .member_model::<M>(guild, user)
    }

    /// Waits for the first event of type `E` that `filter` accepts, for
    /// at most [`DEFAULT_WAIT`] or the [`timeout`](WaitFor::timeout) you
    /// set; `.await` gives `None` when the time runs out.
    ///
    /// ```ignore
    /// let answer = ctx
    ///     .wait_for(move |reply: &MessageCreate| reply.author.id == user)
    ///     .timeout(mins(1))
    ///     .await?;
    /// ```
    ///
    /// Waits see events before handlers do, so waiting for the next message
    /// of the handler's own channel works. Like handlers, a wait does not
    /// see the bot's own messages unless the client
    /// [includes them](crate::client::ClientBuilder::include_own_messages).
    ///
    /// While an event handler waits, its time limit stands still and the
    /// next events of its channel, server or member run. After the wait it
    /// goes on beside them, with its whole limit again. When the client
    /// stops, a handler that waits is dropped.
    ///
    /// The wait starts when `wait_for` is called, not at `.await`: events
    /// that arrived before the call are not seen, so call it before asking
    /// the user for an answer.
    ///
    /// # Errors
    ///
    /// At the `.await`: an error naming the missing intent when the
    /// client's intents deliver no `E` at all (for example a wait for
    /// [`GuildMemberAdd`] without `GUILD_MEMBERS`), which would otherwise
    /// only time out; and a capacity error when too many waits are open.
    ///
    /// [`DEFAULT_WAIT`]: super::DEFAULT_WAIT
    /// [`GuildMemberAdd`]: super::GuildMemberAdd
    pub fn wait_for<E, F>(&self, filter: F) -> WaitFor<E>
    where
        E: Event,
        F: Fn(&E) -> bool + Send + 'static,
    {
        wait_for(&self.states, filter)
    }

    /// Every command and subcommand the bot has, for a help text or a
    /// welcome message sent from an event handler:
    /// [`Ctx::commands`](crate::interaction::ctx::Ctx::commands) without a
    /// user, so names and descriptions are the ones without translation.
    /// Hidden and owner-only commands are included, marked as such.
    ///
    /// ```no_run
    /// use rda::event::{EventCtx, MessageCreate};
    /// use rda::prelude::*;
    ///
    /// async fn list(message: MessageCreate, ctx: EventCtx) -> Result {
    ///     if ctx.is_mentioned(&message) && !message.author.is_bot() {
    ///         let names: Vec<String> = ctx
    ///             .commands()
    ///             .into_iter()
    ///             .filter(|command| !command.hidden && !command.owners_only)
    ///             .map(|command| command.name)
    ///             .collect();
    ///         message.reply(names.join(", ")).await?;
    ///     }
    ///     Ok(())
    /// }
    /// ```
    pub fn commands(&self) -> Vec<crate::interaction::commands::CommandInfo> {
        crate::interaction::commands::commands_of(&self.states, None)
    }

    /// Waits for one click (or select choice) on `source`: a message the
    /// handler sent, a message ID or a custom ID. It is
    /// [`Ctx::wait_for_component`](crate::interaction::ctx::Ctx::wait_for_component)
    /// for event handlers: `.await` it for the click, `None` when nobody
    /// clicked in time.
    ///
    /// Nobody invoked an event handler, so anyone's click counts until
    /// [`user`](crate::interaction::collect::WaitForComponent::user) names
    /// who may click; `only_invoker` is an error here.
    ///
    /// The wait is gone when the bot restarts, and the buttons then answer
    /// nobody. For buttons that stay (a role menu, a ticket button), write a
    /// `#[component]` handler instead.
    ///
    /// ```no_run
    /// use rda::event::{EventCtx, GuildMemberAdd};
    /// use rda::prelude::*;
    ///
    /// async fn greet(member: GuildMemberAdd, ctx: EventCtx) -> Result {
    ///     let welcome = ChannelId::new(80351110224678912).unwrap();
    ///     let user = member.user.id;
    ///     let hello = Reply::new()
    ///         .content(format!("Welcome, {}!", user.mention()))
    ///         .component(Component::row([Button::success("I read the rules", "rules-read")]));
    ///     let sent = welcome.send(&ctx, hello).await?;
    ///     let click = ctx
    ///         .wait_for_component(&sent)
    ///         .user(user)
    ///         .timeout(mins(10))
    ///         .await?;
    ///     if let Some(click) = click {
    ///         click.reply("Thank you!").ephemeral().await?;
    ///     }
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// At the `.await`: an internal error when the bot runs without a
    /// gateway client, and a capacity error when too many waits are open.
    pub fn wait_for_component(
        &self,
        source: impl Into<crate::interaction::collect::ComponentSource>,
    ) -> crate::interaction::collect::WaitForComponent {
        use crate::interaction::collect;
        collect::WaitForComponent::registered(collect::register_in_event(
            &self.states,
            source.into(),
        ))
    }

    /// Collects clicks (and select choices) on `source` until a limit is
    /// reached:
    /// [`Ctx::collect_components`](crate::interaction::ctx::Ctx::collect_components)
    /// for event handlers. What
    /// [`wait_for_component`](Self::wait_for_component) says about users,
    /// restarts and errors is true here too; the errors surface at the
    /// `.await` or at
    /// [`stream`](crate::interaction::collect::CollectComponents::stream).
    pub fn collect_components(
        &self,
        source: impl Into<crate::interaction::collect::ComponentSource>,
    ) -> crate::interaction::collect::CollectComponents {
        use crate::interaction::collect;
        collect::CollectComponents::registered(collect::register_in_event(
            &self.states,
            source.into(),
        ))
    }

    /// The renderer of persistent Views for `guild`, the server the message
    /// is sent to (`None` for a direct message), with the client's signer,
    /// store and jobs:
    /// [`Ctx::persistent_views`](crate::interaction::ctx::Ctx::persistent_views)
    /// for event handlers. Use it for buttons that an event sends and that
    /// must work for hours or after a restart, when
    /// [`wait_for_component`](Self::wait_for_component) is too short-lived.
    ///
    /// Clicks go to the View type, which the client needs to know
    /// (`ClientBuilder::view`). They only work in `guild`, as the signed
    /// custom IDs name it.
    ///
    /// A View that takes its buttons away when it expires
    /// ([`REMOVE_ON_EXPIRY`](crate::interaction::persistent::PersistentView::REMOVE_ON_EXPIRY))
    /// also needs a call of
    /// [`expire_later`](crate::interaction::persistent::PersistentViews::expire_later)
    /// with the sent message.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    /// use serde::{Deserialize, Serialize};
    ///
    /// #[derive(Serialize, Deserialize)]
    /// struct Welcome {
    ///     waves: u32,
    /// }
    ///
    /// #[view(persistent)]
    /// impl Welcome {
    ///     fn render(&self, ui: &mut Ui<Self>) {
    ///         ui.content(format!("Somebody joined. Waves: {}", self.waves));
    ///         ui.button("Wave", Self::wave);
    ///     }
    ///
    ///     #[action]
    ///     async fn wave(&mut self, _ctx: ComponentCtx) -> Result {
    ///         self.waves += 1;
    ///         Ok(())
    ///     }
    /// }
    ///
    /// async fn greet(member: GuildMemberAdd, ctx: EventCtx) -> Result {
    ///     let channel = ChannelId::new(80351110224678912).unwrap();
    ///     let views = ctx.persistent_views(Some(member.guild_id))?;
    ///     // `None`: anyone may click.
    ///     let reply = views.render(&Welcome { waves: 0 }, None).await?;
    ///     channel.send(&ctx, reply).await?;
    ///     Ok(())
    /// }
    /// # let _ = Client::builder(Token::new("test.token").unwrap())
    /// #     .view::<Welcome>()
    /// #     .on(greet);
    /// ```
    ///
    /// # Errors
    ///
    /// An internal error when the client has no custom ID signer
    /// ([`ClientBuilder::custom_id_signer`](crate::client::ClientBuilder::custom_id_signer)),
    /// and before the first shard is ready, which gives the application ID;
    /// no event of a gateway precedes that.
    pub fn persistent_views(
        &self,
        guild: Option<rda_model::id::GuildId>,
    ) -> Result<crate::interaction::persistent::PersistentViews> {
        let application = self.application.ok_or_else(|| {
            Error::internal("persistent Views need the application ID, which `READY` gives")
        })?;
        crate::interaction::persistent::PersistentViews::from_parts(
            &self.states,
            application,
            guild,
        )
    }

    /// Collects every event of type `E` that `filter` accepts until a limit
    /// is reached: [`max`](Collect::max) events, the
    /// [`timeout`](Collect::timeout) (default [`DEFAULT_WAIT`]) or an
    /// [`idle`](Collect::idle) gap. Like [`wait_for`](Self::wait_for) it
    /// starts at the call, sees events before handlers, leaves out the
    /// bot's own messages, and does not count toward the handler's time
    /// limit.
    ///
    /// ```ignore
    /// let votes = ctx
    ///     .collect(move |reaction: &ReactionAdd| reaction.message_id == poll)
    ///     .max(10)
    ///     .timeout(mins(1))
    ///     .await?;
    /// ```
    ///
    /// # Errors
    ///
    /// At the `.await` (or [`stream`](Collect::stream)), as for
    /// [`wait_for`](Self::wait_for): the client's intents deliver no `E`,
    /// or too many waits are open.
    ///
    /// [`DEFAULT_WAIT`]: super::DEFAULT_WAIT
    pub fn collect<E, F>(&self, filter: F) -> Collect<E>
    where
        E: Event,
        F: Fn(&E) -> bool + Send + 'static,
    {
        collect(&self.states, filter)
    }

    /// Looks up who did what `event` reports, in the audit log: who kicked
    /// a member, banned a user, deleted a channel or changed a role. See
    /// [`AuditSubject`](audit::AuditSubject) for the events it works with,
    /// or pass an [`AuditQuery`](audit::AuditQuery) of your own.
    ///
    /// Discord sends the audit log entry as its own event, shortly before
    /// or after the event it explains. The client keeps the entries of the
    /// last [`RECENT_ENTRIES`](audit::RECENT_ENTRIES) and waits up to
    /// [`AUDIT_WAIT`](audit::AUDIT_WAIT) (change it with
    /// [`timeout`](audit::AuditFor::timeout)) for one that has not arrived
    /// yet. `None` means there is no entry: a member who left on their
    /// own, an action Discord does not log, or the bot lacks the View
    /// Audit Log permission in the guild (tell that apart with
    /// `audit_for(..).require_permission()`).
    ///
    /// When the same target was changed twice in a short time, the entry
    /// must fit the event: see [`AuditSubject`](audit::AuditSubject) for how
    /// that is told. For member updates it needs the old member, which the
    /// cache keeps only when its member policy says so; without it, two
    /// changes within [`AUDIT_WAIT`](audit::AUDIT_WAIT) can be mixed up.
    ///
    /// Needs the `GUILD_MODERATION` intent.
    ///
    /// ```ignore
    /// client.on(|left: GuildMemberRemove, ctx: EventCtx| async move {
    ///     if let Some(entry) = ctx.audit_for(&left).await? {
    ///         tracing::info!(moderator = ?entry.user_id, reason = ?entry.reason, "member kicked");
    ///     }
    ///     Ok(())
    /// })
    /// ```
    ///
    /// # Errors
    ///
    /// Awaiting it fails with an internal error outside a gateway client,
    /// without the intent, or when too many waits are open.
    pub fn audit_for<E: audit::AuditSubject>(&self, event: &E) -> audit::AuditFor {
        audit::AuditFor::new(&self.states, self.event, event)
    }

    /// Looks up the newest audit log entry of one of `actions` in `guild`,
    /// whatever it targets, like [`audit_for`](Self::audit_for): for actions
    /// whose entries name no target, such as members moved between voice
    /// channels or disconnected. Narrow it down with
    /// [`filter`](audit::AuditFor::filter), for example to the entry's
    /// `channel_id()`.
    ///
    /// Such an entry says who acted and how often, not on whom. Discord also
    /// merges quick repetitions into the first entry without another event,
    /// so `None` does not prove that nobody did it.
    ///
    /// Needs the `GUILD_MODERATION` intent.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::model::audit_log::AuditLogActionType;
    /// use rda::prelude::*;
    ///
    /// # async fn run(voice: VoiceStateUpdate, ctx: EventCtx) -> Result {
    /// if let (Some(guild), Some(moved)) = (voice.guild_id, voice.moved()) {
    ///     let entry = ctx
    ///         .audit_entry(guild, &[AuditLogActionType::MemberMove])
    ///         .filter(move |entry| entry.channel_id() == Some(moved.to))
    ///         .await?;
    ///     if let Some(moderator) = entry.and_then(|entry| entry.user_id) {
    ///         println!("probably moved by {}", moderator.mention());
    ///     }
    /// }
    /// # Ok(()) }
    /// ```
    ///
    /// # Errors
    ///
    /// As [`audit_for`](Self::audit_for).
    // discord: developers/resources/audit-log.mdx, "Audit Log Entry
    // Merging" and "Optional Audit Entry Info".
    pub fn audit_entry(
        &self,
        guild: rda_model::id::GuildId,
        actions: &'static [rda_model::audit_log::AuditLogActionType],
    ) -> audit::AuditFor {
        self.audit_for(&audit::AuditQuery::new(guild, actions))
    }

    /// The shared value of type `T`, provided with
    /// [`ClientBuilder::state`](crate::client::ClientBuilder::state).
    ///
    /// # Errors
    ///
    /// An internal error when no value of type `T` was provided.
    pub fn state<T: rda_base::rt::MaybeSend + rda_base::rt::MaybeSync + 'static>(
        &self,
    ) -> Result<State<T>> {
        self.states.get()
    }
}

impl fmt::Debug for EventCtx {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EventCtx")
            .field("shard", &self.shard)
            .finish_non_exhaustive()
    }
}

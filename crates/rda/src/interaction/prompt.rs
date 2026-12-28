//! Ready-made prompts: asking the user to confirm, and showing a list one
//! page at a time.
//!
//! Two patterns come up in almost every bot, and both take one call:
//!
//! - [`Ctx::confirm`] asks a yes/no question with two buttons and waits
//!   for the invoking user's answer;
//! - [`Ctx::paginate`] shows pages (embeds or whole replies) with buttons
//!   to move between them.
//!
//! ```no_run
//! use rda::prelude::*;
//!
//! /// Deletes the channel's recent messages
//! #[command]
//! async fn purge(ctx: Ctx) -> Result {
//!     if !ctx.confirm("Delete the last 50 messages?").danger().await? {
//!         return Ok(());
//!     }
//!     // ... delete them ...
//!     ctx.followup("Deleted.").ephemeral().await?;
//!     Ok(())
//! }
//!
//! /// Lists the rules
//! #[command]
//! async fn rules(ctx: Ctx) -> Result {
//!     let pages = vec![
//!         Embed::new().title("Rule 1").description("Be kind."),
//!         Embed::new().title("Rule 2").description("No spam."),
//!         Embed::new().title("Rule 3").description("Stay on topic."),
//!     ];
//!     ctx.paginate(pages).await?;
//!     Ok(())
//! }
//! ```
//!
//! Both are built on the component waits of [`collect`](super::collect):
//! they wait for clicks inside the handler, on the message they sent, so
//! no `#[component]` handler is needed and nothing outlives the handler.
//! Their buttons have custom IDs unique to the use (`rda:confirm:..` and
//! `rda:page:..`, with the interaction's or invoking message's ID), so two uses at the same time
//! never take each other's clicks, and clicks on other components of the
//! same message go on to the handlers as usual.
//!
//! Every click they take is answered: the invoking user's with an update
//! of the message, anyone else's with the ephemeral "This menu isn't
//! yours." note (key `rda-not-yours`). When a prompt ends (answered,
//! timed out, or the client shut down) its buttons are disabled or
//! removed, so nobody clicks a button that no longer does anything. That
//! also happens when the handler is dropped while it waits, by a
//! [`Timeout`](crate::middleware::Timeout) or a `select!`. After a crash the
//! buttons stay, and a click on them says "This menu expired.".
//!
//! The button labels are framework texts with `rda-confirm-` and
//! `rda-page-` keys (see [`texts`]), shown in English or German, or in
//! the user's language when the client's translations define them.
//!
//! # Limits
//!
//! - Both work for prefix commands too: the clicks on their message are
//!   interactions, answered as for a slash command. Only
//!   [`Confirm::in_place`] needs the use to be a component click.
//! - Both wait inside the handler. For an interaction they end before the
//!   handler's own time limit (14 minutes by default), whatever timeout is set. For a
//!   prefix command the time they wait does not count, and later messages
//!   in its channel do not wait for it.
//! - Each one open counts against the user's limit of open waits (16 by
//!   default). The wait is registered before the message is sent, so no
//!   click is too early.

use std::fmt;
use std::future::{Future, IntoFuture};
use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_gateway::waiter::{MAX_TIMEOUT, Subscription};
use rda_http::api::RichEmbed;
use rda_http::builders::Reply;
use rda_http::builders::component::{Button, Component};
use rda_http::builders::modal::{Form, MAX_TITLE_CHARS, TextInput};
use rda_model::id::UserId;

use super::IncomingInteraction;
use super::collect::{ComponentStream, Watch};
use super::component::ComponentCtx;
use super::ctx::Ctx;
use super::modal::ModalCtx;
use super::one_use::Taker;
use super::prefix::edits::Run;
use super::reply::{ReplyBuilder, ReplyHandle, ReplyKind};
use crate::error::{Error, Result};
use crate::ext::UserIdExt as _;
use crate::race::{Either, first};
use crate::sync::{SharedFn, TaskTracker};
use crate::texts::{self, Text, Translator, Value};

/// How long [`Ctx::confirm`] waits for an answer unless set with
/// [`Confirm::timeout`]: one minute.
pub const DEFAULT_CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

/// How long [`Ctx::paginate`] waits for the next click unless set with
/// [`Paginator::timeout`]: five minutes, counted again from every click.
pub const DEFAULT_PAGINATE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// How long before the handler's time limit a prompt stops waiting, so
/// that it can still disable its buttons.
const DEADLINE_MARGIN: Duration = Duration::from_secs(15);

const NOT_YOURS: &str = "This menu isn't yours.";

/// The answer to a [`Ctx::confirm`] question, from [`Confirm::answer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ConfirmAnswer {
    /// The user clicked the yes button.
    Yes,
    /// The user clicked the no button.
    No,
    /// Nobody answered within the timeout, or the client shut down first,
    /// or the prefix command that asked ran again after an edit.
    TimedOut,
}

impl ConfirmAnswer {
    /// Whether the user clicked yes; `false` for [`No`](Self::No) and
    /// [`TimedOut`](Self::TimedOut).
    pub fn is_yes(self) -> bool {
        self == Self::Yes
    }
}

/// A yes/no question to the invoking user, from [`Ctx::confirm`]. Set
/// options with its methods, then `.await` it for a `bool` (`true` only
/// for yes) or call [`answer`](Self::answer) to tell "no" and "no answer"
/// apart.
#[must_use = "a confirmation does nothing until it is awaited"]
pub struct Confirm<'a> {
    ctx: &'a Ctx,
    question: String,
    embed: Option<RichEmbed>,
    yes: Option<String>,
    no: Option<String>,
    danger: bool,
    timeout: Duration,
    ephemeral: Option<bool>,
    in_place: bool,
    user: UserId,
    in_dm: bool,
}

impl fmt::Debug for Confirm<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Confirm")
            .field("question", &self.question)
            .field("yes", &self.yes)
            .field("no", &self.no)
            .field("danger", &self.danger)
            .field("timeout", &self.timeout)
            .field("ephemeral", &self.ephemeral)
            .field("in_place", &self.in_place)
            .field("in_dm", &self.in_dm)
            .finish_non_exhaustive()
    }
}

/// How a confirmation's message looks.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfirmState {
    Open,
    Answered(ConfirmAnswer),
}

impl<'a> Confirm<'a> {
    fn new(ctx: &'a Ctx, question: String) -> Self {
        Self {
            ctx,
            question,
            embed: None,
            yes: None,
            no: None,
            danger: false,
            timeout: DEFAULT_CONFIRM_TIMEOUT,
            ephemeral: None,
            in_place: false,
            user: ctx.user_id(),
            in_dm: false,
        }
    }

    /// Asks `user` instead of the invoking user: only they can answer, and
    /// a mention of them in the question pings them. For an offer that
    /// somebody else has to accept, such as a trade or a duel.
    ///
    /// The question is public then, as an ephemeral one shows only to the
    /// invoking user; [`ephemeral`](Self::ephemeral) would hide it from the
    /// one who has to answer.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Challenges somebody to a duel
    /// #[command]
    /// async fn duel(ctx: Ctx, opponent: UserId) -> Result {
    ///     let question = format!("{}, do you accept?", opponent.mention());
    ///     let accepted = ctx.confirm(question).user(opponent).yes("Accept").await?;
    ///     ctx.followup(if accepted { "Let's go!" } else { "Another time." }).await?;
    ///     Ok(())
    /// }
    /// # let _ = duel;
    /// ```
    pub fn user(mut self, user: impl Into<UserId>) -> Self {
        self.user = user.into();
        self
    }

    /// Asks in a direct message, for a question that is nobody else's
    /// business or for a [`user`](Self::user) who may not look at the
    /// channel, such as an invitation. Say in the command's own answer that
    /// you asked them, before or after.
    ///
    /// Not everybody takes direct messages of the bot: the question fails
    /// then, with an error whose [`is_dm_closed`](Error::is_dm_closed) is
    /// true. [`ephemeral`](Self::ephemeral) and
    /// [`in_place`](Self::in_place) have no effect with this.
    ///
    /// Discord tells only shard 0 what happens in direct messages. In a bot
    /// whose shards are split between processes, the question fails at once
    /// in those without that shard, as nobody's answer would arrive there.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Invites somebody to your team
    /// #[command]
    /// async fn invite(ctx: Ctx, player: UserId) -> Result {
    ///     ctx.reply(format!("I asked {}.", player.mention())).await?;
    ///     let question = format!("{} invites you to a team. Join?", ctx.user().username);
    ///     if ctx.confirm(question).user(player).in_dm().timeout(mins(5)).await? {
    ///         ctx.followup(format!("{} is in!", player.mention())).await?;
    ///     }
    ///     Ok(())
    /// }
    /// # let _ = invite;
    /// ```
    pub fn in_dm(mut self) -> Self {
        self.in_dm = true;
        self
    }

    /// The label of the yes button, instead of the translated "Yes"
    /// (`rda-confirm-yes`). A label that names the action, such as
    /// "Ban", reads better than a bare "Yes". At most 80 characters.
    pub fn yes(mut self, label: impl Into<String>) -> Self {
        self.yes = Some(label.into());
        self
    }

    /// The label of the no button, instead of the translated "No"
    /// (`rda-confirm-no`). At most 80 characters.
    pub fn no(mut self, label: impl Into<String>) -> Self {
        self.no = Some(label.into());
        self
    }

    /// Makes the yes button red instead of green, for an action that
    /// destroys something (deleting, banning).
    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    /// How long to wait for the answer; default one minute
    /// ([`DEFAULT_CONFIRM_TIMEOUT`]). It is capped at 15 minutes and ends
    /// shortly before the handler's own time limit. A question nobody
    /// answers in time counts as "no".
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Shows the question only to the invoking user, as an interaction does
    /// anyway; to show it to everyone, use
    /// [`ephemeral_if(false)`](Self::ephemeral_if).
    ///
    /// When the command was already answered or deferred, the question is a
    /// followup with this visibility. A deferred "thinking..." answer is
    /// filled in instead when it has the same visibility; one with the other
    /// is removed and the question sent as a new message.
    ///
    /// A prefix command's question is a channel message, public by default;
    /// with this it follows
    /// [`PrefixConfig::ephemeral`](super::prefix::PrefixConfig::ephemeral)
    /// like any ephemeral answer.
    pub fn ephemeral(self) -> Self {
        self.ephemeral_if(true)
    }

    /// Shows the question only to the invoking user if `condition` is true
    /// and to everyone if it is false; see [`ephemeral`](Self::ephemeral).
    pub fn ephemeral_if(mut self, condition: bool) -> Self {
        self.ephemeral = Some(condition);
        self
    }

    /// Asks in place: the question replaces the message whose component
    /// was clicked, as the answer to that click, instead of arriving as a
    /// new message. Use it in a component handler, so that a "Delete"
    /// button turns into "Delete this? Yes / No" on the same message.
    ///
    /// The whole message is replaced: its text, embeds and components
    /// give way to the question (with the [embed](Self::embed), if set)
    /// and the two buttons, which are disabled once answered or timed out
    /// as usual. The message keeps its visibility, so
    /// [`ephemeral`](Self::ephemeral) has no effect. After the answer the
    /// handler can show the outcome on the same message with
    /// [`ComponentCtx::update`], or send a followup.
    ///
    /// It works when the click was not answered yet or was answered with
    /// an update or [`ComponentCtx::defer_update`]. The default stays a
    /// new message, because replacing a message removes what it showed.
    /// A message laid out with Components V2 cannot take a plain question
    /// in place; ask with a new message there.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// The "Clear" button under a list
    /// #[component("list:clear")]
    /// async fn clear(ctx: ComponentCtx) -> Result {
    ///     if ctx.confirm("Clear the whole list?").danger().in_place().await? {
    ///         // ... clear it ...
    ///         ctx.update(Reply::new().content("The list is empty.").replace_message())
    ///             .await?;
    ///     }
    ///     Ok(())
    /// }
    /// ```
    pub fn in_place(mut self) -> Self {
        self.in_place = true;
        self
    }

    /// Shows `embed` with the question, for example with the details of
    /// what is about to happen.
    pub fn embed(mut self, embed: impl Into<RichEmbed>) -> Self {
        self.embed = Some(embed.into());
        self
    }

    /// Asks the question and waits for the answer: [`ConfirmAnswer::Yes`],
    /// [`ConfirmAnswer::No`], or [`ConfirmAnswer::TimedOut`] when nobody answered in
    /// time or the client shut down.
    ///
    /// Only the invoking user (or the one given with [`user`](Self::user))
    /// can answer; anyone else who clicks gets an ephemeral "This menu isn't
    /// yours." note and the wait goes on. The click that answers is
    /// acknowledged with an update of the message, which keeps the question and shows the buttons disabled, the chosen
    /// one highlighted. When the time runs out the buttons are disabled
    /// too and a "No answer in time." note (`rda-confirm-timeout`) is added
    /// below the question.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::interaction::prompt::ConfirmAnswer;
    /// use rda::prelude::*;
    ///
    /// /// Resets the server's settings
    /// #[command]
    /// async fn reset(ctx: Ctx) -> Result {
    ///     let answer = ctx
    ///         .confirm("Reset every setting?")
    ///         .yes("Reset")
    ///         .no("Keep")
    ///         .danger()
    ///         .timeout(secs(30))
    ///         .answer()
    ///         .await?;
    ///     match answer {
    ///         ConfirmAnswer::Yes => ctx.followup("Settings reset.").await?,
    ///         ConfirmAnswer::No => ctx.followup("Nothing changed.").await?,
    ///         _ => ctx.followup("No answer; nothing changed.").await?,
    ///     };
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// [`ErrorKind::NeedsInteraction`](crate::error::ErrorKind::NeedsInteraction)
    /// with [`in_place`](Self::in_place) for a prefix command (it has no
    /// click to update); as for [`Ctx::reply`] when the question cannot
    /// be sent (such as a label over 80 characters), and with
    /// [`in_place`](Self::in_place) as for [`ComponentCtx::update`] (an
    /// interaction that is not a component click, or one answered with a
    /// "thinking..." defer); as for
    /// [`Ctx::collect_components`] outside a gateway client or with too
    /// many open waits (nothing is asked then); with
    /// [`in_dm`](Self::in_dm) as for
    /// [`UserIdExt::send`](crate::ext::UserIdExt::send).
    /// A failure to update the message after the answer or the timeout is
    /// logged, not returned: the answer is known by then.
    pub async fn answer(mut self) -> Result<ConfirmAnswer> {
        let ctx = self.ctx;
        self.in_place &= !self.in_dm;
        if self.in_place && ctx.interaction().is_none() {
            return Err(Error::needs_interaction());
        }
        let prefix = ctx.next_prompt("confirm");
        let yes_id = format!("{prefix}yes");
        let translator = translator(ctx);
        let looks = ConfirmLooks {
            yes: self
                .yes
                .unwrap_or_else(|| translator.show_key(texts::CONFIRM_YES, "Yes")),
            no: self
                .no
                .unwrap_or_else(|| translator.show_key(texts::CONFIRM_NO, "No")),
            timed_out: translator.show_key(texts::CONFIRM_TIMEOUT, "No answer in time."),
            yes_id: yes_id.clone(),
            no_id: format!("{prefix}no"),
            question: self.question,
            embed: self.embed,
            danger: self.danger,
            in_place: self.in_place,
            pinged: (self.user != ctx.user_id() && !self.in_dm).then_some(self.user),
        };
        // Before the buttons can be seen, so that no click is too early.
        let mut clicks = ctx.collect_components(prefix).stream()?;
        let open = looks.render(ConfirmState::Open);
        let handle = if self.in_place {
            ReplyBuilder::ctx(ctx, ReplyKind::Update, open).await?
        } else if self.in_dm {
            #[cfg(not(target_arch = "wasm32"))]
            if !crate::shards::hears_direct_messages(ctx.states()) {
                return Err(Error::setup(
                    "a question in a direct message needs shard 0, which another process runs: \
                     the answer would not arrive here",
                ));
            }
            let message = self.user.send(ctx, open).await?;
            ReplyHandle::channel(ctx.clone(), message)
        } else {
            let private = ctx.interaction().is_some() && looks.pinged.is_none();
            let ephemeral = self.ephemeral.unwrap_or(private);
            ctx.reply(open).ephemeral_if(ephemeral).await?
        };
        clicks.restart(limit(ctx, self.timeout));
        // On the clicked message the handler may write next, whatever
        // became of the question.
        let timed_out =
            (!self.in_place).then(|| looks.render(ConfirmState::Answered(ConfirmAnswer::TimedOut)));
        let mut open = Open::new(ctx, &handle, &clicks, timed_out);
        while let Some(click) = clicks.next().await {
            if click.user_id() != self.user {
                turn_away(click);
                continue;
            }
            let answer = if click.custom_id() == yes_id {
                ConfirmAnswer::Yes
            } else {
                ConfirmAnswer::No
            };
            open.last = None;
            if let Err(error) = click
                .update(looks.render(ConfirmState::Answered(answer)))
                .await
            {
                log_failure(&error, "could not update a confirmation after its answer");
            }
            return Ok(answer);
        }
        drop(clicks);
        open.last = Some(looks.render(ConfirmState::Answered(ConfirmAnswer::TimedOut)));
        open.finish().await;
        Ok(ConfirmAnswer::TimedOut)
    }
}

impl<'a> IntoFuture for Confirm<'a> {
    type Output = Result<bool>;
    type IntoFuture = BoxFuture<'a, Result<bool>>;

    /// Asks the question and waits for the answer: `true` when the user
    /// clicked yes, `false` when they clicked no, nobody answered in time
    /// or the client shut down. See [`Confirm::answer`] for the details.
    ///
    /// # Errors
    ///
    /// As for [`Confirm::answer`].
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move { Ok(self.answer().await?.is_yes()) })
    }
}

/// What a confirmation shows, fixed before it is sent.
struct ConfirmLooks {
    question: String,
    embed: Option<RichEmbed>,
    yes: String,
    no: String,
    timed_out: String,
    yes_id: String,
    no_id: String,
    danger: bool,
    /// Replaces the clicked message, so every render replaces all of it.
    in_place: bool,
    /// Who is asked, when it is not the invoking user.
    pinged: Option<UserId>,
}

impl ConfirmLooks {
    fn render(&self, state: ConfirmState) -> Reply {
        let open = state == ConfirmState::Open;
        let content = if state == ConfirmState::Answered(ConfirmAnswer::TimedOut) {
            if self.question.is_empty() {
                format!("*{}*", self.timed_out)
            } else {
                format!("{}\n*{}*", self.question, self.timed_out)
            }
        } else {
            self.question.clone()
        };
        let yes_lit = matches!(
            state,
            ConfirmState::Open | ConfirmState::Answered(ConfirmAnswer::Yes)
        );
        let yes = match (yes_lit, self.danger) {
            (true, true) => Button::danger(self.yes.as_str(), self.yes_id.as_str()),
            (true, false) => Button::success(self.yes.as_str(), self.yes_id.as_str()),
            (false, _) => Button::secondary(self.yes.as_str(), self.yes_id.as_str()),
        };
        let no = if state == ConfirmState::Answered(ConfirmAnswer::No) {
            Button::primary(self.no.as_str(), self.no_id.as_str())
        } else {
            Button::secondary(self.no.as_str(), self.no_id.as_str())
        };
        let mut reply = Reply::new().content(content);
        if let Some(embed) = &self.embed {
            reply = reply.embed(embed.clone());
        }
        if let Some(user) = self.pinged {
            reply = reply.ping(user.mention());
        }
        let reply = reply.component(Component::row([
            yes.disabled_if(!open),
            no.disabled_if(!open),
        ]));
        if self.in_place {
            reply.replace_message()
        } else {
            reply
        }
    }
}

/// Pages for [`Ctx::paginate`], and how they are shown.
///
/// Build it from the pages ([`new`](Self::new), or `From` a `Vec` of
/// embeds, strings or replies), or from a function that makes each page
/// when it is shown ([`lazy`](Self::lazy)), then set options:
///
/// ```no_run
/// use rda::interaction::prompt::Paginator;
/// use rda::prelude::*;
///
/// /// Lists the queue
/// #[command]
/// async fn queue(ctx: Ctx) -> Result {
///     let pages = (1..=4).map(|n| Embed::new().title(format!("Queue, part {n}")));
///     ctx.paginate(
///         Paginator::new(pages)
///             .timeout(mins(2))
///             .for_everyone()
///             .start_at(1),
///     )
///     .await?;
///     Ok(())
/// }
/// ```
#[must_use]
pub struct Paginator {
    pages: Pages,
    start: usize,
    timeout: Duration,
    only_invoker: bool,
    ephemeral: bool,
    jump: bool,
}

/// A page made when it is shown, by its index.
type PageFn = Arc<dyn SharedFn<usize, BoxFuture<'static, Result<Reply>>>>;

enum Pages {
    Ready(Vec<Reply>),
    Lazy { count: usize, page: PageFn },
}

impl fmt::Debug for Paginator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Paginator")
            .field("pages", &self.len())
            .field("lazy", &matches!(self.pages, Pages::Lazy { .. }))
            .field("start", &self.start)
            .field("timeout", &self.timeout)
            .field("only_invoker", &self.only_invoker)
            .field("ephemeral", &self.ephemeral)
            .field("jump", &self.jump)
            .finish()
    }
}

impl Paginator {
    fn with_pages(pages: Pages) -> Self {
        Self {
            pages,
            start: 0,
            timeout: DEFAULT_PAGINATE_TIMEOUT,
            only_invoker: true,
            ephemeral: false,
            jump: false,
        }
    }

    /// The pages `pages`, in order: anything that converts into a
    /// [`Reply`], such as an [`Embed`](rda_http::builders::Embed), a
    /// string, or a whole reply with text and several embeds.
    ///
    /// Each page replaces the message entirely when shown: text, embeds
    /// and components a page does not set are removed (see
    /// [`Reply::replace_message`]). A page may carry its own components
    /// besides the navigation row, as long as the message stays within
    /// Discord's five rows; their clicks go to the handlers as usual. When
    /// such a handler updates the message (`ctx.update(..)`) and nobody turns
    /// the page after that, the end of the pagination keeps what it wrote: it
    /// only removes the buttons, and not even those when the handler set
    /// components of its own. Pages
    /// with files are not a good fit (the files are sent again with each
    /// page): show images through embeds with URLs instead.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::prompt::Paginator;
    /// use rda::prelude::*;
    ///
    /// let paginator = Paginator::new(["One", "Two", "Three"]);
    /// assert_eq!(paginator.len(), 3);
    /// ```
    pub fn new<P: Into<Reply>>(pages: impl IntoIterator<Item = P>) -> Self {
        Self::with_pages(Pages::Ready(pages.into_iter().map(Into::into).collect()))
    }

    /// `count` pages, each made by `page` (called with the page's index,
    /// from 0) when it is shown, for lists too long or too costly to build
    /// up front, such as rows of a database read one page at a time.
    ///
    /// A page is made again every time it is shown. When `page` fails the
    /// pagination ends: the click is acknowledged, the buttons are removed
    /// and [`Ctx::paginate`] returns the error.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::prompt::Paginator;
    /// use rda::prelude::*;
    ///
    /// let paginator = Paginator::lazy(10, |index| async move {
    ///     Ok(Embed::new().title(format!("Page {}", index + 1)))
    /// });
    /// assert_eq!(paginator.len(), 10);
    /// ```
    pub fn lazy<F, Fut, P>(count: usize, page: F) -> Self
    where
        F: Fn(usize) -> Fut + MaybeSend + MaybeSync + 'static,
        Fut: Future<Output = Result<P>> + MaybeSend + 'static,
        P: Into<Reply>,
    {
        let page: PageFn = Arc::new(move |index| {
            let made = page(index);
            Box::pin(async move { made.await.map(Into::into) }) as BoxFuture<'static, Result<Reply>>
        });
        Self::with_pages(Pages::Lazy { count, page })
    }

    /// How long to wait for the next click before ending; default five
    /// minutes ([`DEFAULT_PAGINATE_TIMEOUT`]). The time starts again with
    /// every click on its buttons. Whatever the timeout, the pagination ends after
    /// 15 minutes, and shortly before the handler's own time limit.
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Lets everyone turn the pages. By default only the invoking user may,
    /// and others who click get an ephemeral "This menu isn't yours." note.
    pub fn for_everyone(mut self) -> Self {
        self.only_invoker = false;
        self
    }

    /// The page shown first, counted from 0; default 0. An index past the
    /// end shows the last page.
    pub fn start_at(mut self, index: usize) -> Self {
        self.start = index;
        self
    }

    /// Shows the message only to the invoking user; without this everyone
    /// sees it.
    pub fn ephemeral(self) -> Self {
        self.ephemeral_if(true)
    }

    /// Shows the message only to the invoking user if `condition` is true and
    /// to everyone if it is false; see [`ephemeral`](Self::ephemeral).
    pub fn ephemeral_if(mut self, condition: bool) -> Self {
        self.ephemeral = condition;
        self
    }

    /// Lets the "Page 2 of 10" button open a form that asks for the number of
    /// the page to go to. Worth it from about ten pages on. A number past the
    /// end goes to the last page.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::prompt::Paginator;
    ///
    /// let paginator = Paginator::new((1..=40).map(|page| format!("Page {page}"))).jump();
    /// # let _ = paginator;
    /// ```
    pub fn jump(mut self) -> Self {
        self.jump = true;
        self
    }

    /// How many pages there are.
    pub fn len(&self) -> usize {
        match &self.pages {
            Pages::Ready(pages) => pages.len(),
            Pages::Lazy { count, .. } => *count,
        }
    }

    /// Whether there are no pages ([`Ctx::paginate`] refuses those).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Page `index`, without the navigation row.
    async fn page(&self, index: usize) -> Result<Reply> {
        let page = match &self.pages {
            Pages::Ready(pages) => pages[index].clone(),
            Pages::Lazy { page, .. } => page(index).await?,
        };
        Ok(page)
    }
}

impl<P: Into<Reply>> From<Vec<P>> for Paginator {
    /// The pages of the vector, in order; see [`Paginator::new`].
    fn from(pages: Vec<P>) -> Self {
        Self::new(pages)
    }
}

/// Where a navigation button leads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Move {
    First,
    Previous,
    Next,
    Last,
}

impl Move {
    const ALL: [Self; 4] = [Self::First, Self::Previous, Self::Next, Self::Last];

    fn action(self) -> &'static str {
        match self {
            Self::First => "first",
            Self::Previous => "previous",
            Self::Next => "next",
            Self::Last => "last",
        }
    }

    fn target(self, current: usize, last: usize) -> usize {
        match self {
            Self::First => 0,
            Self::Previous => current.saturating_sub(1),
            Self::Next => (current + 1).min(last),
            Self::Last => last,
        }
    }
}

/// The navigation row's labels and custom IDs.
struct Navigation {
    prefix: String,
    first: String,
    previous: String,
    next: String,
    last: String,
    /// Whether the indicator opens the form for a page number.
    jump: bool,
    translator: Translator,
}

/// What the custom ID of the page indicator and of its form end with.
const INDICATOR: &str = "page";
/// The custom ID of the form's only field.
const PAGE_FIELD: &str = "page";

impl Navigation {
    /// The row for page `index` of `count`: first, previous, the disabled
    /// indicator, next, last.
    // discord: developers/components/reference.mdx, "Action Row": up to
    // five buttons in a row.
    fn row(&self, index: usize, count: usize) -> Component {
        let indicator = self.indicator(index, count);
        let at_start = index == 0;
        let at_end = index + 1 >= count;
        let id = |action: &str| format!("{}{action}", self.prefix);
        Component::row([
            Button::secondary(self.first.as_str(), id(Move::First.action()))
                .emoji("⏮️")
                .disabled_if(at_start),
            Button::primary(self.previous.as_str(), id(Move::Previous.action()))
                .emoji("◀️")
                .disabled_if(at_start),
            Button::secondary(indicator, id(INDICATOR)).disabled_if(!self.jump),
            Button::primary(self.next.as_str(), id(Move::Next.action()))
                .emoji("▶️")
                .disabled_if(at_end),
            Button::secondary(self.last.as_str(), id(Move::Last.action()))
                .emoji("⏭️")
                .disabled_if(at_end),
        ])
    }

    /// "Page 2 of 10".
    fn indicator(&self, index: usize, count: usize) -> String {
        let (page, pages) = (index + 1, count);
        self.translator.show(
            &Text {
                key: texts::PAGE_INDICATOR,
                args: vec![
                    (
                        "page",
                        Value::Number(u64::try_from(page).unwrap_or(u64::MAX)),
                    ),
                    (
                        "pages",
                        Value::Number(u64::try_from(pages).unwrap_or(u64::MAX)),
                    ),
                ],
            },
            || format!("Page {page} of {pages}"),
        )
    }

    /// The label of the form's field, also what someone who wrote something
    /// else is told.
    fn page_number(&self, pages: usize) -> String {
        self.translator.show(
            &Text {
                key: texts::PAGE_NUMBER,
                args: vec![(
                    "pages",
                    Value::Number(u64::try_from(pages).unwrap_or(u64::MAX)),
                )],
            },
            || format!("Page number (1 to {pages})"),
        )
    }

    /// The form that asks for a page number. A title and a label have at most
    /// 45 characters each, which a translation may not know.
    fn form(&self, index: usize, count: usize) -> Form {
        let cut = |text: String| rda_model::format::truncate(&text, MAX_TITLE_CHARS).into_owned();
        Form::new(self.form_id(), cut(self.indicator(index, count))).label(
            cut(self.page_number(count)),
            TextInput::short(PAGE_FIELD).max_length(9),
        )
    }

    fn form_id(&self) -> String {
        format!("{}{INDICATOR}", self.prefix)
    }

    /// The move a navigation custom ID names.
    fn parse(&self, custom_id: &str) -> Option<Move> {
        let action = custom_id.strip_prefix(self.prefix.as_str())?;
        Move::ALL.into_iter().find(|step| step.action() == action)
    }
}

/// What moves a paginated message on: a click on its buttons, or the form with
/// a page number.
enum Step {
    Click(ComponentCtx),
    Form(ModalCtx),
}

impl Step {
    fn user_id(&self) -> UserId {
        match self {
            Self::Click(click) => click.user_id(),
            Self::Form(form) => form.user_id(),
        }
    }

    /// Answers it without a change.
    async fn acknowledge(&self) {
        let answered = match self {
            Self::Click(click) => click.defer_update().await,
            Self::Form(form) => {
                let answered = form.interaction().responder.defer_update().await;
                answered.map_err(Error::from)
            }
        };
        if let Err(error) = answered {
            log_failure(
                &error,
                "could not acknowledge a click on a paginated message",
            );
        }
    }

    async fn update(&self, reply: Reply) -> Result {
        match self {
            Self::Click(click) => click.update(reply).await?,
            Self::Form(form) => form.update(reply).await?,
        };
        Ok(())
    }
}

/// The next step; `None` once nobody clicked for long enough.
async fn next_step(
    ctx: &Ctx,
    clicks: &mut ComponentStream,
    forms: Option<&mut Subscription<IncomingInteraction>>,
) -> Option<Step> {
    // The user has the whole time for each page, however long it took to
    // show it, and a form counts like a click.
    clicks.restart_idle();
    let Some(forms) = forms else {
        return clicks.next().await.map(Step::Click);
    };
    loop {
        match first(clicks.next(), forms.next()).await {
            Either::Left(click) => return click.map(Step::Click),
            Either::Right(Some(mut form)) => {
                Taker::of(ctx).hand_over(&mut form);
                match Ctx::new(form).and_then(ModalCtx::new) {
                    Ok(form) => return Some(Step::Form(form)),
                    Err(error) => log_failure(&error, "could not read the form for a page number"),
                }
            }
            // The wait for forms ended first; the one for clicks is about to.
            Either::Right(None) => return clicks.next().await.map(Step::Click),
        }
    }
}

/// Shows `paginator`'s pages; see [`Ctx::paginate`].
async fn paginate(ctx: &Ctx, paginator: Paginator) -> Result {
    let count = paginator.len();
    if count == 0 {
        return Err(Error::internal(
            "`paginate` needs at least one page; check for an empty list before calling it",
        ));
    }
    let last = count - 1;
    let mut index = paginator.start.min(last);
    let mut page = paginator.page(index).await?;
    if count == 1 {
        ctx.reply(page).ephemeral_if(paginator.ephemeral).await?;
        return Ok(());
    }
    let translator = translator(ctx);
    let navigation = Navigation {
        prefix: ctx.next_prompt("page"),
        first: translator.show_key(texts::PAGE_FIRST, "First"),
        previous: translator.show_key(texts::PAGE_PREVIOUS, "Back"),
        next: translator.show_key(texts::PAGE_NEXT, "Next"),
        last: translator.show_key(texts::PAGE_LAST, "Last"),
        jump: paginator.jump,
        translator,
    };
    // Before the buttons can be seen, so that no click is too early.
    let mut clicks = ctx
        .collect_components(navigation.prefix.clone())
        .idle(paginator.timeout)
        .stream()?;
    let mut forms = match paginator.jump {
        true => Some(super::collect::submissions(ctx, navigation.form_id())?),
        false => None,
    };
    let handle = ctx
        .reply(page.clone().component(navigation.row(index, count)))
        .ephemeral_if(paginator.ephemeral)
        .await?;
    clicks.restart(limit(ctx, MAX_TIMEOUT));
    let mut open = Open::new(ctx, &handle, &clicks, Some(page.clone().replace_message()));
    open.watch = handle
        .message_id()
        .and_then(|message| Watch::new(ctx, message));
    let invoker = ctx.user_id();
    let mut failure = None;
    // One step at a time: clicks that arrive meanwhile wait in the
    // collection and each moves on from the page the one before showed.
    while let Some(step) = next_step(ctx, &mut clicks, forms.as_mut()).await {
        if paginator.only_invoker && step.user_id() != invoker {
            if let Step::Click(click) = step {
                turn_away(click);
            }
            continue;
        }
        let target = match &step {
            Step::Click(click) if click.custom_id() == navigation.form_id() => {
                let form = navigation.form(index, count);
                if let Err(error) = click.show_modal(form).await {
                    log_failure(&error, "could not ask for the number of a page");
                }
                continue;
            }
            Step::Click(click) => navigation
                .parse(click.custom_id())
                .map_or(index, |step| step.target(index, last)),
            Step::Form(form) => {
                let written = form.text(PAGE_FIELD).unwrap_or_default();
                let Ok(page) = written.trim().parse::<usize>() else {
                    let hint = navigation.page_number(count);
                    if let Err(error) = form.reply(hint).ephemeral().await {
                        log_failure(&error, "could not answer a page number that is none");
                    }
                    continue;
                };
                page.saturating_sub(1).min(last)
            }
        };
        if target == index {
            // A stale button (a click queued behind another): nothing to
            // change, but the click still needs its answer.
            step.acknowledge().await;
            continue;
        }
        let next = match paginator.page(target).await {
            Ok(next) => next,
            Err(error) => {
                step.acknowledge().await;
                failure = Some(error);
                break;
            }
        };
        let mut shown = next.clone().replace_message();
        if next.attached_files().is_empty() && !page.attached_files().is_empty() {
            // Files stay in an edit that has none: the image of the page
            // before would stay under this one.
            shown = shown.clear_files();
        }
        match step
            .update(shown.component(navigation.row(target, count)))
            .await
        {
            Ok(()) => {
                index = target;
                page = next;
                open.last = Some(page.clone().replace_message());
                if let Some(watch) = &open.watch {
                    watch.forget();
                }
            }
            Err(error) => {
                let gone = is_gone(&error);
                log_failure(
                    &error,
                    "could not show the next page of a paginated message",
                );
                if gone {
                    open.last = None;
                    return Ok(());
                }
                break;
            }
        }
    }
    drop(forms);
    drop(clicks);
    open.finish().await;
    failure.map_or(Ok(()), Err)
}

impl Ctx {
    /// Asks the invoking user a yes/no question with two buttons and
    /// waits for the answer. `.await` it for `true` (yes) or `false` (no,
    /// or no answer within the timeout); set options on the returned
    /// [`Confirm`] first, or call [`Confirm::answer`] to tell "no" and "no
    /// answer" apart.
    ///
    /// The question is the command's answer, or a followup when the
    /// command was already answered; it is ephemeral by default
    /// ([`Confirm::ephemeral`]). In a component handler,
    /// [`Confirm::in_place`] asks on the clicked message instead. Only the invoking user can answer;
    /// others' clicks get an ephemeral "This menu isn't yours." note. It
    /// waits one minute by default ([`Confirm::timeout`]). After the
    /// answer or the timeout the buttons are disabled, so the message
    /// shows what was chosen.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Bans a member
    /// #[command(guild_only)]
    /// async fn ban(ctx: Ctx, #[option(desc = "Who to ban")] user: User) -> Result {
    ///     let question = format!("Ban {}?", user.username);
    ///     if !ctx.confirm(question).yes("Ban").no("Cancel").danger().await? {
    ///         ctx.followup("Nobody was banned.").ephemeral().await?;
    ///         return Ok(());
    ///     }
    ///     // ... ban them ...
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// At the `.await`: as for [`Confirm::answer`].
    pub fn confirm(&self, question: impl Into<String>) -> Confirm<'_> {
        Confirm::new(self, question.into())
    }

    /// Shows pages one at a time, with buttons to move between them:
    /// first, previous, a disabled "Page 1 of 3" indicator, next and last.
    /// It returns when the pagination ends: no click for the timeout (five
    /// minutes by default), 15 minutes in all, shortly before the
    /// handler's time limit, or at the client's shutdown. The buttons are
    /// removed then and the page shown stays.
    ///
    /// `pages` is a `Vec` of pages (embeds, strings or replies) or a
    /// [`Paginator`] with options or with pages made as they are shown. A
    /// single page is sent without buttons, and `paginate` returns at
    /// once.
    ///
    /// The message is the command's answer (or a followup when it was
    /// answered already), public unless [`Paginator::ephemeral`] says
    /// otherwise. Only the invoking user turns the pages, unless the
    /// paginator is [`for_everyone`](Paginator::for_everyone); others'
    /// clicks get an ephemeral "This menu isn't yours." note. Each click is answered with an
    /// update of the message, one at a time, so fast clicks move on page
    /// by page. When the message was deleted meanwhile, the pagination
    /// ends quietly; when Discord refuses an update, the failure is logged
    /// and the pagination ends.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Shows the leaderboard
    /// #[command]
    /// async fn leaderboard(ctx: Ctx) -> Result {
    ///     let names = ["Ada", "Grace", "Linus", "Margaret", "Ken", "Barbara"];
    ///     let pages: Vec<Embed> = names
    ///         .chunks(2)
    ///         .enumerate()
    ///         .map(|(page, chunk)| {
    ///             Embed::new()
    ///                 .title("Leaderboard")
    ///                 .description(chunk.join("\n"))
    ///                 .footer(format!("Part {}", page + 1))
    ///         })
    ///         .collect();
    ///     ctx.paginate(pages).await?;
    ///     Ok(())
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// An internal error for no pages at all; as for
    /// [`Ctx::reply`] when the first page cannot be sent (such as a page
    /// over Discord's limits, or six rows of components with the
    /// navigation row); as for [`Ctx::collect_components`] outside a
    /// gateway client or with too many open waits; and the error of a
    /// [lazy](Paginator::lazy) page that could not be made. Failures to
    /// update the message after it was sent are logged, not returned.
    pub async fn paginate(&self, pages: impl Into<Paginator>) -> Result {
        paginate(self, pages.into()).await
    }
}

/// The translator for texts shown to `ctx`'s user.
fn translator(ctx: &Ctx) -> Translator {
    match ctx.interaction() {
        Some(interaction) => Translator::new(&interaction.states, &interaction.payload),
        None => Translator::without_locale(ctx.states()),
    }
}

/// `wanted`, shortened so that the wait ends before the handler's time
/// limit, with time left to disable the buttons.
fn limit(ctx: &Ctx, wanted: Duration) -> Duration {
    let wanted = wanted.min(MAX_TIMEOUT);
    let Some((deadline, clock)) = handler_deadline(ctx) else {
        return wanted;
    };
    let left = deadline
        .saturating_duration_since(clock.mono())
        .saturating_sub(DEADLINE_MARGIN);
    wanted.min(left)
}

/// When `ctx`'s handler must be done, with the clock that tells; `None`
/// outside a worker and for a prefix command, whose limit does not count
/// the time it waits.
fn handler_deadline(ctx: &Ctx) -> Option<(rda_base::time::Mono, Arc<dyn rda_base::time::Clock>)> {
    let interaction = ctx.interaction()?;
    let (Some(deadline), Some(waiters)) = (&interaction.deadline, &interaction.waiters) else {
        return None;
    };
    Some((deadline.at, Arc::clone(waiters.clock())))
}

/// Turns someone else's click away in a task of its own: the prompt keeps
/// taking clicks, so many of them cannot fill its collection before the right
/// one comes.
fn turn_away(click: ComponentCtx) {
    let tracker = click.interaction().responder.tracker().clone();
    drop(super::background::spawn(&tracker, async move {
        not_yours(&click).await;
    }));
}

/// Answers someone else's click with the ephemeral "not yours" note.
async fn not_yours(click: &ComponentCtx) {
    let interaction = click.interaction();
    let text = Translator::new(&interaction.states, &interaction.payload)
        .show_key(texts::NOT_YOURS, NOT_YOURS);
    if let Err(error) = click.reply(text).ephemeral().await {
        log_failure(
            &error,
            "could not turn away a click on someone else's prompt",
        );
    }
}

/// A prompt on the screen. When it is dropped before it was
/// [finished](Self::finish), because the handler is, its buttons go in a task
/// of their own.
struct Open {
    handle: ReplyHandle,
    tracker: TaskTracker,
    run: Option<Run>,
    /// Who else writes on the message.
    watch: Option<Watch>,
    /// What the message shows once the prompt is over, if anything is left to
    /// do.
    last: Option<Reply>,
}

impl Open {
    fn new(ctx: &Ctx, handle: &ReplyHandle, clicks: &ComponentStream, last: Option<Reply>) -> Self {
        Self {
            handle: handle.clone(),
            tracker: ctx.tracker(),
            run: clicks.run().cloned(),
            watch: None,
            last,
        }
    }

    /// The last edit to make, once.
    fn take_last(&mut self) -> Option<Reply> {
        let last = self.last.take()?;
        if self.run.as_ref().is_some_and(Run::is_over) {
            // The message shows the answer of the next run.
            return None;
        }
        match self.watch.as_ref().and_then(Watch::updated) {
            None => Some(last),
            // A handler of the page's own components wrote on the message,
            // which now shows its result: only buttons are left to remove,
            // unless it set its own.
            Some(false) => Some(Reply::new().clear_components()),
            Some(true) => None,
        }
    }

    /// Takes the buttons away.
    async fn finish(mut self) {
        if let Some(last) = self.take_last() {
            finish(&self.handle, last).await;
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let Some(last) = self.take_last() else { return };
        #[cfg(not(target_arch = "wasm32"))]
        if tokio::runtime::Handle::try_current().is_err() {
            // The whole program is ending.
            return;
        }
        let handle = self.handle.clone();
        drop(super::background::spawn(&self.tracker, async move {
            finish(&handle, last).await;
        }));
    }
}

/// Edits the prompt's message one last time, to `reply` without the
/// prompt's buttons.
async fn finish(handle: &ReplyHandle, reply: Reply) {
    if let Err(error) = handle.edit(reply).await {
        log_failure(&error, "could not remove the buttons of a finished prompt");
        crate::observe::edit_skipped(handle.http(), &error);
    }
}

/// Whether `error` says the message is gone (deleted).
fn is_gone(error: &Error) -> bool {
    error.discord_code() == Some(rda_http::error::codes::UNKNOWN_MESSAGE)
}

/// Logs a failed request of a prompt: quietly when the message is gone
/// (someone deleted it, nothing to do), as a warning otherwise.
fn log_failure(error: &Error, what: &str) {
    if is_gone(error) {
        tracing::debug!(%error, "{what}: the message is gone");
    } else {
        tracing::warn!(%error, "{what}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paginator_takes_the_names_of_a_reply() {
        assert!(Paginator::new(["a"]).ephemeral_if(true).ephemeral);
        assert!(
            !Paginator::new(["a"])
                .ephemeral()
                .ephemeral_if(false)
                .ephemeral
        );
    }

    #[test]
    fn moves_stay_within_the_pages() {
        assert_eq!(Move::Previous.target(0, 3), 0);
        assert_eq!(Move::Next.target(3, 3), 3);
        assert_eq!(Move::Next.target(1, 3), 2);
        assert_eq!(Move::First.target(2, 3), 0);
        assert_eq!(Move::Last.target(0, 3), 3);
    }

    #[test]
    fn navigation_ids_parse_back() {
        let navigation = Navigation {
            prefix: "rda:page:7:".to_owned(),
            first: "First".to_owned(),
            previous: "Back".to_owned(),
            next: "Next".to_owned(),
            last: "Last".to_owned(),
            jump: false,
            translator: Translator::default(),
        };
        assert_eq!(navigation.parse("rda:page:7:next"), Some(Move::Next));
        assert_eq!(navigation.parse("rda:page:7:page"), None);
        assert_eq!(navigation.parse("rda:page:8:next"), None);
    }

    #[test]
    fn a_navigation_row_holds_five_buttons() {
        let navigation = Navigation {
            prefix: "rda:page:7:".to_owned(),
            first: "First".to_owned(),
            previous: "Back".to_owned(),
            next: "Next".to_owned(),
            last: "Last".to_owned(),
            jump: false,
            translator: Translator::default(),
        };
        let reply = Reply::new().content("x").component(navigation.row(0, 3));
        reply.validate().unwrap();
        let row = serde_json::to_value(navigation.row(0, 3)).unwrap();
        assert_eq!(row["components"].as_array().unwrap().len(), 5);
    }
}

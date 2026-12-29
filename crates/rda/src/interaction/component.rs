//! Routed components: buttons and selects whose clicks reach a handler by
//! their custom ID, also after a restart.
//!
//! `#[rda::component("vote:{poll}:{choice}")]` on an `async fn` makes a
//! [`Component`]: the template's static prefix routes the click, and its
//! placeholders are parsed back into the parameters of the same name. The
//! macro also generates `vote::id(poll, choice)`, which builds the custom
//! ID for a button:
//!
//! ```
//! use rda::interaction::component::ComponentCtx;
//! use rda_http::builders::component::Button;
//!
//! #[rda::component("vote:{poll}:{choice}")]
//! async fn vote(ctx: ComponentCtx, poll: u64, choice: u8) -> rda::Result {
//!     ctx.reply(format!("Vote {choice} counted in poll {poll}")).await?;
//!     Ok(())
//! }
//!
//! let yes = Button::primary("Yes", vote::id(7, 1));
//! # let _ = yes;
//! # fn routes(router: rda::interaction::router::Router) -> rda::interaction::router::Router {
//! router.register_component(vote)
//! # }
//! ```
//!
//! The longest possible custom ID is checked against Discord's limit of 100
//! characters when the bot is compiled. Placeholder types implement
//! [`IdSegment`]: integers, `bool` and IDs. A `String` placeholder has no
//! bound, so it must be the template's last placeholder and the macro needs
//! `unbounded`; Discord then rejects a message whose ID is too long.

use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

use rda_base::rt::{BoxFuture, MaybeSend, MaybeSync};
use rda_http::builders::Reply;
use rda_model::id::{Id, MessageId};
use rda_model::interaction::{ResolvedData, SelectValue, SelectValueError};
use rda_model::str::Str;

use super::IncomingInteraction;
use super::ctx::{Ctx, Entry, Extract};
use super::reply::{ReplyBuilder, ReplyKind};
use crate::error::{Error, Result};

/// A component's custom ID, built by the generated `id` function.
///
/// It converts into the custom ID parameter of the button and select
/// builders.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ComponentId(String);

impl ComponentId {
    /// Wraps a custom ID built from a template.
    pub fn new(custom_id: impl Into<String>) -> Self {
        Self(custom_id.into())
    }

    /// The custom ID text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ComponentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<ComponentId> for String {
    fn from(id: ComponentId) -> Self {
        id.0
    }
}

impl From<ComponentId> for Str {
    fn from(id: ComponentId) -> Self {
        Str::from(id.0)
    }
}

/// A value stored in a custom ID placeholder.
///
/// Implement it for your own types to use them in templates; keep the text
/// free of the template's separators and within `MAX_LEN` characters.
#[diagnostic::on_unimplemented(
    message = "`{Self}` can't be stored in a custom ID",
    label = "not usable as a placeholder",
    note = "placeholders are whole numbers, `bool`, IDs such as `UserId`, an `Option` of these, and \
            `String` (last, with `unbounded`); implement `IdSegment` for a type of your own"
)]
pub trait IdSegment: Sized {
    /// The most characters [`write`](Self::write) produces; the macro adds
    /// these up to check the template against Discord's limit.
    const MAX_LEN: usize;

    /// Appends the value to a custom ID.
    fn write(&self, out: &mut String);

    /// Reads the value back; `None` if the text is not one.
    fn parse(text: &str) -> Option<Self>;
}

macro_rules! integer_segment {
    ($($ty:ty => $len:expr),* $(,)?) => {$(
        impl IdSegment for $ty {
            const MAX_LEN: usize = $len;

            fn write(&self, out: &mut String) {
                use fmt::Write as _;
                let _ = write!(out, "{self}");
            }

            fn parse(text: &str) -> Option<Self> {
                text.parse().ok()
            }
        }
    )*};
}

integer_segment! {
    u8 => 3, u16 => 5, u32 => 10, u64 => 20,
    i8 => 4, i16 => 6, i32 => 11, i64 => 20,
}

impl IdSegment for bool {
    const MAX_LEN: usize = 1;

    fn write(&self, out: &mut String) {
        out.push(if *self { '1' } else { '0' });
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        }
    }
}

impl<M> IdSegment for Id<M> {
    // A snowflake is a u64: at most 20 digits.
    const MAX_LEN: usize = 20;

    fn write(&self, out: &mut String) {
        self.get().write(out);
    }

    fn parse(text: &str) -> Option<Self> {
        text.parse().ok()
    }
}

impl IdSegment for String {
    // Unbounded: the macro leaves it out of the length check.
    const MAX_LEN: usize = 0;

    fn write(&self, out: &mut String) {
        out.push_str(self);
    }

    fn parse(text: &str) -> Option<Self> {
        Some(text.to_owned())
    }
}

/// `None` is written as nothing: `page:{filter}` with `filter: Option<RoleId>`
/// gives `page:` or `page:123`. A value that is empty text itself, such as an
/// empty `String`, therefore reads back as `None`.
impl<T: IdSegment> IdSegment for Option<T> {
    const MAX_LEN: usize = T::MAX_LEN;

    fn write(&self, out: &mut String) {
        if let Some(value) = self {
            value.write(out);
        }
    }

    fn parse(text: &str) -> Option<Self> {
        if text.is_empty() {
            Some(None)
        } else {
            T::parse(text).map(Some)
        }
    }
}

/// Up to `N` IDs in one placeholder of a custom ID, such as the roles a menu
/// offers or the players of a game: `IdList<RoleId, 4>`.
///
/// Each ID takes 11 characters (instead of up to 20), so a custom ID, which
/// has at most 100, holds up to nine less its other text. The text is
/// letters and digits only, so any separator can follow it.
///
/// # Examples
///
/// ```
/// use rda::interaction::component::IdList;
/// use rda::prelude::*;
///
/// /// The "Get the roles" button of a message
/// #[component("roles:{roles}")]
/// async fn take(ctx: ComponentCtx, roles: IdList<RoleId, 4>) -> Result {
///     let guild = ctx.guild_id()?;
///     guild.add_roles(&ctx, ctx.user_id(), roles.iter().copied()).await?;
///     ctx.reply("Done.").ephemeral().await?;
///     Ok(())
/// }
/// # let _ = take;
/// ```
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IdList<T, const N: usize>(Vec<T>);

/// The digits of the IDs in an [`IdList`], in base 62.
const ID_DIGITS: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
/// How many digits every ID has: `u64::MAX` is below 62^11.
const ID_WIDTH: usize = 11;

impl<T, const N: usize> IdList<T, N> {
    /// The list of `ids`; `None` when there are more than `N`.
    pub fn new(ids: impl IntoIterator<Item = T>) -> Option<Self> {
        let ids: Vec<T> = ids.into_iter().collect();
        (ids.len() <= N).then_some(Self(ids))
    }

    /// The IDs.
    pub fn into_vec(self) -> Vec<T> {
        self.0
    }
}

impl<T, const N: usize> From<[T; N]> for IdList<T, N> {
    fn from(ids: [T; N]) -> Self {
        Self(Vec::from(ids))
    }
}

impl<T, const N: usize> Deref for IdList<T, N> {
    type Target = [T];

    fn deref(&self) -> &[T] {
        &self.0
    }
}

impl<M, const N: usize> IdSegment for IdList<Id<M>, N> {
    const MAX_LEN: usize = N * ID_WIDTH;

    fn write(&self, out: &mut String) {
        for id in &self.0 {
            let mut digits = [b'0'; ID_WIDTH];
            let mut left = id.get();
            for digit in digits.iter_mut().rev() {
                // Below 62, so the index is in range.
                *digit = ID_DIGITS[(left % 62) as usize];
                left /= 62;
            }
            out.extend(digits.map(char::from));
        }
    }

    fn parse(text: &str) -> Option<Self> {
        let (ids, rest) = text.as_bytes().as_chunks::<ID_WIDTH>();
        if !rest.is_empty() || ids.len() > N {
            return None;
        }
        let read = |digits: &[u8]| {
            digits.iter().try_fold(0u64, |id, digit| {
                let value = ID_DIGITS.iter().position(|known| known == digit)?;
                id.checked_mul(62)?.checked_add(u64::try_from(value).ok()?)
            })
        };
        ids.iter()
            .map(|digits| read(digits).and_then(Id::new))
            .collect::<Option<Vec<_>>>()
            .map(Self)
    }
}

/// A click handler routed by custom ID; generated by `#[rda::component]` or
/// built with [`ComponentBuilder`](super::builder::ComponentBuilder).
///
/// Handlers of submitted forms are a type of their own,
/// [`ModalHandler`](super::modal::ModalHandler): Discord sends the two
/// apart, so a handler registered as the wrong one would never run.
#[diagnostic::on_unimplemented(
    message = "`{Self}` is not a button or menu handler",
    label = "expected a `#[component]` function",
    note = "put `#[component(\"..\")]` on the function; several handlers go in as a tuple of up to 64, and \
            tuples nest. `#[modal]` functions belong in `.modals(..)`, commands in `.commands(..)`"
)]
pub trait Component: MaybeSend + MaybeSync + 'static {
    /// The static start of the custom IDs this component handles.
    fn prefix(&self) -> &'static str;

    /// Handles one click (or select).
    fn call(&self, interaction: IncomingInteraction) -> BoxFuture<'static, Result>;

    /// How its interactions are answered by default (the `defer` and
    /// `ephemeral` keys of `#[component]`); unset fields fall back to the
    /// worker settings.
    fn settings(&self) -> super::command::ResponseSettings {
        super::command::ResponseSettings::new()
    }

    /// Its own error handler and middleware (the `on_error` and
    /// `middleware` keys of `#[component]`), which apply inside those of its
    /// plugin and of the client. Default: an empty scope.
    fn scope(&self) -> super::scope::Scope {
        super::scope::Scope::new()
    }

    /// Names the shared values the handler cannot run without, for the
    /// warning when the bot is built. Not a public API.
    #[doc(hidden)]
    fn needs_states(&self, needs: &mut super::needs::StateNeeds) {
        let _ = needs;
    }
}

/// The error for a component whose custom ID a handler cannot read: it was
/// sent before the handler's template changed, or somebody made it up. The
/// user is told that the button is no longer valid; `what` goes to the log.
fn outdated(what: String) -> Error {
    tracing::debug!("{what}");
    Error::user_text(crate::texts::COMPONENT_INVALID, INVALID)
}

const INVALID: &str = "This button is no longer valid.";

/// The placeholder texts of `custom_id` for a template split into its
/// static `literals` (one more than the placeholders; the last may be
/// empty). The last placeholder takes the rest of the ID.
///
/// # Errors
///
/// A user [`Error`] when the ID does not have the template's shape.
pub(crate) fn split_custom_id<'a>(custom_id: &'a str, literals: &[&str]) -> Result<Vec<&'a str>> {
    let mismatch = || {
        outdated(format!(
            "custom ID `{custom_id}` does not match the component template"
        ))
    };
    let (first, rest) = literals.split_first().ok_or_else(mismatch)?;
    let mut text = custom_id.strip_prefix(first).ok_or_else(mismatch)?;
    let mut segments = Vec::with_capacity(rest.len());
    for (index, literal) in rest.iter().enumerate() {
        if index + 1 == rest.len() {
            segments.push(text.strip_suffix(literal).ok_or_else(mismatch)?);
            text = "";
        } else {
            let (segment, after) = split_segment(text, literal).ok_or_else(mismatch)?;
            segments.push(segment);
            text = after;
        }
    }
    if !text.is_empty() {
        return Err(mismatch());
    }
    Ok(segments)
}

/// `text` before and after the first `literal` that ends a placeholder. The
/// sign of a negative number is part of the number: `-5-3` is `-5` and `3`
/// for the template `{x}-{y}`.
fn split_segment<'a>(text: &'a str, literal: &str) -> Option<(&'a str, &'a str)> {
    let signed = text
        .strip_prefix('-')
        .filter(|number| number.starts_with(|c: char| c.is_ascii_digit()));
    if let Some(number) = signed
        && text.starts_with(literal)
        && let Some(at) = number.find(literal)
    {
        // The sign is one byte before the number.
        let (segment, rest) = text.split_at(at + 1);
        return Some((segment, &rest[literal.len()..]));
    }
    text.split_once(literal)
}

/// Parses placeholder `name` of a custom ID.
///
/// # Errors
///
/// A user [`Error`] when the text is not a `T`.
pub(crate) fn parse_segment<T: IdSegment>(text: &str, name: &str) -> Result<T> {
    T::parse(text).ok_or_else(|| {
        outdated(format!(
            "custom ID placeholder `{name}` has an unexpected value `{text}`"
        ))
    })
}

/// The context of a component click: a [`Ctx`] (it derefs to one) plus the
/// answers only components have.
#[derive(Clone, Debug)]
pub struct ComponentCtx {
    ctx: Ctx,
    /// The click; the same interaction `ctx` answers.
    interaction: Arc<IncomingInteraction>,
}

impl ComponentCtx {
    /// The context of the click `ctx` answers.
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

    /// The click itself: the raw interaction, for anything the other
    /// methods do not cover.
    pub fn interaction(&self) -> &IncomingInteraction {
        &self.interaction
    }

    /// The clicked component's custom ID.
    pub fn custom_id(&self) -> &str {
        self.interaction
            .core
            .custom_id
            .as_deref()
            .unwrap_or_default()
    }

    /// The clicked component's `id`: the number it has among the components
    /// of its message, the one the bot gave it (`Button::id` and its like)
    /// or the one Discord counted. With it a click can be matched to a
    /// component of [`message`](Self::message) without a custom ID of its
    /// own. `None` if Discord did not send it.
    // discord: developers/components/reference.mdx, "Anatomy of a
    // Component" ("Component Id").
    pub fn component_id(&self) -> Option<u32> {
        self.data()?.id
    }

    /// The typed data of the click: the custom ID, the component type,
    /// the values chosen in a select menu and the users, roles and
    /// channels they name. `None` only when Discord sent data RDA could
    /// not read at all.
    pub fn data(&self) -> Option<&rda_model::interaction::ComponentData> {
        self.interaction.data().as_component()
    }

    /// The message the component is on.
    pub fn message_id(&self) -> Option<MessageId> {
        self.interaction.core.message_id
    }

    /// The message the component is on, as it was when the user clicked: its
    /// text, embeds and components. Discord sends it with the interaction, so
    /// this makes no request and works for ephemeral messages too.
    ///
    /// `None` only when RDA could not read what Discord sent; the message's ID
    /// is then still in [`message_id`](Self::message_id).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// The "Approve" button under a request
    /// #[component("request:approve")]
    /// async fn approve(ctx: ComponentCtx) -> Result {
    ///     let title = ctx
    ///         .message()
    ///         .and_then(|message| message.embeds.first())
    ///         .and_then(|embed| embed.title.as_deref())
    ///         .unwrap_or("The request");
    ///     ctx.update(Reply::new().content(format!("{title}: approved.")).clear_components())
    ///         .await?;
    ///     Ok(())
    /// }
    /// ```
    pub fn message(&self) -> Option<&rda_model::message::Message> {
        self.interaction.message()
    }

    /// The button or menu that was used, as it was in the message: with the
    /// text of the button, or the options of the menu. `None` if Discord did
    /// not send the message in a form RDA can read.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::model::component::InteractiveComponent;
    /// use rda::prelude::*;
    ///
    /// /// Says which button it was
    /// #[component("color:{number}")]
    /// async fn color(ctx: ComponentCtx, number: u8) -> Result {
    ///     let label = match ctx.component() {
    ///         Some(InteractiveComponent::Button(button)) => button.label.as_deref(),
    ///         _ => None,
    ///     };
    ///     let text = match label {
    ///         Some(label) => format!("You chose {label}."),
    ///         None => format!("You chose color {number}."),
    ///     };
    ///     ctx.reply(text).await?;
    ///     Ok(())
    /// }
    /// ```
    pub fn component(&self) -> Option<rda_model::component::InteractiveComponent<'_>> {
        self.message()?.component(self.custom_id())
    }

    /// The labels of the options chosen in a menu of texts, in the order they
    /// were chosen. Discord sends only their values, which
    /// [`values`](Self::values) has. Empty for buttons and other menus.
    pub fn selected_labels(&self) -> Vec<&str> {
        use rda_model::component::InteractiveComponent;
        let (Some(InteractiveComponent::StringSelect(select)), Some(data)) =
            (self.component(), self.data())
        else {
            return Vec::new();
        };
        let option = |value: &rda_model::str::Str| {
            let mut options = select.options.iter();
            options.find(|option| option.value == *value)
        };
        let chosen = data.values.iter().filter_map(option);
        chosen.map(|option| &*option.label).collect()
    }

    /// Edits the message the component is on, as the answer to the click.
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

    /// Acknowledges the click without a visible answer; the message can be
    /// edited later with [`update`](Self::update).
    ///
    /// # Errors
    ///
    /// As for [`Responder::defer_update`](super::Responder::defer_update).
    pub async fn defer_update(&self) -> Result {
        Ok(self.interaction.responder.defer_update().await?)
    }

    /// Closes the View whose action this click runs: when the action
    /// returns without an error, the message is updated to the last render
    /// with its buttons and selects grayed out,
    /// and the View is gone. [`View::on_timeout`](super::view::View::on_timeout)
    /// does not run, and clicks still under way get "This menu expired.".
    ///
    /// An action may also delete the message, for a "Close" button.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when the click is not handled by an in-memory
    /// View. A persistent View has nothing to close: render it without
    /// components instead.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// struct Offer {
    ///     taken: bool,
    /// }
    ///
    /// #[view(timeout = secs(30), disable_on_timeout)]
    /// impl Offer {
    ///     fn render(&self, ui: &mut Ui<Self>) {
    ///         ui.content(if self.taken { "Taken!" } else { "Who wants it?" });
    ///         ui.button("Me", Self::take);
    ///     }
    ///
    ///     #[action]
    ///     async fn take(&mut self, ctx: ComponentCtx) -> Result {
    ///         self.taken = true;
    ///         ctx.close_view()
    ///     }
    /// }
    /// ```
    pub fn close_view(&self) -> Result {
        match &self.interaction.view_click {
            Some(click) if click.close() => Ok(()),
            Some(_) => Err(Error::internal(
                "a persistent View cannot be closed; render it without components instead",
            )),
            None => Err(Error::internal(
                "`close_view` works only in an action of a View",
            )),
        }
    }

    /// The values chosen in a select menu, parsed as `T`: the option
    /// values for a string select (a `#[derive(Choice)]` enum or `String`),
    /// IDs for user, role, mentionable and channel selects, or the chosen
    /// [`User`](rda_model::user::User),
    /// [`Member`](super::resolved::Member),
    /// [`GuildRole`](rda_model::guild::GuildRole) or
    /// [`ResolvedChannel`](super::resolved::ResolvedChannel) itself, which
    /// Discord sends along. Prefer a [`Selected<T>`] parameter.
    ///
    /// # Errors
    ///
    /// An internal [`Error`] when the interaction is not from a select
    /// menu or a value is not a `T`; a user error for a `Member` when the
    /// chosen user is not in the server.
    pub fn values<T: SelectValue>(&self) -> Result<Vec<T>> {
        select_values(&self.ctx)
    }

    /// The REST client, for Discord calls the context has no helper for
    /// (see [`Ctx::http`]).
    pub fn http(&self) -> crate::context::ContextHttp<'_> {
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

impl Deref for ComponentCtx {
    type Target = Ctx;

    fn deref(&self) -> &Ctx {
        &self.ctx
    }
}

// discord: developers/interactions/receiving-and-responding.mdx, "Message
// Component Data Structure": `values` (strings) is always present for
// select menus; option values for string selects, IDs for the others.
fn select_values<T: SelectValue>(ctx: &Ctx) -> Result<Vec<T>> {
    let data = ctx
        .interaction()
        .ok_or_else(Error::needs_interaction)?
        .data()
        .as_component()
        .filter(|data| data.is_select())
        .ok_or_else(|| Error::internal("the interaction is not from a select menu"))?;
    let values = data.values.iter();
    values.map(|text| chosen(text, &data.resolved)).collect()
}

/// The `text` chosen in a menu, whose object is in `resolved`, as a `T`.
pub(super) fn chosen<T: SelectValue>(text: &str, resolved: &ResolvedData) -> Result<T> {
    T::from_select(text, resolved).map_err(|error| match error {
        SelectValueError::NotAMember => Error::user_text(
            crate::texts::NOT_A_MEMBER,
            "This user is not in this server.",
        ),
        error => Error::internal(format!(
            "select value `{text}` cannot be read as a `{}`: {error}",
            std::any::type_name::<T>()
        )),
    })
}

/// The values of a select menu as `T`.
#[cfg(all(feature = "flows", not(target_arch = "wasm32")))]
pub(crate) fn parse_values<'a, T: std::str::FromStr>(
    values: impl Iterator<Item = &'a str>,
) -> Result<Vec<T>> {
    values
        .map(|text| {
            text.parse().map_err(|_| {
                Error::internal(format!(
                    "select value `{text}` is not a `{}`",
                    std::any::type_name::<T>()
                ))
            })
        })
        .collect()
}

/// The values chosen in a select menu, as a component parameter:
/// `Selected(roles): Selected<RoleId>`. See [`ComponentCtx::values`].
///
/// # Examples
///
/// The members themselves, which Discord sends along with their IDs:
///
/// ```
/// use rda::interaction::component::Selected;
/// use rda::interaction::resolved::Member;
/// use rda::prelude::*;
///
/// #[component("team")]
/// async fn team(ctx: ComponentCtx, Selected(members): Selected<Member>) -> Result {
///     let names: Vec<_> = members.iter().map(Member::display_name).collect();
///     ctx.reply(format!("The team: {}", names.join(", "))).await?;
///     Ok(())
/// }
/// # let _ = team;
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selected<T>(pub Vec<T>);

impl<T: SelectValue + MaybeSend> Extract for Selected<T> {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        select_values(ctx).map(Selected)
    }
}

/// The first value chosen in a select menu, as a component parameter, for
/// menus where the user picks one: `SelectedOne(color): SelectedOne<Color>`.
///
/// With nothing chosen, which a menu with `min_values(0)` allows, the
/// handler does not run and the user is asked to choose something (framework
/// text `rda-nothing-chosen`). Take `Option<SelectedOne<T>>` when an empty
/// choice means something, such as "none of these"; it is `None` then.
/// [`Selected`] gives all values.
///
/// # Examples
///
/// ```
/// use rda::prelude::*;
///
/// #[component("log-channel")]
/// async fn log_channel(ctx: ComponentCtx, chosen: Option<SelectedOne<ChannelId>>) -> Result {
///     let text = match chosen {
///         Some(SelectedOne(channel)) => format!("Logs go to {}.", channel.mention()),
///         None => "Logs are off.".to_owned(),
///     };
///     ctx.update(text).await?;
///     Ok(())
/// }
/// # let _ = log_channel;
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectedOne<T>(pub T);

impl<T: SelectValue + MaybeSend> Extract for SelectedOne<T> {
    async fn extract(ctx: &Ctx) -> Result<Self> {
        let first = select_values(ctx)?.into_iter().next();
        first.map(Self).ok_or_else(|| {
            Error::user_text(crate::texts::NOTHING_CHOSEN, "Choose something first.")
        })
    }
}

impl Entry for ComponentCtx {}

impl super::ctx::sealed::EntryImpl for ComponentCtx {
    fn from_ctx(ctx: Ctx) -> Result<Self> {
        Self::new(ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_ids_by_template() {
        assert_eq!(
            split_custom_id("vote:7:1", &["vote:", ":", ""]).unwrap(),
            ["7", "1"]
        );
        assert_eq!(
            split_custom_id("t:1:a:b", &["t:", ":", ""]).unwrap(),
            ["1", "a:b"]
        );
        assert_eq!(split_custom_id("p-3-x", &["p-", "-x"]).unwrap(), ["3"]);
        assert_eq!(
            split_custom_id("ping", &["ping"]).unwrap(),
            Vec::<&str>::new()
        );
        assert!(split_custom_id("pings", &["ping"]).is_err());
        assert!(split_custom_id("vote:7", &["vote:", ":", ""]).is_err());
        assert!(split_custom_id("p-3-y", &["p-", "-x"]).is_err());
    }

    #[test]
    fn an_id_list_reads_back_and_refuses_other_text() {
        type Users = IdList<Id<rda_model::id::marker::UserMarker>, 3>;
        let ids = [1, 80351110224678912, u64::MAX].map(|id| Id::new(id).unwrap());
        let list = Users::from(ids);
        let mut text = String::new();
        list.write(&mut text);
        assert_eq!(text.len(), Users::MAX_LEN);
        assert_eq!(Users::parse(&text), Some(list));
        assert_eq!(Users::parse(""), Users::new([]));
        // Too long, cut, zero, above `u64::MAX`, and no digit.
        let one = &text[..ID_WIDTH];
        let wrong = [
            one.repeat(4),
            text[1..].to_owned(),
            "0".repeat(11),
            "z".repeat(11),
            "-".repeat(11),
        ];
        for wrong in wrong {
            assert_eq!(Users::parse(&wrong), None, "{wrong}");
        }
        assert_eq!(Users::new([ids[0]; 4]), None);
    }

    #[test]
    fn segments_round_trip() {
        let mut out = String::new();
        u64::MAX.write(&mut out);
        assert_eq!(out.len(), u64::MAX_LEN);
        out.clear();
        i64::MIN.write(&mut out);
        assert_eq!(out.len(), i64::MAX_LEN);
        out.clear();
        i32::MIN.write(&mut out);
        assert_eq!(out.len(), i32::MAX_LEN);
        assert_eq!(bool::parse("1"), Some(true));
        out.clear();
        Some(7u8).write(&mut out);
        None::<u8>.write(&mut out);
        assert_eq!(out, "7");
        assert_eq!(Option::<u8>::parse("7"), Some(Some(7)));
        assert_eq!(Option::<u8>::parse(""), Some(None));
        assert_eq!(Option::<u8>::parse("x"), None, "a value it cannot be");
        assert!(parse_segment::<u8>("300", "choice").unwrap_err().is_user());
    }
    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig {
            failure_persistence: None,
            ..Default::default()
        })]

        #[test]
        fn an_id_gives_back_what_it_was_made_of(
            first in -20i64..20,
            second in proptest::prelude::any::<i64>(),
            yes in proptest::prelude::any::<bool>(),
            rest in "[-:a0-9]{0,6}",
            separators in proptest::array::uniform3(
                proptest::sample::select(vec![":", "-", "--", "-x", "|", "-5", "::"]),
            ),
        ) {
            let [a, b, c] = separators;
            let mut id = "p:".to_owned();
            first.write(&mut id);
            id.push_str(a);
            second.write(&mut id);
            id.push_str(b);
            yes.write(&mut id);
            id.push_str(c);
            rest.write(&mut id);
            let read = split_custom_id(&id, &["p:", a, b, c, ""]).unwrap();
            let expected = [first.to_string(), second.to_string(), u8::from(yes).to_string(), rest];
            proptest::prop_assert_eq!(read, expected, "{}", id);
        }
    }
}

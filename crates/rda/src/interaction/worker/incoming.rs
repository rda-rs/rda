//! An interaction as it arrived, before a handler is chosen.

use std::sync::Arc;

use rda_base::rt::{MaybeSend, MaybeSync};
#[cfg(feature = "gateway")]
use rda_gateway::waiter::Registry;
use rda_model::decode::{DecodeReport, Degradation};
use rda_model::guild::BasicGuildMember;
use rda_model::id::{ApplicationId, ChannelId, GuildId, InteractionId, MessageId, UserId};
use rda_model::interaction::{
    ApplicationCommandType, InteractionData, InteractionDetails, InteractionType, Parsed,
};
use rda_model::monetization::Entitlement;
use rda_model::permissions::Permissions;
use rda_model::raw::RawValue;
use rda_model::user::User;

use super::super::ctx::{State, States};
use super::super::resolved::Member;
use super::super::responder::Responder;
use super::super::view::Views;
use super::HandlerDeadline;

/// The fields every interaction has, read strictly before anything else so
/// that a field RDA cannot parse elsewhere in the payload never costs the
/// three-second window.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct InteractionCore {
    /// The interaction's ID.
    pub id: InteractionId,
    /// The application it belongs to.
    pub application_id: ApplicationId,
    /// Its type.
    pub kind: InteractionType,
    /// The command name (`data.name`), for commands and autocomplete.
    pub name: Option<String>,
    /// The kind of command (`data.type`: slash, user or message menu),
    /// for commands and autocomplete. A slash command and a context menu
    /// command may have the same [`name`](Self::name); this tells them
    /// apart.
    pub command_type: Option<ApplicationCommandType>,
    /// The developer-defined ID (`data.custom_id`), for components and
    /// modals.
    pub custom_id: Option<String>,
    /// The guild it happened in, if any.
    pub guild_id: Option<GuildId>,
    /// The channel it happened in: `channel_id`, else the `id` of the
    /// partial `channel`, else the channel of the component's message.
    /// `None` only for a PING.
    pub channel_id: Option<ChannelId>,
    /// The message a component is on (`message.id`), if any.
    pub message_id: Option<MessageId>,
    /// The user who triggered it: `member.user.id` in a guild, `user.id`
    /// elsewhere.
    pub user_id: Option<UserId>,
}

impl InteractionCore {
    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Object": id, application_id, type and token are always
    // present; data.name for commands, data.custom_id for components and
    // modals, message for components. "Application Command Data
    // Structure": data.type is the type of the invoked command.
    /// Reads the core and the token from an interaction payload; `None`
    /// when a required field (`id`, `application_id`, `type`, `token`) is
    /// missing or malformed.
    pub fn parse(payload: &RawValue) -> Option<(Self, String)> {
        fn id<M>(value: Option<&RawValue>) -> Option<rda_model::id::Id<M>> {
            value?.as_str()?.parse().ok()
        }
        let text = |value: Option<&RawValue>| value?.as_str().map(str::to_owned);
        let data = payload.get("data");
        let kind = InteractionType::from_value(payload.get("type")?.as_i64()?);
        let core = Self {
            id: id(payload.get("id"))?,
            application_id: id(payload.get("application_id"))?,
            kind,
            name: text(data.and_then(|data| data.get("name"))),
            command_type: match kind {
                InteractionType::ApplicationCommand
                | InteractionType::ApplicationCommandAutocomplete => data
                    .and_then(|data| data.get("type"))
                    .and_then(RawValue::as_i64)
                    .map(ApplicationCommandType::from_value),
                _ => None,
            },
            custom_id: text(data.and_then(|data| data.get("custom_id"))),
            guild_id: id(payload.get("guild_id")),
            // discord: change-log.mdx (2022): interactions carry a
            // partial `channel` with its `id`, and `channel_id` may be
            // deprecated; a component's message names its channel too.
            channel_id: id(payload.get("channel_id"))
                .or_else(|| id(payload.get("channel").and_then(|channel| channel.get("id"))))
                .or_else(|| {
                    id(payload
                        .get("message")
                        .and_then(|message| message.get("channel_id")))
                }),
            message_id: id(payload.get("message").and_then(|message| message.get("id"))),
            user_id: id(payload
                .get("member")
                .and_then(|member| member.get("user"))
                .or_else(|| payload.get("user"))
                .and_then(|user| user.get("id"))),
        };
        let token = payload.get("token")?.as_str()?.to_owned();
        Some((core, token))
    }
}

/// One received interaction, handed to an [`InteractionHandler`].
///
/// It is read in two stages. The [`core`](Self::core) is read strictly
/// first and is all routing needs; the [`data`](Self::data), the
/// [`details`](Self::details) and the
/// [`entitlements`](Self::entitlements) are read afterwards part by part,
/// and a part RDA cannot read is kept as
/// [`Parsed::Unparsed`](rda_model::interaction::Parsed::Unparsed) or left
/// `None` (and counted in [`WorkerStats::parse_partial`]) instead of
/// failing the interaction, so the handler always runs and can answer in
/// time. What was tolerated is also added to the REST client's metrics
/// sink, if it has one, as
/// `rda_model_missing_field_total{type,field}` and
/// `rda_model_elements_degraded_total{type,reason}`, like the drift of
/// every other payload (see
/// [`InteractionData::parse_reported`](rda_model::interaction::InteractionData::parse_reported)).
///
/// Cloning it shares the [`Responder`]: every clone answers the same
/// interaction.
///
/// This is the framework's live interaction, which can be answered; the
/// plain data object Discord sends is
/// [`rda_model::interaction::Interaction`], and the parts of it are
/// reached through [`core`](Self::core), [`data`](Self::data) and
/// [`details`](Self::details).
///
/// [`InteractionHandler`]: super::InteractionHandler
/// [`WorkerStats::parse_partial`]: super::WorkerStats::parse_partial
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct IncomingInteraction {
    /// The shard that received it.
    pub shard: u32,
    /// Its core fields.
    pub core: InteractionCore,
    /// The whole payload.
    pub payload: RawValue,
    /// What the second stage read; one allocation shared by the clones.
    pub(crate) parts: Arc<Parts>,
    /// Answers it.
    pub responder: Responder,
    /// Shared values from the router.
    pub(crate) states: States,
    /// The collectors' registry, for awaiting a modal or a click from the
    /// handler.
    #[cfg(feature = "gateway")]
    pub(crate) waiters: Option<Registry<IncomingInteraction>>,
    /// The open in-memory Views, for opening one from the handler.
    pub(crate) views: Option<Views>,
    /// Shared with the View whose action handles this click.
    pub(crate) view_click: Option<Arc<crate::interaction::view_click::ViewClick>>,
    /// When the handler must be done; `None` outside a worker.
    pub(crate) deadline: Option<Arc<HandlerDeadline>>,
    /// The route it went to, once the router chose it.
    pub(crate) origin: Option<Arc<crate::interaction::router::RouteOrigin>>,
    /// The route of the handler whose wait took it, for the Views it opens.
    pub(crate) opener: Option<Arc<crate::interaction::router::RouteOrigin>>,
    /// What every context of this use shares.
    pub(crate) this_use: Arc<crate::interaction::one_use::OneUse>,
}

impl IncomingInteraction {
    /// The typed data of the interaction: the command and its options,
    /// the component and the values chosen, or the submitted modal, with
    /// the resolved objects. Parts RDA could not read are
    /// [`Parsed::Unparsed`](rda_model::interaction::Parsed::Unparsed);
    /// the raw [`payload`](Self::payload) still holds them as sent.
    pub fn data(&self) -> &InteractionData {
        &self.parts.data
    }

    /// The command it uses with its subcommands, `tag add`; `None` for
    /// what is no command.
    pub(crate) fn command_path(&self) -> Option<std::borrow::Cow<'_, str>> {
        let name = self.core.name.as_deref()?;
        let path = self
            .data()
            .as_command()
            .map(|data| data.subcommand_path())
            .unwrap_or_default();
        if path.is_empty() {
            return Some(name.into());
        }
        Some(format!("{name} {}", path.join(" ")).into())
    }

    /// A copy of this interaction whose data reads as `data`, for reading
    /// a recorded submission with the same code as a live one.
    #[cfg(feature = "flows")]
    pub(crate) fn with_data(&self, data: InteractionData) -> Self {
        let mut copy = self.clone();
        copy.parts = Arc::new(Parts {
            data,
            details: self.parts.details.clone(),
            invoker: self.parts.invoker.clone(),
            entitlements: self.parts.entitlements.clone(),
            message: std::sync::OnceLock::new(),
        });
        copy
    }

    /// The typed top-level fields besides the core and the data: the
    /// user's and the server's language, the app's permissions where the
    /// interaction came from, its context and the installations that
    /// authorized it. A field RDA could not read is `None` there; the raw
    /// [`payload`](Self::payload) still holds it as sent.
    pub fn details(&self) -> &InteractionDetails {
        &self.parts.details
    }

    /// The invoking user's entitlements to the app's SKUs, as Discord
    /// listed them with the interaction (for monetized apps); empty when
    /// Discord sent none. An entitlement RDA could not read is
    /// [`Parsed::Unparsed`].
    pub fn entitlements(&self) -> &[Parsed<Entitlement>] {
        &self.parts.entitlements
    }

    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Interaction Structure": `message` is the message the component was
    // attached to, or for a modal the one of the component that opened it.
    /// The message of the clicked component, or of the component that
    /// opened the submitted form, as it was when the user clicked. Discord
    /// sends it along, so reading it makes no request, needs no permission
    /// and works for ephemeral messages.
    ///
    /// `None` for commands, for a form a command opened, and for a message
    /// RDA could not read (the raw [`payload`](Self::payload) still has it).
    /// It is read on the first call.
    pub fn message(&self) -> Option<&rda_model::message::Message> {
        self.parts
            .message
            .get_or_init(|| {
                let raw = self.payload.get("message").filter(|raw| !raw.is_null())?;
                match raw.to_typed() {
                    Ok(message) => Some(Box::new(message)),
                    Err(error) => {
                        tracing::debug!(%error, "the interaction's message could not be read");
                        None
                    }
                }
            })
            .as_deref()
    }

    /// The user who triggered the interaction, as Discord sent it: the
    /// user of `member` in a guild, `user` in a DM. Reading it makes no
    /// request.
    ///
    /// `None` only for a PING, which has no user. When Discord's user
    /// object could not be read, this is a user with only the
    /// [`id`](User::id) set (the other fields empty), so the ID is always
    /// right.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::IncomingInteraction;
    ///
    /// fn who(interaction: &IncomingInteraction) -> String {
    ///     interaction
    ///         .user()
    ///         .map_or_else(|| "nobody".to_owned(), |user| user.username.to_string())
    /// }
    /// ```
    pub fn user(&self) -> Option<&User> {
        self.parts.invoker.as_deref().map(|invoker| &invoker.user)
    }

    /// The server membership of the user who triggered the interaction,
    /// as Discord sent it with the interaction: nickname, roles, join
    /// date, and the member's permissions in the channel it came from
    /// (overwrites included). Reading it makes no request.
    ///
    /// `None` outside a server, and when Discord's member object could
    /// not be read (the raw [`payload`](Self::payload) still holds it).
    pub fn member(&self) -> Option<&Member> {
        self.parts.invoker.as_deref()?.member.as_ref()
    }

    /// The invoking user and member, shared, for [`Ctx`](crate::interaction::ctx::Ctx).
    pub(crate) fn invoker(&self) -> Option<&Arc<Invoker>> {
        self.parts.invoker.as_ref()
    }

    /// The shared value of type `T`, provided with
    /// [`Router::state`](crate::interaction::router::Router::state).
    ///
    /// # Errors
    ///
    /// An internal [`Error`](crate::error::Error) when no value of type
    /// `T` was provided.
    pub fn state<T: MaybeSend + MaybeSync + 'static>(&self) -> crate::error::Result<State<T>> {
        self.states.get()
    }
}

/// The parts of an interaction read in the second stage.
#[derive(Debug)]
pub(crate) struct Parts {
    /// The typed `data`.
    pub(crate) data: InteractionData,
    /// The typed top-level fields.
    pub(crate) details: InteractionDetails,
    /// The typed `entitlements`.
    pub(crate) entitlements: Vec<Parsed<Entitlement>>,
    /// The invoking user and member; `None` for a PING.
    pub(crate) invoker: Option<Arc<Invoker>>,
    /// The typed `message`, read when a handler first asks for it.
    pub(crate) message: std::sync::OnceLock<Option<Box<rda_model::message::Message>>>,
}

/// Who used an interaction or a prefix command: the user, and their
/// membership when it happened in a server.
#[derive(Debug)]
pub(crate) struct Invoker {
    /// The user.
    pub(crate) user: User,
    /// The membership, in a server and when it could be read.
    pub(crate) member: Option<Member>,
    /// The cooldowns this use of a command was counted against, for
    /// [`Ctx::reset_cooldowns`](crate::interaction::ctx::Ctx::reset_cooldowns).
    pub(crate) cooldowns: std::sync::Mutex<Vec<Arc<crate::interaction::cooldown::Cooldown>>>,
    /// The values middleware, checks and handlers stored for this use;
    /// here because every context of the use shares its invoker.
    pub(crate) extensions: crate::interaction::extension::Extensions,
    /// How many confirmations and paginators were shown, to tell their
    /// buttons apart.
    #[cfg(feature = "gateway")]
    pub(crate) prompts: std::sync::atomic::AtomicU32,
}

impl Invoker {
    /// A user with only `id` set, for a user object that could not be
    /// read; `None` if even that fails.
    pub(crate) fn bare_user(id: UserId) -> Option<User> {
        let mut json = format!(r#"{{"id":"{id}"}}"#).into_bytes();
        rda_model::json::from_slice(&mut json).ok()
    }
}

// discord: developers/interactions/receiving-and-responding.mdx,
// "Interaction Structure": `member` (guild member data for the invoking
// user, including permissions) in a guild, `user` in a DM.
/// Reads who triggered an interaction from `payload`, given the user ID the
/// core read (`None` for a PING): the invoker, and how many parts could
/// not be read. A user object that cannot be read becomes a user with only
/// the ID; a member that cannot be read is left out. Both are noted in
/// `report` as missing fields of the interaction.
pub(super) fn read_invoker(
    payload: &RawValue,
    user_id: Option<UserId>,
    guild_id: Option<GuildId>,
    report: &mut DecodeReport,
) -> (Option<Arc<Invoker>>, usize) {
    let Some(user_id) = user_id else {
        return (None, 0);
    };
    let mut unparsed = 0;
    let raw_member = payload.get("member").filter(|member| !member.is_null());
    let raw_user = raw_member
        .and_then(|member| member.get("user"))
        .or_else(|| payload.get("user"));
    let user = match raw_user.map(RawValue::to_typed::<User>) {
        Some(Ok(user)) if user.id == user_id => user,
        _ => {
            unparsed += 1;
            report.note(Degradation::missing_field("Interaction", "user"));
            match Invoker::bare_user(user_id) {
                Some(user) => user,
                None => return (None, unparsed),
            }
        }
    };
    let member = raw_member.and_then(|raw| {
        // discord: developers/topics/permissions.mdx, "Permissions": bit
        // sets are serialized as strings.
        let permissions = raw
            .get("permissions")
            .and_then(RawValue::as_str)
            .and_then(|bits| bits.parse::<u128>().ok())
            .map(Permissions::from_bits_retain);
        match guild_id.zip(raw.to_typed::<BasicGuildMember>().ok()) {
            Some((guild_id, member)) => Some(Member {
                guild_id,
                user: user.clone(),
                member,
                permissions,
            }),
            None => {
                unparsed += 1;
                report.note(Degradation::missing_field("Interaction", "member"));
                None
            }
        }
    });
    (
        Some(Arc::new(Invoker {
            user,
            member,
            cooldowns: std::sync::Mutex::default(),
            extensions: crate::interaction::extension::Extensions::default(),
            #[cfg(feature = "gateway")]
            prompts: std::sync::atomic::AtomicU32::default(),
        })),
        unparsed,
    )
}

// discord: developers/interactions/receiving-and-responding.mdx,
// "Interaction Structure": `entitlements` is an array of entitlement
// objects.
/// Reads an interaction's `entitlements` one by one, keeping those RDA
/// cannot read as [`Parsed::Unparsed`]; returns them and how many parts
/// could not be read (one for a value that is not a list). Each is noted
/// in `report`: an entitlement as a dropped element, a value that is not a
/// list as a missing field of the interaction.
pub(super) fn read_entitlements(
    value: Option<&RawValue>,
    report: &mut DecodeReport,
) -> (Vec<Parsed<Entitlement>>, usize) {
    let items = match value {
        None | Some(RawValue::Null) => return (Vec::new(), 0),
        Some(RawValue::Array(items)) => items,
        Some(_) => {
            report.note(Degradation::missing_field("Interaction", "entitlements"));
            return (Vec::new(), 1);
        }
    };
    let mut unparsed = 0;
    let entitlements = items
        .iter()
        .map(|item| match item.to_typed() {
            Ok(entitlement) => Parsed::Value(entitlement),
            Err(_) => {
                unparsed += 1;
                report.note(Degradation::dropped_element("Entitlement"));
                Parsed::Unparsed(item.clone())
            }
        })
        .collect();
    (entitlements, unparsed)
}

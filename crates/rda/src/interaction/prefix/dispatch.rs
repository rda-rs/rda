//! Finding and running the prefix command a message invokes.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rda_base::rt::BoxFuture;
use rda_http::builders::Reply;
use rda_model::gateway::MessageCreate;
use rda_model::id::UserId;
use rda_model::message::MessageType;
use rda_model::permissions::Permissions;
use rda_model::utils::args::find_trigger;

use super::overwrites::Overwrites;
use super::{MessageSource, PrefixConfig, PrefixSpec};
use crate::error::{Error, ErrorKind, Result};
#[cfg(feature = "gateway")]
use crate::event::EventCtx;
use crate::interaction::command::{Owners, RequiredPermissions};
use crate::interaction::ctx::{Ctx, GUILD_ONLY};
use crate::interaction::router::{ErrorHandler, ErrorSource, Router, run_error_handlers};
use crate::interaction::scope::Scope;
use crate::messages::{self, Text, Translator, Value};
use crate::middleware::{Chain, point};
use crate::sync::SharedFn;
use crate::unwind::CatchUnwind;

type Call = Box<dyn SharedFn<Ctx, BoxFuture<'static, Result>>>;

/// A registered prefix command.
pub(crate) struct PrefixRoute {
    pub(crate) spec: PrefixSpec,
    /// The command's own permissions.
    pub(crate) permissions: RequiredPermissions,
    /// Whether the command answers ephemerally by default.
    pub(crate) ephemeral: bool,
    /// The command's own scope: its `on_error` and `middleware`.
    pub(crate) scope: Scope,
    /// The plugin scope the command was registered in.
    pub(crate) plugin: Option<usize>,
    pub(crate) call: Call,
}

/// A prefix route with what applies to its uses, resolved once when the
/// client is built: the same middleware and error handlers as its slash
/// uses.
struct Resolved {
    route: Arc<PrefixRoute>,
    /// The command middleware: global, then the plugins', then the
    /// command's own.
    middleware: Chain<point::Command>,
    /// The outgoing middleware its answers pass, in the same order;
    /// `None` when there are none.
    outgoing: Option<Chain<point::Outgoing>>,
    /// The error handlers: the command's, the plugins' (innermost first)
    /// and the global one.
    error_handlers: Vec<Arc<dyn ErrorHandler>>,
}

/// Turns messages into prefix command uses.
pub(crate) struct PrefixDispatch {
    config: PrefixConfig,
    /// The routes by name and alias, lowercase when matching ignores case.
    routes: HashMap<String, Arc<Resolved>>,
    /// The bot's user ID, learned from `READY`; 0 until then.
    bot_id: Arc<AtomicU64>,
    /// The servers' command permission overwrites; `None` when
    /// [`PrefixConfig::command_permissions`] is off.
    overwrites: Option<Arc<Overwrites>>,
}

impl PrefixDispatch {
    /// The dispatch for the prefix commands of `router`; names that
    /// cannot be typed and names used twice go to `problems`.
    pub(crate) fn new(config: PrefixConfig, router: &Router, problems: &mut Vec<String>) -> Self {
        let mut table: HashMap<String, Arc<Resolved>> = HashMap::new();
        for route in router.prefix_routes() {
            let scopes = router.prefix_scopes(route);
            let outgoing = router.chain::<point::Outgoing>(&scopes);
            let resolved = Arc::new(Resolved {
                route: Arc::clone(route),
                middleware: router.chain(&scopes),
                outgoing: (!outgoing.is_empty()).then_some(outgoing),
                error_handlers: router.error_handlers(&scopes),
            });
            let names = std::iter::once(&route.spec.name).chain(&route.spec.aliases);
            for name in names {
                if name.is_empty() || name.contains(char::is_whitespace) {
                    problems.push(format!(
                        "prefix command `{}`: the name `{name}` is empty or contains whitespace, \
                         so it cannot be typed",
                        route.spec.name
                    ));
                    continue;
                }
                let key = if config.case_insensitive {
                    name.to_lowercase()
                } else {
                    name.clone()
                };
                if let Some(other) = table.insert(key, Arc::clone(&resolved)) {
                    problems.push(format!(
                        "prefix commands `{}` and `{}` both use the name `{name}`",
                        other.route.spec.name, route.spec.name
                    ));
                }
            }
        }
        Self {
            overwrites: config.command_permissions.then(Arc::default),
            config,
            routes: table,
            bot_id: Arc::default(),
        }
    }

    /// Whether messages can invoke commands only through text Discord
    /// hides without the Message Content intent (prefixes, not mentions).
    pub(crate) fn uses_prefixes(&self) -> bool {
        !self.config.prefixes.as_slice().is_empty() || self.config.dynamic.is_some()
    }

    /// Learns the bot's user and application IDs from `READY`.
    pub(crate) fn ready(&self, ready: &rda_model::gateway::Ready) {
        self.bot_id.store(ready.user.id.get(), Ordering::Relaxed);
        if let Some(overwrites) = &self.overwrites {
            overwrites.set_application(ready.application.id);
        }
    }

    /// Forgets the command permission overwrites of `guild`, after
    /// Discord reported a change there.
    pub(crate) fn overwrites_changed(&self, guild: rda_model::id::GuildId) {
        if let Some(overwrites) = &self.overwrites {
            overwrites.forget(guild);
        }
    }

    /// Runs the command `message` invokes, if any, like the router runs
    /// its slash uses: through the global, plugin and command middleware,
    /// with errors going through the command's, plugins' and global error
    /// handlers before the default answer, a reply. The returned future
    /// always succeeds.
    #[cfg(feature = "gateway")]
    pub(crate) fn handle(
        &self,
        message: crate::event::MessageCreate,
        event: &EventCtx,
    ) -> BoxFuture<'static, Result> {
        let bot = UserId::new(self.bot_id.load(Ordering::Relaxed));
        let Some((resolved, arguments)) = self.find(&message, bot) else {
            return Box::pin(async { Ok(()) });
        };
        let route = Arc::clone(&resolved.route);
        let source = MessageSource {
            message: message.into_payload(),
            http: event.http().clone(),
            states: event.states().clone(),
            outgoing: resolved.outgoing.clone(),
            command: route.spec.name.clone(),
            arguments,
            ephemeral: self.config.ephemeral,
            ephemeral_by_default: route.ephemeral,
        };
        let ctx = Ctx::from_message(source);
        let overwrites = self.overwrites.clone();
        Box::pin(async move {
            let name = route.spec.name.clone();
            let run = {
                let ctx = ctx.clone();
                let middleware = resolved.middleware.clone();
                async move {
                    // Inside the middleware, like a slash command's
                    // built-in checks, so a middleware (a plugin's
                    // per-guild switch) also sees the uses they refuse.
                    let call = move |ctx: Ctx| -> BoxFuture<'static, Result> {
                        Box::pin(async move {
                            check(&route, &ctx)?;
                            if let Some(overwrites) = overwrites {
                                overwrites.check(&ctx, &route.spec.name).await?;
                            }
                            (route.call)(ctx).await
                        })
                    };
                    if middleware.is_empty() {
                        call(ctx).await
                    } else {
                        middleware.run(ctx, call).await
                    }
                }
            };
            let result = match CatchUnwind(Box::pin(run)).await {
                Ok(result) => result,
                Err(()) => Err(Error::internal(format!(
                    "the prefix command `{name}` panicked"
                ))),
            };
            if let Err(error) = result {
                crate::interaction::router::log_handler_error(Some(&name), &error);
                let translator = Translator::without_locale(ctx.states());
                let source = ErrorSource::Message(ctx.clone());
                let unhandled =
                    run_error_handlers(&resolved.error_handlers, error, &source, &translator).await;
                if let Some(error) = unhandled {
                    present(&ctx, &error).await;
                }
            }
            Ok(())
        })
    }

    /// The route `message` invokes and the text after the command name.
    #[cfg(feature = "gateway")]
    fn find(
        &self,
        message: &crate::event::MessageCreate,
        bot: Option<UserId>,
    ) -> Option<(Arc<Resolved>, String)> {
        // Only what a user typed: not bots (the bot itself included), not
        // webhooks, not system messages such as pins or joins.
        // discord: developers/resources/message.mdx, "Message Types": only
        // DEFAULT (0) and REPLY (19) are user-written text messages.
        let typed = matches!(message.kind, MessageType::Default | MessageType::Reply);
        if message.author.bot == Some(true) || message.webhook_id.is_some() || !typed {
            return None;
        }
        if bot.is_some_and(|bot| message.author.id == bot) {
            return None;
        }
        let mut prefixes = self.config.prefixes.as_slice().to_vec();
        if let Some(dynamic) = &self.config.dynamic {
            prefixes.extend(dynamic(message).0);
        }
        let mention = if self.config.mention { bot } else { None };
        let trigger = find_trigger(&message.content, &prefixes, mention)?;
        let (name, arguments) = trigger.split_command()?;
        let route = if self.config.case_insensitive {
            self.routes.get(&name.to_lowercase())
        } else {
            self.routes.get(name)
        }?;
        Some((Arc::clone(route), arguments.to_owned()))
    }
}

/// The text for a DM-only command used in a server.
const DM_ONLY: &str = "This only works in DMs.";

/// The text for permissions that cannot be checked right now.
#[cfg(feature = "cache")]
const UNCHECKED: &str = "This is temporarily unavailable. Please try again later.";

/// Enforces what Discord enforces for slash commands only: the contexts,
/// the age restriction, the default permissions, and the command's own
/// requirements, from the cache since a message carries no permissions.
fn check(route: &PrefixRoute, ctx: &Ctx) -> Result {
    let Some(message) = ctx.origin().message() else {
        return Ok(());
    };
    let spec = &route.spec;
    let required = &route.permissions;
    let in_guild = message.guild_id.is_some();
    if spec.guild_only && spec.dm_only {
        return Err(Error::needs_interaction());
    }
    if spec.guild_only && !in_guild {
        return Err(Error::user_text(messages::GUILD_ONLY, GUILD_ONLY));
    }
    if spec.dm_only && in_guild {
        return Err(Error::user_text(messages::DM_ONLY, DM_ONLY));
    }
    if spec.nsfw || required.skus().next().is_some() {
        return Err(Error::needs_interaction());
    }
    // `admins_only` (no permissions) leaves a slash command to
    // administrators.
    let defaults = match spec.default_permissions {
        Some(defaults) if defaults.is_empty() => Permissions::ADMINISTRATOR,
        Some(defaults) => defaults,
        None => Permissions::empty(),
    };
    let user = required.user | defaults;
    if in_guild && !user.is_empty() {
        let granted = member_permissions(ctx, message)?;
        let lacking = missing(user, granted);
        if !lacking.is_empty() {
            return Err(Error::missing_user_permissions(lacking));
        }
    }
    if in_guild
        && !required.bot.is_empty()
        && let Some(granted) = bot_permissions(ctx, message)
    {
        let lacking = missing(required.bot, granted);
        if !lacking.is_empty() {
            return Err(Error::missing_bot_permissions(lacking));
        }
    }
    if required.owners_only {
        let owners = ctx.state::<Owners>().ok();
        // Without a known owner list nobody passes.
        if !owners.is_some_and(|owners| owners.contains(message.author.id)) {
            return Err(Error::owners_only());
        }
    }
    Ok(())
}

/// `required` without what `granted` covers; nothing for an administrator.
fn missing(required: Permissions, granted: Permissions) -> Permissions {
    if granted.contains(Permissions::ADMINISTRATOR) {
        Permissions::empty()
    } else {
        required.difference(granted)
    }
}

/// The author's permissions in the message's channel: the roles from the
/// message itself (current as of the message), the role and channel
/// definitions from the cache. Fails closed: when the cache cannot tell,
/// the use is refused.
// discord: developers/events/gateway-events.mdx, "Message Create": in a
// guild the event carries a partial `member` with the author's roles.
#[cfg(feature = "cache")]
pub(super) fn member_permissions(ctx: &Ctx, message: &MessageCreate) -> Result<Permissions> {
    use rda_model::permissions::MemberView;

    let unchecked = || Error::user_text(messages::TEMPORARILY_UNAVAILABLE, UNCHECKED);
    let (Some(guild), Some(member)) = (message.guild_id, &message.member) else {
        return Err(unchecked());
    };
    let cache = crate::interaction::ctx::cache_from(ctx.states())?;
    let view = MemberView::new(message.author.id, &member.roles)
        .timed_out_until(member.communication_disabled_until);
    let now = ctx.http().clock().wall();
    cache
        .permissions_in(guild, &view, message.channel_id, now)
        .known()
        .ok_or_else(unchecked)
}

#[cfg(not(feature = "cache"))]
pub(super) fn member_permissions(_: &Ctx, _: &MessageCreate) -> Result<Permissions> {
    Err(Error::internal(
        "a prefix command that requires user permissions needs the `cache` feature",
    ))
}

/// The bot's permissions in the message's channel, if the cache knows
/// them. Unknown permissions do not block: a request the bot cannot make
/// fails at Discord.
#[cfg(feature = "cache")]
fn bot_permissions(ctx: &Ctx, message: &MessageCreate) -> Option<Permissions> {
    let cache = crate::interaction::ctx::cache_from(ctx.states()).ok()?;
    let now = ctx.http().clock().wall();
    cache
        .current_permissions_in(message.guild_id?, message.channel_id, now)
        .known()
}

#[cfg(not(feature = "cache"))]
fn bot_permissions(_: &Ctx, _: &MessageCreate) -> Option<Permissions> {
    None
}

/// Answers `error` as a reply to the invocation: a user error as
/// `❌ {message}`, an internal one with its reference. Always public: the
/// user looks for the answer where they typed.
pub(crate) async fn present(ctx: &Ctx, error: &Error) {
    let Some(source) = ctx.message_source() else {
        return;
    };
    if matches!(error.kind(), ErrorKind::TimedOut) {
        return;
    }
    let translator = Translator::without_locale(ctx.states());
    let text = match error.user_message_in(&translator) {
        Some(message) => format!("❌ {message}"),
        None => {
            let reference = error.reference();
            let text = Text {
                key: messages::SOMETHING_WENT_WRONG,
                args: vec![("reference", Value::Text(reference.clone()))],
            };
            translator.show(&text, || {
                format!("Something went wrong (ref `{reference}`).")
            })
        }
    };
    if let Err(error) = source.post(Reply::new().content(text), true).await {
        tracing::debug!(%error, "the error of a prefix command could not be shown");
    }
}

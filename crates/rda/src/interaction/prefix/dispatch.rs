//! Finding and running the prefix command a message invokes.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rda_base::rt::BoxFuture;
use rda_base::time::Clock;
use rda_http::builders::Reply;
use rda_model::gateway::MessageCreate;
use rda_model::id::UserId;
use rda_model::message::MessageType;
use rda_model::permissions::Permissions;
use rda_model::utils::args::find_trigger;

#[cfg(feature = "gateway")]
use super::UnknownCommand;
use super::edits::{Edited, Tracked, Tracker};
use super::overwrites::Overwrites;
use super::{MessageSource, PrefixConfig, PrefixSpec};
use crate::error::{Error, ErrorKind, Result};
#[cfg(feature = "gateway")]
use crate::event::EventCtx;
use crate::interaction::command::{Command, Owners, RequiredPermissions, missing, owner_passes};
use crate::interaction::ctx::{Ctx, DM_ONLY, GUILD_ONLY};
use crate::interaction::router::{
    ErrorHandler, ErrorSource, Home, RouteOrigin, Router, run_error_handlers,
};
use crate::interaction::scope::Scope;
use crate::middleware::{Chain, point};
use crate::setup::registered_by;
use crate::sync::SharedFn;
use crate::texts::{self, Translator};
use crate::unwind::CatchPanic;

type Call = Box<dyn SharedFn<Ctx, BoxFuture<'static, Result>>>;

/// A registered prefix command.
pub(crate) struct PrefixRoute {
    pub(crate) spec: PrefixSpec,
    /// Whether the command has no slash form.
    pub(crate) prefix_only: bool,
    /// The command's own permissions.
    pub(crate) permissions: RequiredPermissions,
    /// Whether the command answers ephemerally by default.
    pub(crate) ephemeral: bool,
    /// The command's own scope: its `on_error` and `middleware`.
    pub(crate) scope: Scope,
    /// The plugin scope the command was registered in.
    pub(crate) plugin: Option<usize>,
    /// The servers it belongs to; `None` for one that is everywhere.
    pub(crate) home: Option<Arc<Home>>,
    /// The subcommands of a prefix group; empty for a command.
    pub(crate) subcommands: Vec<Arc<dyn Command>>,
    /// The scopes of the plugins that added subcommands to the group, by
    /// the subcommand's name.
    pub(crate) extensions: HashMap<String, Vec<Scope>>,
    pub(crate) call: Call,
}

/// A prefix route with what applies to its uses, resolved once when the
/// client is built: the same middleware and error handlers as its slash
/// uses, per subcommand path of a group.
struct Resolved {
    route: Arc<PrefixRoute>,
    /// The subcommands a message can name next; empty for a command.
    tree: Node,
    /// What applies to each path: `[]` for a command, and for a group's
    /// own refusals (a missing or unknown subcommand).
    uses: HashMap<Vec<String>, Use>,
}

/// The subcommands below a group.
#[derive(Default)]
struct Node {
    /// By name and alias (lowercase when matching ignores case).
    named: HashMap<String, Child>,
    /// The one that runs when the message names none.
    default: Option<Child>,
}

/// A subcommand: its registered name and what is below it.
type Child = (String, Arc<Node>);

/// What applies to one subcommand path.
struct Use {
    /// The restrictions of the command and the groups above it.
    spec: PrefixSpec,
    /// The permissions of the command and the groups above it.
    permissions: RequiredPermissions,
    /// Whether the command answers ephemerally by default.
    ephemeral: bool,
    /// The command middleware: global, then the plugins', then the
    /// groups' and the command's own.
    middleware: Chain<point::Command>,
    /// The outgoing middleware its answers pass, in the same order;
    /// `None` when there are none.
    outgoing: Option<Chain<point::Outgoing>>,
    /// The error handlers: the command's, the groups', the plugins'
    /// (innermost first) and the global one.
    error_handlers: Vec<Arc<dyn ErrorHandler>>,
    /// The same scopes, for the Views the command opens.
    origin: Arc<RouteOrigin>,
}

/// Where a group's subcommands are collected, while resolving routes.
struct Walk<'a> {
    router: &'a Router,
    /// The name of the top-level command, for problems.
    root: &'a str,
    /// The plugin scope the command was registered in.
    plugin: Option<usize>,
    case_insensitive: bool,
    problems: &'a mut Vec<String>,
    /// See [`PrefixRoute::extensions`].
    extensions: &'a HashMap<String, Vec<Scope>>,
    uses: HashMap<Vec<String>, Use>,
}

impl Walk<'_> {
    /// Records the use at `path`, then the subcommands below it.
    fn visit(
        &mut self,
        path: &[String],
        subcommands: &[Arc<dyn Command>],
        spec: &PrefixSpec,
        scopes: Vec<Scope>,
        permissions: RequiredPermissions,
        ephemeral: bool,
    ) -> Node {
        let outgoing = self.router.chain::<point::Outgoing>(&scopes);
        self.uses.insert(
            path.to_vec(),
            Use {
                spec: spec.clone(),
                permissions,
                ephemeral,
                middleware: self.router.chain(&scopes),
                outgoing: (!outgoing.is_empty()).then_some(outgoing),
                error_handlers: self.router.error_handlers(&scopes),
                origin: Arc::new(RouteOrigin {
                    label: std::iter::once(self.root)
                        .chain(path.iter().map(String::as_str))
                        .collect::<Vec<_>>()
                        .join(" "),
                    scopes: scopes.clone(),
                    plugin: self.plugin,
                    ephemeral,
                }),
            },
        );
        let mut node = Node::default();
        for child in subcommands {
            let shown = std::iter::once(self.root)
                .chain(path.iter().map(String::as_str))
                .chain([child.spec().name()])
                .collect::<Vec<_>>()
                .join(" ");
            let Some(child_spec) = child.prefix() else {
                self.problems.push(format!(
                    "prefix group subcommand `{shown}` has no prefix form; add `prefix` to it"
                ));
                continue;
            };
            let mut below = path.to_vec();
            below.push(child_spec.name.clone());
            let mut scopes = scopes.clone();
            if path.is_empty()
                && let Some(added) = self.extensions.get(child.spec().name())
            {
                scopes.extend(added.iter().cloned());
            }
            scopes.push(child.scope());
            scopes.retain(|scope| !scope.is_empty());
            let ephemeral = child.settings().ephemeral.unwrap_or(ephemeral);
            let tree = self.visit(
                &below,
                &child.prefix_subcommands(),
                &restricted(spec, &child_spec),
                scopes,
                permissions.union(child.permissions()),
                ephemeral,
            );
            let tree = Arc::new(tree);
            if spec.default_subcommand.as_deref() == Some(child_spec.name.as_str()) {
                node.default = Some((child_spec.name.clone(), Arc::clone(&tree)));
            }
            for name in std::iter::once(&child_spec.name).chain(&child_spec.aliases) {
                let key = typed(name, self.case_insensitive, self.problems, &shown);
                let Some(key) = key else { continue };
                let entry = (child_spec.name.clone(), Arc::clone(&tree));
                if node.named.insert(key, entry).is_some() {
                    self.problems.push(format!(
                        "prefix group `{}` has two subcommands named `{name}`",
                        std::iter::once(self.root)
                            .chain(path.iter().map(String::as_str))
                            .collect::<Vec<_>>()
                            .join(" ")
                    ));
                }
            }
        }
        if let Some(default) = &spec.default_subcommand
            && node.default.is_none()
        {
            self.problems.push(format!(
                "prefix group `{}` has no subcommand `{default}` to run by default; name one of \
                 its subcommands",
                std::iter::once(self.root)
                    .chain(path.iter().map(String::as_str))
                    .collect::<Vec<_>>()
                    .join(" ")
            ));
        }
        node
    }
}

/// The restrictions of `group` and its subcommand `child` together: a
/// place either refuses is refused.
fn restricted(group: &PrefixSpec, child: &PrefixSpec) -> PrefixSpec {
    let mut spec = child.clone();
    spec.guild_only |= group.guild_only;
    spec.dm_only |= group.dm_only;
    spec.nsfw |= group.nsfw;
    spec.default_permissions = match (group.default_permissions, child.default_permissions) {
        (Some(group), Some(child)) => Some(group | child),
        (group, child) => group.or(child),
    };
    spec.rerun_on_edit = child.rerun_on_edit.or(group.rerun_on_edit);
    spec
}

/// `name` as a table key, or `None` (with a problem) when it cannot be
/// typed.
fn typed(
    name: &str,
    case_insensitive: bool,
    problems: &mut Vec<String>,
    of: &str,
) -> Option<String> {
    if name.is_empty() || name.contains(char::is_whitespace) {
        problems.push(format!(
            "prefix command `{of}`: the name `{name}` is empty or contains whitespace, so it \
             cannot be typed"
        ));
        return None;
    }
    Some(if case_insensitive {
        name.to_lowercase()
    } else {
        name.to_owned()
    })
}

/// Turns messages into prefix command uses.
pub(crate) struct PrefixDispatch {
    config: PrefixConfig,
    /// The routes by name and alias, lowercase when matching ignores case.
    routes: HashMap<String, Arc<Resolved>>,
    /// The bot's user ID, learned from `READY`; 0 until then.
    bot_id: Arc<AtomicU64>,
    /// The bot's application ID, learned from `READY`; 0 until then.
    application: AtomicU64,
    /// The servers' command permission overwrites; `None` when
    /// [`PrefixConfig::without_command_permissions`] is set.
    overwrites: Option<Arc<Overwrites>>,
    /// The remembered invocations; `None` without edit tracking.
    tracker: Option<Arc<Tracker>>,
    /// The middleware around every interaction and prefix use.
    around: Chain<point::Interaction>,
    clock: Arc<dyn Clock>,
}

impl PrefixDispatch {
    /// The dispatch for the prefix commands of `router`; names that
    /// cannot be typed and names used twice go to `problems`.
    pub(crate) fn new(config: PrefixConfig, router: &Router, problems: &mut Vec<String>) -> Self {
        let mut table: HashMap<String, Arc<Resolved>> = HashMap::new();
        for route in router.prefix_routes() {
            let mut walk = Walk {
                router,
                root: &route.spec.name,
                plugin: route.plugin,
                case_insensitive: config.case_insensitive,
                problems,
                extensions: &route.extensions,
                uses: HashMap::new(),
            };
            let tree = walk.visit(
                &[],
                &route.subcommands,
                &route.spec,
                router.prefix_scopes(route),
                route.permissions,
                route.ephemeral,
            );
            let resolved = Arc::new(Resolved {
                route: Arc::clone(route),
                tree,
                uses: walk.uses,
            });
            let names = std::iter::once(&route.spec.name).chain(&route.spec.aliases);
            for name in names {
                let Some(key) = typed(name, config.case_insensitive, problems, &route.spec.name)
                else {
                    continue;
                };
                if let Some(other) = table.insert(key, Arc::clone(&resolved)) {
                    let owners = [other.route.plugin, route.plugin];
                    problems.push(format!(
                        "prefix commands `{}` and `{}`{} both use the name `{name}`",
                        other.route.spec.name,
                        route.spec.name,
                        registered_by(&owners.map(|scope| router.owner_of(scope)))
                    ));
                }
            }
        }
        Self {
            overwrites: config.command_permissions.then(Arc::default),
            tracker: config
                .edit_tracking
                .map(|tracking| Arc::new(Tracker::new(tracking))),
            around: router.middleware_chain(),
            clock: router.clock(),
            config,
            routes: table,
            bot_id: Arc::default(),
            application: AtomicU64::new(0),
        }
    }

    /// Whether messages can invoke commands only through text Discord
    /// hides without the Message Content intent (prefixes, not mentions).
    pub(crate) fn uses_prefixes(&self) -> bool {
        !self.config.prefixes.as_slice().is_empty()
            || self.config.dynamic.is_some()
            || self.config.has_lookup()
    }

    /// Learns the bot's user and application IDs from `READY`.
    pub(crate) fn ready(&self, ready: &rda_model::gateway::Ready) {
        self.bot_id.store(ready.user.id.get(), Ordering::Relaxed);
        self.application
            .store(ready.application.id.get(), Ordering::Relaxed);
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
        self: &Arc<Self>,
        message: crate::event::MessageCreate,
        event: &EventCtx,
    ) -> BoxFuture<'static, Result> {
        self.run(message.into_payload(), event, None)
    }

    /// Whether edit tracking is on.
    #[cfg(feature = "gateway")]
    pub(crate) fn tracks_edits(&self) -> bool {
        self.tracker.is_some()
    }

    /// Runs the command of an edited invocation again, when edit
    /// tracking remembers it and its text changed.
    #[cfg(feature = "gateway")]
    pub(crate) fn edited(
        self: &Arc<Self>,
        update: crate::event::MessageUpdate,
        event: &EventCtx,
    ) -> BoxFuture<'static, Result> {
        let Some(tracker) = &self.tracker else {
            return Box::pin(async { Ok(()) });
        };
        let message = update.new;
        match tracker.edited(message.id, &message.content, self.clock.mono()) {
            Edited::Rerun(tracked) => self.run(message, event, Some(tracked)),
            Edited::Ignore => Box::pin(async { Ok(()) }),
        }
    }

    /// Forgets the deleted invocations among `messages` and, with
    /// [`EditTracking::track_deletion`](super::EditTracking::track_deletion),
    /// deletes the bot's answers.
    #[cfg(feature = "gateway")]
    pub(crate) fn deleted(
        &self,
        messages: &[rda_model::id::MessageId],
        event: &EventCtx,
    ) -> BoxFuture<'static, Result> {
        let mut answers = Vec::new();
        if let Some(tracker) = &self.tracker {
            let now = self.clock.mono();
            for message in messages {
                // A purge often takes the answer along.
                answers.extend(
                    tracker
                        .deleted(*message, now)
                        .filter(|(_, answer)| !messages.contains(answer)),
                );
            }
        }
        if answers.is_empty() {
            return Box::pin(async { Ok(()) });
        }
        let http = event.http().clone();
        Box::pin(async move {
            delete_answers(&http, answers).await;
            Ok(())
        })
    }

    /// Runs the command `message` invokes, if any; `tracked` is the
    /// remembered invocation for a re-run after an edit. With an
    /// asynchronous prefix lookup, its prefixes are read first.
    #[cfg(feature = "gateway")]
    fn run(
        self: &Arc<Self>,
        message: Arc<MessageCreate>,
        event: &EventCtx,
        tracked: Option<Arc<Tracked>>,
    ) -> BoxFuture<'static, Result> {
        let bot = UserId::new(self.bot_id.load(Ordering::Relaxed));
        if !self.may_invoke(&message, bot) {
            return Box::pin(async { Ok(()) });
        }
        let Some(lookup) = self.config.lookup.clone() else {
            return self.run_matched(message, event, tracked, Vec::new());
        };
        let this = Arc::clone(self);
        let event = event.clone();
        Box::pin(async move {
            let extra = this.look_up(&lookup, &message, &event).await;
            this.run_matched(message, &event, tracked, extra).await
        })
    }

    /// The prefixes `lookup` gives for `message`, or none when it fails
    /// or does not answer within the configured time.
    #[cfg(feature = "gateway")]
    async fn look_up(
        &self,
        lookup: &super::AsyncPrefixes,
        message: &Arc<MessageCreate>,
        event: &EventCtx,
    ) -> Vec<String> {
        let work = lookup(Arc::clone(message), event.clone());
        let timeout = self.clock.sleep(self.config.lookup_timeout);
        match first(work, timeout).await {
            Some(Ok(prefixes)) => prefixes.0,
            Some(Err(error)) => {
                tracing::warn!(
                    %error,
                    guild = ?message.guild_id,
                    "the prefix lookup failed; only the other prefixes apply to this message"
                );
                Vec::new()
            }
            None => {
                tracing::warn!(
                    guild = ?message.guild_id,
                    timeout = ?self.config.lookup_timeout,
                    "the prefix lookup took too long; only the other prefixes apply to this message"
                );
                Vec::new()
            }
        }
    }

    /// Runs the command `message` invokes, if any, with `extra` prefixes
    /// besides the configured ones.
    #[cfg(feature = "gateway")]
    fn run_matched(
        &self,
        message: Arc<MessageCreate>,
        event: &EventCtx,
        tracked: Option<Arc<Tracked>>,
        extra: Vec<String>,
    ) -> BoxFuture<'static, Result> {
        let bot = UserId::new(self.bot_id.load(Ordering::Relaxed));
        let Some((trigger, name, arguments)) = self.trigger(&message, bot, extra) else {
            return Box::pin(async { Ok(()) });
        };
        let tracked = match (&self.tracker, tracked) {
            (_, Some(tracked)) => Some(tracked),
            (Some(tracker), None) => {
                Some(tracker.track(message.id, &message.content, self.clock.mono()))
            }
            (None, None) => None,
        };
        let route = if self.config.case_insensitive {
            self.routes.get(&name.to_lowercase())
        } else {
            self.routes.get(&name)
        };
        let route = route.filter(|found| {
            let home = found.route.home.as_ref();
            home.is_none_or(|home| home.contains(message.guild_id))
        });
        let Some(resolved) = route.map(Arc::clone) else {
            let Some(handler) = &self.config.on_unknown else {
                return Box::pin(async { Ok(()) });
            };
            let unknown = UnknownCommand {
                message,
                prefix: trigger,
                name,
                arguments,
            };
            return handler(unknown, event.clone());
        };
        let (path, arguments, usage) =
            match resolve_path(&resolved.tree, &arguments, self.config.case_insensitive) {
                Ok((path, arguments)) => (path, arguments, None),
                Err(usage) => (Vec::new(), arguments, Some(usage)),
            };
        let Some(used) = resolved.uses.get(&path) else {
            return Box::pin(async { Ok(()) });
        };
        let route = Arc::clone(&resolved.route);
        let rerun = tracked
            .as_ref()
            .is_some_and(|tracked| tracked.has_run(&route.spec.name, &path));
        if rerun && used.spec.rerun_on_edit != Some(true) {
            tracing::debug!(
                command = route.spec.name,
                "the message of a command that already ran was edited; it runs again only with \
                 `rerun_on_edit`"
            );
            return Box::pin(async { Ok(()) });
        }
        let source = MessageSource {
            message,
            http: event.http().clone(),
            states: event.states().clone(),
            outgoing: used.outgoing.clone(),
            origin: Arc::clone(&used.origin),
            command: route.spec.name.clone(),
            trigger,
            path,
            arguments,
            ephemeral: self.config.ephemeral,
            ephemeral_by_default: used.ephemeral,
            files_taken: std::sync::atomic::AtomicUsize::new(0),
            run: tracked.as_ref().map(Tracked::begin),
            tracked,
            rerun,
            answered: std::sync::atomic::AtomicBool::new(false),
            application: rda_model::id::ApplicationId::new(
                self.application.load(Ordering::Relaxed),
            ),
            this_use: Arc::default(),
        };
        let ctx = Ctx::from_message(source);
        let overwrites = self.overwrites.clone();
        let permissions = used.permissions;
        let spec = used.spec.clone();
        let middleware = used.middleware.clone();
        let around = self.around.clone();
        let error_handlers = used.error_handlers.clone();
        let origin = Arc::clone(&used.origin);
        Box::pin(async move {
            // The whole path, `tag add` for a subcommand.
            let name = &origin.label;
            let run = {
                let ctx = ctx.clone();
                async move {
                    // Inside the middleware, like a slash command's
                    // built-in checks, so a middleware (a plugin's
                    // per-guild switch) also sees the uses they refuse.
                    let call = move |ctx: Ctx| -> BoxFuture<'static, Result> {
                        Box::pin(async move {
                            check(&spec, &permissions, &ctx)?;
                            if let Some(overwrites) = overwrites {
                                overwrites
                                    .check(&ctx, &route.spec.name, route.prefix_only)
                                    .await?;
                            }
                            if let Some(usage) = usage {
                                return Err(usage);
                            }
                            let result = (route.call)(ctx.clone()).await;
                            // A hand-written command does not say when it
                            // starts: it ran unless it refused the use.
                            if !result.as_ref().is_err_and(Error::is_user)
                                && let Some(source) = ctx.message_source()
                            {
                                source.started();
                            }
                            result
                        })
                    };
                    let command = move |ctx: Ctx| {
                        if middleware.is_empty() {
                            call(ctx)
                        } else {
                            middleware.run(ctx, call)
                        }
                    };
                    if around.is_empty() {
                        command(ctx).await
                    } else {
                        around.run(ctx, command).await
                    }
                }
            };
            let result = match CatchPanic(Box::pin(run)).await {
                Ok(result) => result,
                Err(panic) => Err(Error::internal(format!(
                    "the prefix command `{name}` panicked{panic}"
                ))),
            };
            if let Err(error) = result {
                crate::interaction::router::log_handler_error(Some(name), &error);
                let translator = Translator::without_locale(ctx.states());
                let source = ErrorSource::Message(ctx.clone());
                let unhandled =
                    run_error_handlers(&error_handlers, error, &source, &translator).await;
                if let Some(error) = unhandled {
                    present(&ctx, &error).await;
                }
            }
            Ok(())
        })
    }

    /// Whether `message` is text that may invoke a command: a user's, or
    /// one of the [allowed bots'](PrefixConfig::allow_bots); never the bot's
    /// own and never a system message such as a pin or a join.
    #[cfg(feature = "gateway")]
    fn may_invoke(&self, message: &MessageCreate, bot: Option<UserId>) -> bool {
        // discord: developers/resources/message.mdx, "Message Types": only
        // DEFAULT (0) and REPLY (19) are user-written text messages.
        let typed = matches!(message.kind, MessageType::Default | MessageType::Reply);
        let own = bot == Some(message.author.id);
        let from_user = !message.author.is_bot() && message.webhook_id.is_none();
        let allowed = || self.config.allowed_bots.contains(&message.author.id);
        typed && !own && (from_user || allowed())
    }

    /// The trigger as typed, the command name and the text after it.
    #[cfg(feature = "gateway")]
    fn trigger(
        &self,
        message: &MessageCreate,
        bot: Option<UserId>,
        extra: Vec<String>,
    ) -> Option<(String, String, String)> {
        if !self.may_invoke(message, bot) {
            return None;
        }
        let mut prefixes = self.config.prefixes.as_slice().to_vec();
        prefixes.extend(extra);
        if let Some(dynamic) = &self.config.dynamic {
            prefixes.extend(dynamic(message).0);
        }
        let mention = if self.config.mention { bot } else { None };
        let trigger = find_trigger(&message.content, &prefixes, mention)?;
        let (name, arguments) = trigger.split_command()?;
        let typed = if trigger.is_mention() {
            format!("{} ", trigger.prefix())
        } else {
            trigger.prefix().to_owned()
        };
        Some((typed, name.to_owned(), arguments.to_owned()))
    }
}

/// The output of `work`, or `None` when `timeout` completes first.
#[cfg(feature = "gateway")]
async fn first<T>(
    work: impl std::future::Future<Output = T>,
    timeout: impl std::future::Future<Output = ()>,
) -> Option<T> {
    let mut work = std::pin::pin!(work);
    let mut timeout = std::pin::pin!(timeout);
    std::future::poll_fn(|cx| {
        if let std::task::Poll::Ready(value) = work.as_mut().poll(cx) {
            return std::task::Poll::Ready(Some(value));
        }
        timeout.as_mut().poll(cx).map(|()| None)
    })
    .await
}

/// Follows `arguments` down `tree`: the registered names of the
/// subcommands they name and the text after them.
///
/// # Errors
///
/// A user error listing the subcommands when a group's subcommand is
/// missing or unknown.
fn resolve_path(
    tree: &Node,
    arguments: &str,
    case_insensitive: bool,
) -> Result<(Vec<String>, String)> {
    let mut path = Vec::new();
    let mut node = tree;
    let mut rest = arguments.trim_start();
    while !node.named.is_empty() {
        let (word, after) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
        let key = if case_insensitive {
            word.to_lowercase()
        } else {
            word.to_owned()
        };
        let Some((name, below)) = node.named.get(&key) else {
            if let Some((name, below)) = &node.default {
                // The word is the default's: a parameter, or the name of a
                // subcommand further down.
                path.push(name.clone());
                node = below;
                continue;
            }
            let mut names: Vec<&str> = node.named.values().map(|(name, _)| name.as_str()).collect();
            names.sort_unstable();
            names.dedup();
            let names: Vec<String> = names.iter().map(|name| format!("`{name}`")).collect();
            return Err(Error::user_text_with(
                crate::texts::CHOOSE_SUBCOMMAND,
                &format!("Choose a subcommand: {}.", names.join(", ")),
                vec![("names", crate::texts::Value::Text(names.join(", ")))],
            ));
        };
        path.push(name.clone());
        node = below;
        rest = after.trim_start();
    }
    Ok((path, rest.to_owned()))
}

/// Deletes the bot's `answers` to deleted messages. One that was deleted by
/// hand meanwhile is fine; other failures are only logged, the invocations
/// are gone either way.
#[cfg(feature = "gateway")]
async fn delete_answers(
    http: &rda_http::client::Http,
    answers: Vec<(rda_model::id::ChannelId, rda_model::id::MessageId)>,
) {
    // Messages deleted in bulk are of one channel, and so are the answers.
    // One request for all of them needs Manage Messages, which deleting the
    // bot's own messages one by one does not.
    if let [(channel, _), _, ..] = answers[..]
        && answers.len() <= rda_model::limits::BULK_DELETE_MESSAGES
        && answers.iter().all(|(other, _)| *other == channel)
    {
        let messages = answers.iter().map(|(_, message)| *message);
        let body = rda_http::api::BulkDeleteMessagesRequest::new(messages);
        // discord: developers/resources/message.mdx, "Bulk Delete Messages":
        // messages that do not exist are no error, so it is safe to repeat.
        let request = http.api().bulk_delete_messages(channel, body).idempotent();
        match request.await {
            Ok(_) => return,
            Err(error) => {
                tracing::debug!(%error, "the answers to deleted commands are deleted one by one");
            }
        }
    }
    for (channel, message) in answers {
        if let Err(error) = http.api().delete_message(channel, message).await {
            let error = Error::from(error);
            if !error.is_not_found() {
                tracing::debug!(%error, "the answer to a deleted command could not be deleted");
            }
        }
    }
}

/// The text for permissions that cannot be checked right now.
#[cfg(feature = "cache")]
const UNCHECKED: &str = "This is temporarily unavailable. Please try again later.";

/// Enforces what Discord enforces for slash commands only: the contexts,
/// the age restriction, the default permissions, and the command's own
/// requirements, from the cache since a message carries no permissions.
fn check(spec: &PrefixSpec, required: &RequiredPermissions, ctx: &Ctx) -> Result {
    let Some(message) = ctx.origin().message() else {
        return Ok(());
    };
    let in_guild = message.guild_id.is_some();
    if spec.guild_only && spec.dm_only {
        return Err(Error::needs_interaction());
    }
    if spec.guild_only && !in_guild {
        return Err(Error::user_text(texts::GUILD_ONLY, GUILD_ONLY));
    }
    if spec.dm_only && in_guild {
        return Err(Error::user_text(texts::DM_ONLY, DM_ONLY));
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
            let error = Error::missing_user_permissions(lacking);
            if !owner_passes(ctx.states(), message.author.id, &error) {
                return Err(error);
            }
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

/// The author's permissions in the message's channel: the roles from the
/// message itself (current as of the message), the role and channel
/// definitions from the cache. Fails closed: when the cache cannot tell,
/// the use is refused.
// discord: developers/events/gateway-events.mdx, "Message Create": in a
// guild the event carries a partial `member` with the author's roles.
#[cfg(feature = "cache")]
pub(super) fn member_permissions(ctx: &Ctx, message: &MessageCreate) -> Result<Permissions> {
    use rda_model::permissions::MemberView;

    let unchecked = || Error::user_text(texts::TEMPORARILY_UNAVAILABLE, UNCHECKED);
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
    if error.is_shown() || matches!(error.kind(), ErrorKind::WaitTimedOut) {
        return;
    }
    let translator = Translator::without_locale(ctx.states());
    let text = match error.user_message_in(&translator) {
        Some(message) => format!("❌ {message}"),
        None => error.failure_text(&translator),
    };
    let reply = Reply::new().content(crate::interaction::notices::fit_message(text));
    if let Err(failure) = source.post(reply, true).await {
        crate::interaction::router::not_shown(error, &failure);
    }
}

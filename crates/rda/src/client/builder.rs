//! The settings of a bot.

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use rda_base::time::Clock;
use rda_gateway::shard::command::BotPresence;
use rda_http::dry_run::DryRun;
use rda_http::proxy::RestProxy;
use rda_http::transport::NetworkProxy;
use rda_model::gateway::Intents;
use rda_model::id::{GuildId, UserId};
use rda_model::secret::Token;
use rda_rt::tokio::RealClock;
use rda_store::identify::IdentifyQueue;

use super::leader::CommandSyncPolicy;
use super::rest_settings::RestSettings;
#[cfg(any(feature = "gateway", feature = "flows"))]
use super::views_key_from;
use super::{Client, ClientBuilder, DevMode, Stopped, start_up};
use crate::error::Result;
use crate::event::{Event, EventFn};
use crate::interaction::router::ErrorHandler;
use crate::setup::{IntoCommands, IntoComponents, IntoModals, Registration};

impl Client {
    /// Starts a builder for a bot with `token`.
    pub fn builder(token: Token) -> ClientBuilder {
        let real_clock = RealClock::new();
        let clock: Arc<dyn Clock> = Arc::new(real_clock.clone());
        ClientBuilder {
            token,
            setup: Registration::new(clock),
            real_clock: Some(real_clock),
            intents: Intents::GUILDS,
            left_out: Intents::empty(),
            dev_guild: None,
            allow_mass_delete: false,
            clear_commands_if_none: false,
            command_sync: CommandSyncPolicy::every_start(),
            dev_mode: DevMode::GuildOnly,
            strict_accessibility: false,
            message_nonces: true,
            event_handler_timeout: crate::executor::DEFAULT_HANDLER_TIMEOUT,
            interaction_timeout: crate::interaction::worker::DEFAULT_INTERACTION_TIMEOUT,
            max_concurrent_handlers: crate::executor::DEFAULT_MAX_CONCURRENT_HANDLERS,
            max_concurrent_interactions:
                crate::interaction::worker::DEFAULT_MAX_CONCURRENT_INTERACTIONS,
            replaced: Vec::new(),
            include_own_messages: false,
            health_address: None,
            metrics_public: false,
            metrics_sink: None,
            owners: crate::interaction::command::Owners::default(),
            #[cfg(feature = "cache")]
            cache: Some(rda_cache::CachePolicy::default()),
            #[cfg(feature = "cache")]
            preflight: true,
            #[cfg(feature = "cache")]
            cache_refresh: true,
            #[cfg(feature = "i18n")]
            locales: None,
            presence: None,
            chunk_guilds: false,
            shutdown_grace: None,
            prefix: None,
            config: None,
            #[cfg(feature = "persist")]
            persistence: None,
            voice: None,
            shards: None,
            shard_multiple: None,
            auto_reshard: true,
            allow_mass_identify: false,
            session_start_reserve: None,
            start_retry_limit: start_up::DEFAULT_START_RETRY_LIMIT,
            identify_queue: None,
            source: None,
            #[cfg(feature = "redis-broker")]
            claim_link: None,
            #[cfg(feature = "record")]
            recorder: None,
            dry_run: None,
            rest_proxy: None,
            rest: RestSettings::default(),
            network_proxy: None,
            #[cfg(any(feature = "gateway", feature = "flows"))]
            views_secret: None,
        }
    }

    /// Starts a builder from the environment: the bot token as
    /// [`Token::from_env`] reads it (`RDA_TOKEN`, the file named by
    /// `RDA_TOKEN_FILE`, or `DISCORD_TOKEN`; the first one set wins), and
    /// the [dev guild](ClientBuilder::dev_guild) from `RDA_DEV_GUILD` when
    /// that variable is set.
    ///
    /// This is the usual start of a bot's `main`; use
    /// [`Client::builder`] to take the token from somewhere else, or
    /// [`Config::load`](crate::config::Config::load) for `rda.toml` and
    /// the other `RDA_*` settings. A blank `RDA_DEV_GUILD` counts as unset.
    /// The dev guild is used by debug builds only: release builds read and
    /// check the variable too, but sync the commands globally. A later
    /// [`dev_guild`](ClientBuilder::dev_guild) call replaces the guild
    /// read here.
    ///
    /// The environment is read once, here; nothing else on the builder
    /// reads it afterwards for these settings. In particular,
    /// [`Client::builder`] never looks at `RDA_DEV_GUILD`: a bot that
    /// takes its token from elsewhere and wants the variable honoured
    /// reads it itself and passes the guild to
    /// [`dev_guild`](ClientBuilder::dev_guild), or uses a
    /// [configuration](ClientBuilder::config).
    ///
    /// # Errors
    ///
    /// An [`Error`] whose [culprit](super::Error::culprit) is
    /// [`Config`](rda_base::error::Culprit::Config) (so `#[rda::main]`
    /// exits with code 78) when:
    ///
    /// - no token variable is set, the token file cannot be read, or the
    ///   token is not a valid bot token; the message names the variable
    ///   and never contains the token,
    /// - `RDA_DEV_GUILD` is set but is not a guild ID (a positive number);
    ///   the message names the variable and the value found.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// /// Replies with pong
    /// #[command]
    /// async fn ping(ctx: Ctx) -> Result {
    ///     ctx.reply("Pong!").await?;
    ///     Ok(())
    /// }
    ///
    /// #[rda::main]
    /// async fn main() -> Result {
    ///     Client::from_env()?.commands(ping).run().await
    /// }
    /// ```
    ///
    /// [`Error`]: super::Error
    pub fn from_env() -> Result<ClientBuilder> {
        Self::from_lookup(Token::from_env(), |name| std::env::var(name).ok())
    }

    /// [`from_env`](Self::from_env) with the token already read and the
    /// other variables read through `lookup`, so tests need not change the
    /// process environment.
    pub(super) fn from_lookup(
        token: std::result::Result<Token, rda_model::secret::TokenFromEnvError>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<ClientBuilder> {
        let builder = Self::builder(token?);
        Ok(match crate::config::dev_guild_from_lookup(lookup)? {
            Some(guild) => builder.dev_guild(guild),
            None => builder,
        })
    }
}

impl ClientBuilder {
    /// Registers `commands`: one `#[command]`/`#[group]` or a tuple of
    /// them. Their definitions are synced to Discord when the bot starts
    /// (see [`Client::run`]). A client without commands leaves the
    /// registered ones alone unless
    /// [`clear_commands_if_none`](Self::clear_commands_if_none) is set.
    pub fn commands(mut self, commands: impl IntoCommands) -> Self {
        self.setup.add_commands(commands);
        self
    }

    /// Registers `commands` that belong to the servers `guilds` alone, such as
    /// staff commands for the bot's support server: nobody else sees them. In
    /// every other way they work like those of [`commands`](Self::commands).
    /// Call it again for other servers.
    ///
    /// At start-up the bot syncs them to each of the servers. Once that is
    /// done, a server has exactly these commands of its own: ones that were
    /// taken out of the code go, and so do ones made at run time. Only a bot
    /// with an [`unknown_command`](Self::unknown_command) handler, which has
    /// such commands, leaves the others alone and never removes any. As with
    /// the global commands, removing many at once needs
    /// [`allow_command_mass_delete_if`](Self::allow_command_mass_delete_if). A server the sync fails
    /// for, for example because it removed the bot, is logged as a warning,
    /// and the bot starts all the same.
    ///
    /// A server that is no longer in `guilds` keeps its commands; remove them
    /// with [`Http::clear_commands`](rda_http::client::Http::clear_commands).
    /// In a debug build with a [`dev_guild`](Self::dev_guild), the commands
    /// go to the dev guild with all others, and nothing changes in the
    /// servers they belong to. With no server in `guilds` they exist nowhere
    /// else.
    ///
    /// The names must differ from those of the bot's other commands. In other
    /// servers the commands do not run as prefix commands either, and the
    /// built-in help does not list them. The command manifest and
    /// [`Client::commands`] have only the global ones.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// /// Tells every server about an update
    /// #[command(owners_only)]
    /// async fn broadcast(ctx: Ctx, text: String) -> Result {
    ///     // ...
    ///     ctx.reply(format!("Sent: {text}")).await?;
    ///     Ok(())
    /// }
    ///
    /// const SUPPORT: GuildId = GuildId::new(197038439483310086).unwrap();
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .guild_commands([SUPPORT], broadcast)
    ///     .build()
    ///     .expect("a valid setup");
    /// # let _ = client;
    /// ```
    pub fn guild_commands(
        mut self,
        guilds: impl IntoIterator<Item = GuildId>,
        commands: impl IntoCommands,
    ) -> Self {
        self.setup.add_guild_commands(guilds, commands);
        self
    }

    /// Handles the commands that have no handler of their own, for commands
    /// that are made while the bot runs: a server's own commands, kept in a
    /// database and created with
    /// [`Http::guild_commands`](rda_http::client::Http::guild_commands).
    ///
    /// The handler gets the name with
    /// [`Ctx::command_name`](crate::interaction::ctx::Ctx::command_name) and the
    /// options with [`Ctx::option`](crate::interaction::ctx::Ctx::option). The
    /// bot's middleware and error handlers apply. A second call replaces the
    /// first. Without it such a command is answered with "This is not
    /// available anymore.".
    ///
    /// A client with a [`dev_guild`](Self::dev_guild) registers exactly its
    /// own commands there at every start, so commands made at run time vanish
    /// from that server.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// /// A server's own commands: the name leads to a text.
    /// async fn custom(ctx: Ctx) -> Result {
    ///     let name = ctx.command_name().unwrap_or_default();
    ///     // ...read the server's text for `name` from the database...
    ///     let who: Option<String> = ctx.option("who")?;
    ///     ctx.reply(format!("{name} for {}", who.as_deref().unwrap_or("everyone")))
    ///         .await?;
    ///     Ok(())
    /// }
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .unknown_command(custom)
    ///     .build()
    ///     .expect("a valid setup");
    /// # let _ = client;
    /// ```
    pub fn unknown_command<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(crate::interaction::ctx::Ctx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.setup.set_unknown_command(handler);
        self
    }

    /// Adds `commands` as subcommands to the slash command group `group`,
    /// also to one that a plugin registers; see
    /// [`App::extend_group`](crate::plugin::App::extend_group).
    pub fn extend_group(mut self, group: &str, commands: impl IntoCommands) -> Self {
        self.setup.add_to_group(group, commands);
        self
    }

    /// Declares the per-guild settings type `T`
    /// ([`GuildConfig<T>`](crate::config::GuildConfig)) of the bot's own
    /// code, so that [`build`](Self::build) reports a plugin that declared
    /// another type with the same name
    /// ([`App::guild_config`](crate::plugin::App::guild_config)). Settings
    /// work without it.
    ///
    /// The declared types are also what
    /// [`State<GuildConfigs>`](crate::config::GuildConfigs) has, which
    /// deletes, exports and imports all settings of a guild at once.
    pub fn guild_config<T: crate::config::ConfigSection>(mut self) -> Self {
        self.setup.declare_guild_config::<T>();
        self
    }

    /// Suggests values while a user types an option of a command that has no
    /// handler of its own: for the commands
    /// [`unknown_command`](Self::unknown_command) gets, whose options may have
    /// [`autocomplete`](rda_model::command::CommandOption::autocomplete) set.
    ///
    /// The completer gets the text typed so far; the command's name is
    /// [`command_name`](crate::interaction::autocomplete::AutocompleteCtx::command_name),
    /// the option's is in
    /// [`focused`](crate::interaction::autocomplete::AutocompleteCtx::focused).
    /// A second call replaces the first. Without it nothing is suggested.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// async fn custom(ctx: Ctx) -> Result {
    ///     let topic: String = ctx.option("topic")?;
    ///     ctx.reply(topic).await?;
    ///     Ok(())
    /// }
    ///
    /// async fn topics(_ctx: AutocompleteCtx, typed: String) -> Vec<String> {
    ///     // ...read the server's topics from the database...
    ///     let topics = ["Rules".to_owned(), "Roles".to_owned()];
    ///     topics.into_iter().filter(|topic| topic.starts_with(&typed)).collect()
    /// }
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .unknown_command(custom)
    ///     .unknown_autocomplete(topics)
    ///     .build()
    ///     .expect("a valid setup");
    /// # let _ = client;
    /// ```
    pub fn unknown_autocomplete<F, Fut>(mut self, completer: F) -> Self
    where
        F: Fn(crate::interaction::autocomplete::AutocompleteCtx, String) -> Fut
            + Send
            + Sync
            + 'static,
        Fut: Future + Send + 'static,
        Fut::Output: crate::interaction::autocomplete::IntoSuggestions,
    {
        self.setup.set_unknown_autocomplete(completer);
        self
    }

    /// Registers `#[component]` handlers: one or a tuple of them.
    pub fn components(mut self, components: impl IntoComponents) -> Self {
        self.setup.add_components(components);
        self
    }

    /// Registers `#[modal]` submission handlers: one or a tuple of them.
    pub fn modals(mut self, modals: impl IntoModals) -> Self {
        self.setup.add_modals(modals);
        self
    }

    /// Registers the persistent View type `T`, so clicks on its components
    /// reach it, also after a restart; see [`Router::view`] and
    /// [`persistent`](crate::interaction::persistent). Needs a
    /// [`custom_id_signer`](Self::custom_id_signer).
    ///
    /// [`Router::view`]: super::Router::view
    #[cfg(feature = "gateway")]
    pub fn view<T: crate::interaction::persistent::PersistentView>(mut self) -> Self {
        self.setup.add_view::<T>();
        self
    }

    /// Signs the custom IDs of persistent Views and flows with `signer`
    /// and checks their clicks against it. Keep its key the same across
    /// restarts (rotate with [`CustomIdSigner::with_previous`]), or open
    /// Views and flows stop working. Handlers can also take it as
    /// `State<CustomIdSigner>`.
    ///
    /// [`CustomIdSigner::with_previous`]: rda_rt::crypto::CustomIdSigner::with_previous
    #[cfg(any(feature = "gateway", feature = "flows"))]
    pub fn custom_id_signer(self, signer: rda_rt::crypto::CustomIdSigner) -> Self {
        self.state(signer)
    }

    /// Signs the custom IDs of persistent Views and flows with a key read
    /// from the environment variable `variable`, the one-line form of
    /// [`custom_id_signer`](Self::custom_id_signer).
    ///
    /// The secret comes from `variable` itself or, following the `*_FILE`
    /// rule for secrets, from the file named by `{variable}_FILE` (for
    /// Docker and Kubernetes secrets); surrounding whitespace is removed
    /// either way. It must have at least
    /// [`MIN_SECRET_LEN`](rda_rt::crypto::MIN_SECRET_LEN) (32) bytes from
    /// a secure random source, such as the output of
    /// `openssl rand -base64 48`, and stay the same across restarts and
    /// for every process of the bot, or open Views and flows stop working.
    ///
    /// The variable is read now, the signer is made by
    /// [`build`](Self::build) with the client's clock. A missing, empty,
    /// unreadable or too short secret, or both variables set, makes
    /// `build` fail with a message naming the variable (never the secret),
    /// so the bot does not start with Views it cannot sign.
    ///
    /// Changing the secret makes every open View and flow invalid. To rotate
    /// it, build a [`CustomIdSigner`](rda_rt::crypto::CustomIdSigner) with the
    /// new secret under another key ID and the old one, which has the ID
    /// `'A'` here, as
    /// [`with_previous`](rda_rt::crypto::CustomIdSigner::with_previous),
    /// and pass it to `custom_id_signer` instead; giving both is an error.
    ///
    /// Lower-level equivalent: `custom_id_signer(CustomIdSigner::new(
    /// SigningKey::new('A', secret)?, clock))`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # fn run() -> rda::Result {
    /// // VIEW_SECRET (or VIEW_SECRET_FILE) holds at least 32 random bytes.
    /// let client = Client::from_env()?.views_secret_from_env("VIEW_SECRET").build()?;
    /// # let _ = client;
    /// # Ok(())
    /// # }
    /// ```
    #[cfg(any(feature = "gateway", feature = "flows"))]
    pub fn views_secret_from_env(mut self, variable: &str) -> Self {
        self.views_secret = Some(views_key_from(variable, |name| std::env::var(name).ok()));
        self
    }

    /// Registers flows: one or a tuple of them, such as `#[flow]` functions.
    /// Handlers can then start them and the answers to their prompts reach
    /// them, also after a restart; see [`Router::flows`] and
    /// [`flow`](mod@crate::flow). Needs a [`store`](Self::store) and a
    /// [`custom_id_signer`](Self::custom_id_signer).
    ///
    /// [`Router::flows`]: super::Router::flows
    #[cfg(feature = "flows")]
    pub fn flows(mut self, flows: impl crate::flow::IntoFlows) -> Self {
        for flow in flows.into_flows() {
            self.setup.add_flow(flow);
        }
        self
    }

    /// Adds `plugin`: runs its [`build`](crate::plugin::Plugin::build) at
    /// once, which registers the plugin's commands, handlers, middleware,
    /// state and intents on this builder. Plugins set up in the order they
    /// are added. See the [`plugin`](crate::plugin) module.
    ///
    /// A plugin's problems surface from [`build`](Self::build) together
    /// with all others: a failed plugin `build`, a plugin added twice (two
    /// plugins with the same [name](crate::plugin::Plugin::name)) and a
    /// missing [dependency](crate::plugin::App::depends_on).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// struct Greeter;
    ///
    /// impl Plugin for Greeter {
    ///     fn build(self, app: &mut App) -> Result {
    ///         app.intents(Intents::GUILD_MEMBERS);
    ///         Ok(())
    ///     }
    /// }
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .plugin(Greeter)
    ///     .build()
    ///     .expect("a valid setup");
    /// assert!(client.intents().contains(Intents::GUILD_MEMBERS));
    /// ```
    pub fn plugin(mut self, plugin: impl crate::plugin::Plugin) -> Self {
        crate::plugin::add(&mut self.setup, plugin);
        self
    }

    /// Adds a closure as a plugin: a setup that needs no type of its own.
    /// It runs at once, like a [`plugin`](Self::plugin)'s
    /// [`build`](crate::plugin::Plugin::build), and everything it registers
    /// belongs to its own plugin scope (its middleware and error handlers
    /// apply to its own commands).
    ///
    /// The closure is named after its type, which is the path of the
    /// function it is written in, in [`BuildError`] messages. Several
    /// closures may share that name, so closures are not checked for being
    /// added twice, and no plugin can
    /// [depend on](crate::plugin::App::depends_on) one.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .plugin_fn(|app: &mut App| {
    ///         app.intents(Intents::GUILD_MESSAGES);
    ///         Ok(())
    ///     })
    ///     .build()
    ///     .expect("a valid setup");
    /// assert!(client.intents().contains(Intents::GUILD_MESSAGES));
    /// ```
    ///
    /// [`BuildError`]: super::BuildError
    pub fn plugin_fn(
        mut self,
        build: impl FnOnce(&mut crate::plugin::App<'_>) -> Result + 'static,
    ) -> Self {
        crate::plugin::add_fn(&mut self.setup, build);
        self
    }

    /// Sets what the in-memory cache keeps. The cache is on by default
    /// with [`CachePolicy::default`](rda_cache::CachePolicy::default); it
    /// is filled from gateway events, so the client adds the intents the
    /// policy's [`required_intents`](rda_cache::CachePolicy::required_intents)
    /// names. Privileged ones (`GUILD_MEMBERS` for members besides the bot
    /// and other users in thread member lists, `GUILD_PRESENCES` for
    /// presences) are not added: ask for them with
    /// [`intents`](Self::intents); `build` logs a warning for each one the
    /// policy needs that is missing, saying which data stays incomplete.
    ///
    /// A second call replaces the first policy as a whole; it does not add
    /// to it.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::cache::{CachePolicy, CacheResource};
    /// use rda::prelude::*;
    ///
    /// let policy = CachePolicy::default()
    ///     .resource(CacheResource::Bans, true)
    ///     .resource(CacheResource::Presences, true);
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .cache(policy)
    ///     .build()
    ///     .expect("a valid setup");
    /// assert!(client.intents().contains(Intents::GUILD_MODERATION));
    /// // Privileged: only a warning until it is asked for.
    /// assert!(!client.intents().contains(Intents::GUILD_PRESENCES));
    /// ```
    #[cfg(feature = "cache")]
    pub fn cache(mut self, policy: rda_cache::CachePolicy) -> Self {
        self.cache = Some(policy);
        self
    }

    /// Turns the cache off, for bots that never read it. Handlers that take
    /// the cache then fail with an internal error.
    #[cfg(feature = "cache")]
    pub fn without_cache(mut self) -> Self {
        self.cache = None;
        self
    }

    /// Turns the permission preflight on or off (it is on by default when
    /// the client has a cache).
    ///
    /// With it on, the mutating helpers of [`ext`](crate::ext) called
    /// through a handler context (`channel.send(&ctx, ..)`,
    /// `message.pin(&ctx)`, ...) first check against the cache whether
    /// Discord would refuse the request for lack of permissions. When the
    /// bot is known to lack a permission, nothing is sent and the helper
    /// fails with a [`MissingPermissions`](crate::error::ErrorKind::MissingPermissions)
    /// user error that says what is missing. When the cache cannot tell
    /// (data missing, channel obfuscated), the request is sent. See
    /// [`helpers::preflight`](crate::helpers::preflight).
    ///
    /// The preflight never grants permission; it only saves requests that
    /// are certain to fail. It needs the cache: with
    /// [`without_cache`](Self::without_cache) it does nothing. Helpers
    /// called with the bare [`Http`] client never
    /// check.
    ///
    /// Turn it off with `.preflight(false)` to send every request and let
    /// Discord decide, for example when a test checks how a handler copes
    /// with Discord's own 403 answers.
    ///
    /// [`Http`]: super::Http
    #[cfg(feature = "cache")]
    pub fn preflight(mut self, enabled: bool) -> Self {
        self.preflight = enabled;
        self
    }

    /// Whether the client repairs suspect cached guilds over REST (on by
    /// default).
    ///
    /// A guild becomes [`Suspect`](rda_cache::GuildCacheState::Suspect)
    /// when applying an event to it failed, so its cached data may be torn
    /// and permission checks against it answer `Unknown`. With this on, the
    /// client fetches such a guild again with
    /// [`helpers::refresh_guild`](crate::helpers::refresh_guild) (the
    /// guild, its channels, its active threads and the bot's member) until
    /// it is [`Partial`](rda_cache::GuildCacheState::Partial) (its
    /// structure restored), it leaves the cache, or a new session's
    /// `GUILD_CREATE` replaces it. A `Partial` guild is not fetched again;
    /// its next `GUILD_CREATE` makes it `Ready`:
    ///
    /// - A guild is fetched at most once a second, counted from the end of
    ///   its previous refresh; at most two guilds are fetched at a time.
    /// - When gateway events changed the guild while it was fetched, the
    ///   refresh only fills gaps and the guild is fetched again.
    /// - A failed refresh is retried after 2, 4, 8, ... seconds, at most a
    ///   minute apart.
    /// - A guild the bot is no longer in (Discord answers `Unknown Guild`)
    ///   is removed from the cache and not fetched again; see
    ///   [`RefreshError::Gone`](crate::helpers::RefreshError::Gone).
    /// - Guilds that are loading or stale after a `READY` are not fetched:
    ///   their `GUILD_CREATE` replaces them.
    /// - A refresh restores the guild's structure and the bot's own member
    ///   only. Other members, voice states and presences stay as they were
    ///   until the guild's next `GUILD_CREATE` (see
    ///   [`helpers::refresh_guild`](crate::helpers::refresh_guild) for
    ///   why); load members with
    ///   [`Client::request_members`](crate::client::Client::request_members)
    ///   if the bot needs them sooner.
    ///
    /// Each refresh counts in the `cache_refresh_total{outcome}` metric
    /// (`fetched`, `failed` or `gone`). Turn this off to repair guilds
    /// yourself, or to send no REST requests the bot did not ask for.
    /// Without the cache it does nothing.
    #[cfg(feature = "cache")]
    pub fn cache_refresh(mut self, enabled: bool) -> Self {
        self.cache_refresh = enabled;
        self
    }

    /// Uses `locales` for translations (see [`i18n`](mod@crate::i18n)):
    /// [`build`](Self::build) fills in every command's names, descriptions
    /// and choice names from the `cmd-...` keys (`user-cmd-...`,
    /// `msg-cmd-...` and `entry-cmd-...` for menus and entry points), and
    /// handlers translate
    /// messages with [`Ctx::t`](crate::interaction::ctx::Ctx::t).
    /// Translations set in code win. Translated names are checked like the
    /// default ones, so a bad one makes `build()` fail with the command
    /// named.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # fn run(token: rda::model::secret::Token) -> Result<(), Box<dyn std::error::Error>> {
    /// use rda::i18n::Locales;
    ///
    /// let client = rda::client::Client::builder(token)
    ///     .locales(Locales::from_dir("locales", "en-US")?)
    ///     .build()?;
    /// # Ok(()) }
    /// ```
    #[cfg(feature = "i18n")]
    pub fn locales(mut self, locales: crate::i18n::Locales) -> Self {
        self.locales = Some(locales);
        self
    }

    /// Provides a shared value to every handler (a `State<T>` parameter);
    /// see [`Router::state`].
    ///
    /// [`build`](Self::build) logs a warning for each command, component,
    /// modal and event handler with a `State<T>` parameter that neither the
    /// bot nor a plugin provides, since every use of it would fail. An
    /// `Option<State<T>>` is `None` then and gives no warning.
    ///
    /// [`Router::state`]: super::Router::state
    pub fn state<T: Send + Sync + 'static>(mut self, value: T) -> Self {
        self.setup.set_state(value);
        self
    }

    /// Gives the resolver chain an external store to ask between the
    /// in-memory cache and a REST request, such as the cache projection a
    /// gateway proxy writes to Redis; see [`Router::external_store`].
    /// Without one, `ctx.resolve()` asks the cache, then Discord.
    ///
    /// # Examples
    ///
    /// A worker that reads the guilds its partitions do not hold from the
    /// gateway proxy's projection passes
    /// `rda::redis::RedisCacheProjection::new(redis_store)` (feature
    /// `redis`) here; any [`ExternalStore`](rda_cache::ExternalStore)
    /// works:
    ///
    /// ```no_run
    /// use rda::cache::ExternalStore;
    /// use rda::client::Client;
    /// use rda::model::secret::Token;
    ///
    /// fn client(token: Token, store: impl ExternalStore) -> Result<Client, rda::client::BuildError> {
    ///     Client::builder(token).external_store(store).build()
    /// }
    /// ```
    ///
    /// [`Router::external_store`]: super::Router::external_store
    #[cfg(feature = "cache")]
    pub fn external_store(mut self, store: impl rda_cache::ExternalStore) -> Self {
        self.setup
            .change_router(|router| router.external_store(store));
        self
    }

    /// Replaces the memo in which the resolver chain keeps guilds,
    /// channels and threads it fetched over REST (10 seconds and 1000 of
    /// each kind by default); see [`Router::resolver_memo`] and
    /// [`RestMemo`](crate::resolve::RestMemo). Gateway events that change
    /// a remembered value make the client forget it.
    ///
    /// [`Router::resolver_memo`]: super::Router::resolver_memo
    #[cfg(feature = "cache")]
    pub fn resolver_memo(mut self, memo: crate::resolve::RestMemo) -> Self {
        self.setup
            .change_router(|router| router.resolver_memo(memo));
        self
    }

    /// Gives the bot a durable [`Store`](crate::store::Store), which
    /// features that keep state use, such as
    /// [`GuildConfig`](crate::config::GuildConfig) and plugin toggles.
    /// Handlers can also take it as `State<Store>`.
    ///
    /// The client also keeps its crash-loop protection there: when a run
    /// stops with an error its owner must fix (a rejected token, intents
    /// Discord does not allow, a wrong shard setting), the next start with
    /// the same token and the same intents and shards waits before it
    /// contacts Discord: 1 minute, doubling with each such error in a row,
    /// up to 30 minutes, counted from the failure in the store's time. In
    /// the meantime [`health`](Client::health) shows
    /// [`Fatal`](crate::health::HealthState::Fatal) with the last reason
    /// while liveness still passes. A start with other intents or shards,
    /// or another token, does not wait; the record is deleted once a run
    /// was fully ready, and expires after a day; `rda fatal clear` deletes
    /// it by hand once the cause is fixed. Without a store the protection
    /// lasts for the process only: the exit code and readiness tell the
    /// orchestrator.
    pub fn store(self, store: crate::store::Store) -> Self {
        self.state(store)
    }

    /// Runs `jobs` while the client runs: a [`Worker`](crate::jobs::Worker)
    /// with the default settings starts with the shards, its jobs reach
    /// the client's REST client and shared state through their
    /// [`JobCtx`](crate::jobs::JobCtx), and on shutdown it lets running
    /// jobs finish for up to 5 seconds and puts the rest back. Handlers
    /// enqueue with a `State<Jobs>` parameter. See [`jobs`](crate::jobs).
    ///
    /// `jobs` is one [`job`](crate::job) function, a tuple of them
    /// (`.jobs((remind, cleanup))`) or a [`Jobs`](crate::jobs::Jobs)
    /// registry. Later calls, and plugins, add to the jobs given before;
    /// the bot has one `Jobs`. Its store is the one of the first `Jobs`
    /// registry given, or else the bot's [`store`](Self::store), which may
    /// be given before or after this call.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::jobs::{Job, JobCtx};
    /// use rda::prelude::*;
    /// use rda::store::Store;
    ///
    /// /// Sends a reminder.
    /// #[rda::job]
    /// async fn remind(ctx: JobCtx, Job(text): Job<String>) -> Result {
    ///     let _ = (ctx, text);
    ///     Ok(())
    /// }
    ///
    /// # #[cfg(feature = "redis")]
    /// # async fn run(token: rda::model::secret::Token) -> rda::Result {
    /// let store = Store::redis("redis://127.0.0.1/").await?;
    /// Client::builder(token).store(store).jobs(remind).run().await
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// When two jobs of this call have the same name, a name is invalid or
    /// a payload version is 0 (see
    /// [`Jobs::register`](crate::jobs::Jobs::register)). A job with the
    /// name of one given before, and a job function given without any
    /// store, are reported by [`build`](Self::build).
    pub fn jobs(mut self, jobs: impl crate::jobs::IntoJobs) -> Self {
        self.setup.add_jobs(jobs);
        self
    }

    /// Runs `tasks` while the client runs: a
    /// [`Runner`](crate::tasks::Runner) starts with the shards, its tasks
    /// reach the client's REST client and shared state through their
    /// [`TaskCtx`](crate::tasks::TaskCtx), and on shutdown running tasks
    /// are told to stop and get 5 seconds to finish. See
    /// [`tasks`](crate::tasks).
    ///
    /// `tasks` is one [`task`](crate::task) function, a tuple of them
    /// (`.tasks((cleanup, report))`) or a [`Tasks`](crate::tasks::Tasks)
    /// registry. Later calls, and plugins, add to the tasks given before.
    ///
    /// # Panics
    ///
    /// When two tasks have the same name, a name is invalid or a task's
    /// options cannot work (see
    /// [`Tasks::register`](crate::tasks::Tasks::register)).
    pub fn tasks(mut self, tasks: impl crate::tasks::IntoTasks) -> Self {
        self.setup.add_tasks(tasks, None);
        self
    }

    /// Registers an event handler: an async function or closure taking an
    /// event type such as [`MessageCreate`](crate::event::MessageCreate),
    /// then up to six values such as [`EventCtx`](crate::event::EventCtx)
    /// or `State<T>` ([`FromEventCtx`](crate::event::FromEventCtx)). The intents
    /// the event needs are added to the client's. See the
    /// [`event`](crate::event) module.
    pub fn on<E: Event, M>(mut self, handler: impl EventFn<E, M>) -> Self {
        self.setup.add_handler(handler);
        self
    }

    /// Calls `handler` with each error of an event handler, to post it in a
    /// channel for example: what [`on_error`](Self::on_error) is for commands.
    /// [`EventErrorCtx`](crate::event::EventErrorCtx) has the error, the event,
    /// the plugin and the function, the shared values and the REST client. A
    /// handler that panics or runs longer than
    /// [`event_handler_timeout`](Self::event_handler_timeout) comes as an
    /// error too (the latter as
    /// [`ErrorKind::HandlerTimeout`](crate::error::ErrorKind::HandlerTimeout)).
    ///
    /// Without it these errors are logged, like those of commands: errors made
    /// for a user at INFO, all others at WARN, or on standard error when no
    /// `tracing` subscriber is installed. With it, an error is dealt with when
    /// `handler` returns `Ok`; one that it returns, such as with
    /// [`propagate`](crate::event::EventErrorCtx::propagate), is logged. So is
    /// a panic of `handler`, with the text of the error it was given.
    ///
    /// A plugin's own [`App::on_event_error`](crate::plugin::App::on_event_error)
    /// comes first. The next event of the same channel, server or member waits
    /// for `handler`, which has the time limit of an event handler. A client
    /// has one such handler: a second call replaces the first, and
    /// [`build`](Self::build) logs a warning.
    ///
    /// ```
    /// use rda::event::EventErrorCtx;
    /// use rda::prelude::*;
    ///
    /// # let builder = Client::builder(Token::new("token").unwrap());
    /// let log = ChannelId::new(20).unwrap();
    /// let builder = builder.on_event_error(move |failed: EventErrorCtx| async move {
    ///     let module = failed.plugin().unwrap_or("the bot");
    ///     let text = format!("{} failed in {module}: {}", failed.event(), failed.error());
    ///     log.send(failed.ctx(), text).await?;
    ///     // Logged as well.
    ///     failed.propagate()
    /// });
    /// # let _ = builder;
    /// ```
    pub fn on_event_error<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(crate::event::EventErrorCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        let handler = crate::event::owned::on_failure(handler);
        if self.setup.events.set_on_failure(None, handler) {
            self.replaced.push("on_event_error");
        }
        self
    }

    /// How long an event handler may work before it is dropped and
    /// reported to [`on_event_error`](Self::on_event_error): one minute by
    /// default ([`DEFAULT_HANDLER_TIMEOUT`]). It holds for each handler of
    /// an event, and for prefix commands.
    ///
    /// The time a handler waits in [`wait_for`], [`collect`] or a prompt
    /// does not count, and after a wait the limit starts again. Handlers of
    /// commands, buttons and forms have a limit of their own,
    /// [`interaction_timeout`](Self::interaction_timeout).
    ///
    /// Raise it only when a handler really needs longer: the next events of
    /// the same channel, server or member wait for it. Long work is better
    /// off in a [job](crate::jobs) or a task of its own.
    ///
    /// [`DEFAULT_HANDLER_TIMEOUT`]: crate::client::DEFAULT_HANDLER_TIMEOUT
    /// [`wait_for`]: crate::event::EventCtx::wait_for
    /// [`collect`]: crate::event::EventCtx::collect
    pub fn event_handler_timeout(mut self, limit: Duration) -> Self {
        self.event_handler_timeout = limit;
        self
    }

    /// How long a handler of a slash command, button, menu or form may run
    /// before it is cancelled and reported to [`on_error`](Self::on_error) as
    /// [`ErrorKind::HandlerTimeout`](crate::error::ErrorKind::HandlerTimeout):
    /// 14 minutes by default ([`DEFAULT_INTERACTION_TIMEOUT`]), a little less
    /// than the 15 minutes in which Discord accepts answers. A longer limit
    /// is possible, but answers after those 15 minutes fail.
    ///
    /// Unlike in [`event_handler_timeout`](Self::event_handler_timeout), the
    /// time spent waiting for a user counts: a prompt or a wait for a click
    /// ends shortly before the limit, whatever timeout it has, so a low limit
    /// shortens them. Autocomplete handlers always get
    /// [`AUTOCOMPLETE_TIMEOUT`], and prefix commands follow the limit for
    /// events.
    ///
    /// For a limit on some commands only, use the
    /// [`Timeout`](crate::middleware::Timeout) middleware.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// let builder =
    ///     Client::builder(Token::new("token").unwrap()).interaction_timeout(mins(2));
    /// # let _ = builder;
    /// ```
    ///
    /// [`DEFAULT_INTERACTION_TIMEOUT`]: crate::interaction::DEFAULT_INTERACTION_TIMEOUT
    /// [`AUTOCOMPLETE_TIMEOUT`]: crate::interaction::AUTOCOMPLETE_TIMEOUT
    pub fn interaction_timeout(mut self, limit: Duration) -> Self {
        self.interaction_timeout = limit;
        self
    }

    /// The most event handlers that run at once: 256 by default
    /// ([`DEFAULT_MAX_CONCURRENT_HANDLERS`]). More events wait for their
    /// turn. Handlers that wait for a user or an event do not count.
    ///
    /// When more than half of the places are taken, one server gets at most
    /// a quarter of them on top of what it has, so a raid in one server
    /// does not hold up the others.
    ///
    /// [`DEFAULT_MAX_CONCURRENT_HANDLERS`]: crate::client::DEFAULT_MAX_CONCURRENT_HANDLERS
    pub fn max_concurrent_handlers(mut self, limit: NonZeroUsize) -> Self {
        self.max_concurrent_handlers = limit;
        self
    }

    /// The most handlers of commands, buttons, menus and forms that run at
    /// once: 128 by default ([`DEFAULT_MAX_CONCURRENT_INTERACTIONS`]). They
    /// have places of their own, so events never hold them up. Handlers
    /// that wait for a user (a prompt, a form, a click) do not count.
    ///
    /// The log warns when interactions wait longer than a second because
    /// every place is taken.
    ///
    /// [`DEFAULT_MAX_CONCURRENT_INTERACTIONS`]: crate::interaction::DEFAULT_MAX_CONCURRENT_INTERACTIONS
    pub fn max_concurrent_interactions(mut self, limit: NonZeroUsize) -> Self {
        self.max_concurrent_interactions = limit;
        self
    }

    /// Sets who the bot's messages may ping when a message chose nothing
    /// itself, replacing the default of nobody. A message that sets
    /// [`Reply::mentions`](rda_http::builders::Reply::mentions) or pings
    /// someone with [`Reply::ping`](rda_http::builders::Reply::ping) keeps
    /// its own choice.
    ///
    /// It applies to the messages the outgoing middleware see (see
    /// [`point::Outgoing`](crate::middleware::point::Outgoing)); calls on
    /// the [`Http`] client directly keep the per-message default.
    ///
    /// ```
    /// use rda::builders::AllowedMentions;
    /// use rda::prelude::*;
    ///
    /// // Lets messages ping users written in their text, never roles or
    /// // @everyone.
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .allowed_mentions(AllowedMentions::none().all_users())
    ///     .build()
    ///     .unwrap();
    /// # let _ = client;
    /// ```
    ///
    /// [`Http`]: super::Http
    pub fn allowed_mentions(self, mentions: rda_http::builders::AllowedMentions) -> Self {
        self.middleware(crate::middleware::outgoing(
            move |reply: rda_http::builders::Reply, next| {
                next.run(reply.default_mentions(mentions.clone()))
            },
        ))
    }

    /// Adds a middleware: code that runs around every event, command,
    /// component click or outgoing reply, depending on its point. Make one
    /// with [`middleware::event`](crate::middleware::event),
    /// [`command`](crate::middleware::command),
    /// [`component`](crate::middleware::component) or
    /// [`outgoing`](crate::middleware::outgoing), or implement
    /// [`Middleware`](crate::middleware::Middleware) for your own type.
    ///
    /// Middleware of one point run in the order they are added, the first
    /// one outermost. A middleware that does not call `next.run(..)`
    /// stops the call; see the [`middleware`](crate::middleware) module.
    pub fn middleware<I: crate::middleware::Invocation>(
        mut self,
        middleware: impl crate::middleware::Middleware<I>,
    ) -> Self {
        self.setup.add_middleware(middleware);
        self
    }

    /// Sets how messages invoke prefix commands (`#[command(prefix)]`):
    /// the prefixes, the bot mention and what ephemeral answers do; see
    /// [`prefix`](crate::interaction::prefix). Without it, prefix commands
    /// use [`PrefixConfig::new`](crate::interaction::prefix::PrefixConfig::new):
    /// only the bot mention invokes them.
    ///
    /// Prefixes need the privileged
    /// [`Intents::MESSAGE_CONTENT`] intent, added with
    /// [`intents`](Self::intents); without it Discord hides the text of
    /// most messages, and [`build`](Self::build) logs a warning. The
    /// message intents themselves are added by the client.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::interaction::prefix::PrefixConfig;
    /// use rda::prelude::*;
    ///
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .prefix(PrefixConfig::new().prefix("!"))
    ///     .intents(Intents::GUILDS | Intents::MESSAGE_CONTENT)
    ///     .build()
    ///     .unwrap();
    /// # let _ = client;
    /// ```
    pub fn prefix(mut self, config: crate::interaction::prefix::PrefixConfig) -> Self {
        self.prefix = Some(config);
        self
    }

    /// Lets the bot's own messages reach
    /// [`MessageCreate`](crate::event::MessageCreate) handlers, event
    /// streams and waits. Off by default, so a bot that answers messages
    /// cannot answer itself, and a wait for the next message of a channel
    /// does not end with the bot's own question.
    ///
    /// This is about messages the bot's user wrote. Messages of webhooks
    /// always reach the handlers, also of webhooks the bot made; tell them by
    /// their `webhook_id`.
    pub fn include_own_messages(self) -> Self {
        self.include_own_messages_if(true)
    }

    /// Lets the bot's own messages reach `MessageCreate` handlers like
    /// [`include_own_messages`](Self::include_own_messages) if `condition`
    /// is true and filters them out (the default) if it is false.
    pub fn include_own_messages_if(mut self, condition: bool) -> Self {
        self.include_own_messages = condition;
        self
    }

    /// Runs `handler` when the bot has stopped: after the last handler,
    /// task and job has ended, or the ten seconds that
    /// [`run`](Client::run) gives them are over.
    ///
    /// The [`Shutdown`](crate::event::Shutdown) event comes when the
    /// shutdown begins, beside handlers that still run. This is the place
    /// to save what those handlers collected in memory. Nothing can be sent
    /// to Discord any more. Handlers run one after the other in the order
    /// they were added, and all together have five seconds; an error is
    /// logged.
    ///
    /// ```no_run
    /// use std::sync::atomic::{AtomicU64, Ordering};
    ///
    /// use rda::client::Stopped;
    /// use rda::prelude::*;
    ///
    /// #[derive(Default)]
    /// struct Messages {
    ///     seen: AtomicU64,
    /// }
    ///
    /// # fn build() -> Result {
    /// let client = Client::from_env()?
    ///     .state(Messages::default())
    ///     .on(async |_: MessageCreate, State(messages): State<Messages>| {
    ///         messages.seen.fetch_add(1, Ordering::Relaxed);
    ///         Ok(())
    ///     })
    ///     .on_stopped(async |stopped: Stopped| {
    ///         let messages = stopped.state::<Messages>()?;
    ///         std::fs::write("messages.txt", messages.seen.load(Ordering::Relaxed).to_string())?;
    ///         Ok(())
    ///     });
    /// # Ok(()) }
    /// ```
    pub fn on_stopped<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(Stopped) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result> + Send + 'static,
    {
        self.setup.add_on_stopped(handler);
        self
    }

    /// Handles errors that handlers return, instead of the default answer;
    /// see [`Router::on_error`].
    ///
    /// A client has one such handler, unlike the handlers of
    /// [`on`](Self::on), which add up: a second call replaces the first, and
    /// [`build`](Self::build) logs a warning. To handle the errors of some
    /// commands differently, give a command, group or plugin an error
    /// handler of its own (see [`scope`](crate::interaction::scope)).
    ///
    /// [`Router::on_error`]: super::Router::on_error
    pub fn on_error(mut self, handler: impl ErrorHandler) -> Self {
        if self.setup.router.has_error_handler() {
            self.replaced.push("on_error");
        }
        self.setup.router = self.setup.router.on_error(handler);
        self
    }

    /// Adds the intents needed to receive `E` without a handler, for an
    /// [`events`](Client::events) stream or waits on `E`. A handler
    /// registered with [`on`](Self::on) adds its intents by itself; a
    /// stream opened on the built client cannot, because the intents are
    /// fixed when the client connects.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # async fn run() -> Result<(), Box<dyn std::error::Error>> {
    /// let client = Client::builder(Token::from_env()?)
    ///     .listen::<GuildMemberAdd>()
    ///     .build()?;
    /// let mut joins = client.events::<GuildMemberAdd>();
    /// # let _ = joins;
    /// # Ok(()) }
    /// ```
    pub fn listen<E: Event>(mut self) -> Self {
        self.setup.add_intents(
            crate::event::intents_of::<E>(),
            format!("`listen::<{}>()`", crate::event::event_name::<E>()),
        );
        self
    }

    /// Sets the gateway intents: which events Discord sends. Interactions
    /// need none; the default is [`Intents::GUILDS`]. The intents of the
    /// [event handlers](Self::on) are added to these. Privileged intents
    /// must also be enabled in the developer portal.
    ///
    /// This replaces only the intents set here before: the intents added
    /// by [`listen`](Self::listen) and by [plugins](Self::plugin) stay.
    pub fn intents(mut self, intents: Intents) -> Self {
        self.intents = intents;
        self
    }

    /// Leaves out `intents`, whoever asked for them.
    ///
    /// Some events come from servers and from direct messages, and a
    /// handler for them asks for both. A bot that only works in servers
    /// can leave the direct messages out, so Discord never sends them:
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # fn build() -> Result {
    /// let client = Client::from_env()?
    ///     .on(async |message: MessageDelete| {
    ///         println!("deleted: {}", message.id);
    ///         Ok(())
    ///     })
    ///     .without_intents(Intents::DIRECT_MESSAGES);
    /// # Ok(()) }
    /// ```
    ///
    /// Handlers that need an intent that is left out get no events for it,
    /// without a warning. Calling it again leaves out more.
    pub fn without_intents(mut self, intents: Intents) -> Self {
        self.left_out |= intents;
        self
    }

    /// Sets the owners of `owners_only` commands to `users`.
    ///
    /// Without it, the client reads the owners from the application when
    /// it starts: for an application that belongs to a team, the team's
    /// owner and its accepted members with the admin or developer role
    /// (who can reset the bot's token anyway); read-only members and
    /// members who have not accepted the invitation are not owners. An
    /// application without a team has its owner. Use this to choose other
    /// people, such as only some of the team's members, or in tests.
    pub fn owners(mut self, users: impl IntoIterator<Item = UserId>) -> Self {
        let skip = self.owners.skip_permissions();
        self.owners = crate::interaction::command::Owners::new(users);
        self.owners.set_skip_permissions(skip);
        self
    }

    /// Lets the bot's [`owners`](Self::owners) use commands without the
    /// permissions these ask of their users (`user_permissions`, and the
    /// `default_permissions` of prefix commands). Off by default.
    ///
    /// It helps the people who run the bot to look at its commands in a
    /// server where they have no special role. Think twice before turning
    /// it on: such a command does what it does with the bot's permissions,
    /// so an owner can ban or purge through the bot in every server it is
    /// in, and the server's admins do not know. Each use that passes this
    /// way is logged at info level.
    ///
    /// Everything else still counts: what the bot itself needs
    /// (`bot_permissions`), required SKUs, `check` functions, `guild_only`,
    /// and what Discord enforces for slash commands before the bot hears
    /// of them (`default_permissions` and the server's own settings).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// # fn build() -> Result {
    /// let client = Client::from_env()?.owners_skip_permissions(true);
    /// # Ok(()) }
    /// ```
    pub fn owners_skip_permissions(self, skip: bool) -> Self {
        self.owners.set_skip_permissions(skip);
        self
    }

    /// Syncs the commands to this guild instead of globally in debug
    /// builds, where changes show at once. Release builds sync globally.
    ///
    /// This is one of three ways to set the dev guild, and the one that
    /// wins: [`Client::from_env`] sets it from the `RDA_DEV_GUILD`
    /// environment variable (and refuses a value that is not a guild ID),
    /// and a [configuration](Self::config) supplies its `dev_guild`
    /// setting when none is set in code. The builder itself never reads
    /// the environment: a client started with [`Client::builder`] and no
    /// configuration syncs globally unless this method is called, whatever
    /// `RDA_DEV_GUILD` holds.
    ///
    /// Commands synced to the dev guild stay there after the bot moves to
    /// global commands, so the guild shows them twice; remove them once
    /// with [`Http::clear_commands`](rda_http::client::Http::clear_commands).
    ///
    /// An entry point command is not synced to the dev guild: Discord
    /// accepts it only as a global command.
    pub fn dev_guild(mut self, guild: GuildId) -> Self {
        self.dev_guild = Some(guild);
        self
    }

    /// Chooses what a debug build that syncs to the
    /// [dev guild](Self::dev_guild) does with the global commands; see
    /// [`DevMode`]. The default is [`DevMode::GuildOnly`]. Release builds
    /// sync globally and ignore it.
    pub fn dev_mode(mut self, mode: DevMode) -> Self {
        self.dev_mode = mode;
        self
    }

    /// Lets the startup command sync remove more than 20% (and more than
    /// three) of the registered commands. Without it, such a sync is
    /// refused: the client logs an error, leaves the registered commands as
    /// they are and starts, which protects against a deployment that lost
    /// most of its commands by mistake, and lets an older version start
    /// again after a rollback. Commands it does not know answer that they
    /// are not available. Turn this on for the deployment that removes
    /// commands on purpose.
    pub fn allow_command_mass_delete(self) -> Self {
        self.allow_command_mass_delete_if(true)
    }

    /// Allows a mass delete like
    /// [`allow_command_mass_delete`](Self::allow_command_mass_delete) if
    /// `condition` is true and keeps the guard if it is false. Use it when
    /// the deployment decides, for example through an environment
    /// variable set for the one release that removes commands.
    pub fn allow_command_mass_delete_if(mut self, condition: bool) -> Self {
        self.allow_mass_delete = condition;
        self
    }

    /// Refuses replies with accessibility problems instead of warning
    /// about them: images without alt text and button or option labels
    /// made only of emoji. Without it these are logged as warnings in
    /// debug builds and not checked in release builds. Turn it on in tests
    /// or CI so they fail; a refused reply is a validation error and
    /// nothing is sent.
    ///
    /// It applies to the REST client [`run`](Client::run) builds; with
    /// [`run_with_http`](Client::run_with_http), set
    /// [`HttpBuilder::strict_accessibility`](rda_http::client::HttpBuilder::strict_accessibility)
    /// on your client instead.
    pub fn strict_accessibility(self) -> Self {
        self.strict_accessibility_if(true)
    }

    /// Turns the [strict accessibility check](Self::strict_accessibility)
    /// on if `condition` is true and leaves it off (warnings only) if it is
    /// false. Use it to make CI strict while production only warns, for
    /// example from an environment variable.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// let in_ci = std::env::var_os("CI").is_some();
    /// let builder = Client::builder(Token::new("token").unwrap()).strict_accessibility_if(in_ci);
    /// # let _ = builder;
    /// ```
    pub fn strict_accessibility_if(mut self, condition: bool) -> Self {
        self.strict_accessibility = condition;
        self
    }

    /// Whether each new channel message without a
    /// [`nonce`](rda_http::builders::Reply::nonce) gets a random one, so
    /// that it is sent again after a network error or a server error of
    /// Discord and still posted once. On by default.
    ///
    /// It applies to the REST client [`run`](Client::run) builds; with
    /// [`run_with_http`](Client::run_with_http), set
    /// [`HttpBuilder::message_nonces`](rda_http::client::HttpBuilder::message_nonces)
    /// on your client instead.
    pub fn message_nonces(mut self, enabled: bool) -> Self {
        self.message_nonces = enabled;
        self
    }

    /// Lets a client with no commands remove the registered ones when it
    /// starts.
    ///
    /// By default, a client without commands does not sync at all: the
    /// commands registered with Discord (globally, or in the
    /// [dev guild](Self::dev_guild)) stay as they are. That keeps a bot
    /// that only handles events, or a second process of a bot whose
    /// commands another process registers, from failing to start or
    /// wiping them. With this set, such a client makes the registered
    /// commands match its empty list instead, removing every one of them
    /// except an Activity's entry point command (Discord refuses an
    /// overwrite without it). A client that has commands is not affected.
    ///
    /// To remove commands once without a client, use
    /// [`Http::clear_commands`](rda_http::client::Http::clear_commands).
    pub fn clear_commands_if_none(mut self) -> Self {
        self.clear_commands_if_none = true;
        self
    }

    /// Sets which process syncs the commands at start-up:
    /// [every one](CommandSyncPolicy::every_start) (the default), or only
    /// the [leader](CommandSyncPolicy::leader) among the processes that
    /// share a store, which the others follow without syncing.
    pub fn command_sync(mut self, policy: CommandSyncPolicy) -> Self {
        self.command_sync = policy;
        self
    }

    /// Serves the client's [health](crate::health) over HTTP on `address`,
    /// for probes of an orchestrator such as Kubernetes. Off by default.
    ///
    /// The server starts with [`Client::run`] and stops when the client
    /// stops. It answers `GET` and `HEAD` requests:
    ///
    /// - `/healthz`: liveness. `200` while the client runs, `503` once it
    ///   stopped or hit a fatal error.
    /// - `/readyz`: readiness. `200` while every shard is ready (or was
    ///   ready less than [`READINESS_GRACE`](crate::health::READINESS_GRACE)
    ///   ago), `503` otherwise.
    ///
    /// The body is the status word: `ok`, `degraded` (the check passes but
    /// the client is not fully ready) or `unhealthy` (the check fails). On a
    /// loopback address (`127.0.0.1`, `::1`) the body also lists the
    /// [state](crate::health::HealthState) and every shard's readiness;
    /// on other addresses it is the word alone, so the server reveals
    /// nothing else. Other paths get `404`, other methods `405`.
    ///
    /// - `/metrics`: the client's [metrics](Client::metrics_text) in the
    ///   Prometheus text format, for a Prometheus server to scrape. Served
    ///   on a loopback address only, unless
    ///   [`metrics_public`](Self::metrics_public) allows it on others; a
    ///   server on another address answers `404` and logs a warning at
    ///   start-up.
    ///
    /// Do not expose this port to the internet: bind it to loopback, or to
    /// a private interface only the orchestrator can reach (in a container,
    /// `0.0.0.0` with the port left unpublished). Port `0` picks a free
    /// port; [`Client::health_address`] tells which.
    ///
    /// ```
    /// # use rda::client::Client;
    /// # use rda_model::secret::Token;
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .health_server(([127, 0, 0, 1], 8080))
    ///     .build()
    ///     .expect("a valid setup");
    /// # let _ = client;
    /// ```
    pub fn health_server(mut self, address: impl Into<SocketAddr>) -> Self {
        self.health_address = Some(address.into());
        self
    }

    /// Serves `/metrics` on a [health server](Self::health_server) bound
    /// to a non-loopback address too. Off by default.
    ///
    /// The metrics hold no secrets or user data (labels are route
    /// templates, event and command names, never IDs), but they describe
    /// the bot's traffic in detail, so they are not served beyond the
    /// machine unless asked for. Turn this on when Prometheus scrapes the
    /// bot over a private network, such as a pod IP in Kubernetes or a
    /// container network, and keep the port unreachable from the internet.
    pub fn metrics_public(self) -> Self {
        self.metrics_public_if(true)
    }

    /// Serves `/metrics` beyond the machine like
    /// [`metrics_public`](Self::metrics_public) if `condition` is true and
    /// only on loopback (the default) if it is false. Use it when the
    /// deployment decides, such as in a container but not on a developer
    /// machine.
    pub fn metrics_public_if(mut self, condition: bool) -> Self {
        self.metrics_public = condition;
        self
    }

    /// Sends the client's metrics to `sink` as well, such as another
    /// metrics system's adapter: `rda::metrics::MetricsFacade` (feature
    /// `metrics-025`) for the `metrics` 0.25 facade.
    ///
    /// The client's own [registry](Client::metrics) stays in place and
    /// keeps serving `/metrics`; it passes every value it records on to
    /// `sink` (see [`Registry::with_forward`]). The gauges that describe
    /// the client's state (shard states, degraded modes, cache sizes, job
    /// queues, ...) are otherwise read only when `/metrics` is rendered,
    /// so with a sink the client also reads them every
    /// [`METRICS_COLLECT_INTERVAL`] while it runs, for push-based systems
    /// that never scrape.
    ///
    /// A later call replaces the sink. Without one, a client built after
    /// `rda::telemetry::init_with` with OTLP export (feature `otel-033`)
    /// sends its metrics there.
    ///
    /// [`Registry::with_forward`]: rda_base::metrics::Registry::with_forward
    ///
    /// ```
    /// # use rda::client::Client;
    /// # use rda_model::secret::Token;
    /// use rda::metrics::Registry;
    ///
    /// // Any `MetricsSink` works; here a second in-memory registry.
    /// let client = Client::builder(Token::new("token").unwrap())
    ///     .metrics_sink(Registry::new())
    ///     .build()
    ///     .expect("a valid setup");
    /// # let _ = client;
    /// ```
    ///
    /// [`METRICS_COLLECT_INTERVAL`]: super::METRICS_COLLECT_INTERVAL
    pub fn metrics_sink(mut self, sink: impl rda_base::metrics::MetricsSink) -> Self {
        self.metrics_sink = Some(Arc::new(sink));
        self
    }

    /// The presence (status and activities) the bot shows from the moment
    /// each shard connects; it goes out with IDENTIFY, so there is no
    /// moment without it. Without one, Discord shows the bot online with no
    /// activity. Change it later with [`Client::set_presence`]. A shard that
    /// resumes the session of an earlier run (`persist_sessions`) sends it
    /// right after the resume.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::client::{BotActivity, BotPresence, Client};
    /// use rda_model::secret::Token;
    ///
    /// let builder = Client::builder(Token::new("token").unwrap())
    ///     .presence(BotPresence::online().activity(BotActivity::listening("/help")));
    /// ```
    pub fn presence(mut self, presence: BotPresence) -> Self {
        self.presence = Some(presence);
        self
    }

    /// Requests the full member list of every guild that arrives without
    /// all of its members (off by default).
    ///
    /// Discord sends only some members in a guild's `GUILD_CREATE`: for a
    /// large guild only those online, with a role, a nickname or in voice;
    /// without the `GUILD_PRESENCES` intent only those in voice and the
    /// bot. With this on, the client sends a request for all members
    /// ([`MemberRequest::all`](crate::members::MemberRequest::all), with
    /// presences when the client has `GUILD_PRESENCES`) for each guild whose
    /// `GUILD_CREATE` holds fewer members than its member count, and for
    /// each guild restored over REST after its `GUILD_CREATE` was lost. The
    /// answers arrive as [`GuildMembersChunk`](crate::event::GuildMembersChunk)
    /// events and fill the cache, as far as its
    /// [member policy](rda_cache::CachePolicy::members) keeps members.
    ///
    /// The requests are paced so they never crowd out other gateway
    /// commands:
    ///
    /// - Each shard sends one request at a time, waits for its whole
    ///   answer (or its 10 second idle timeout), and starts the next one at
    ///   least a second later: at most half of the connection's outgoing
    ///   limit of 120 commands a minute, leaving the rest to presence,
    ///   voice and the bot's own member requests.
    /// - The full member list of a guild may be requested once every 30
    ///   seconds. A guild that is rate limited (by the client's own
    ///   limiter, or by a `RATE_LIMITED` event from Discord) waits and is
    ///   asked again when the wait is over; a guild whose full list the bot
    ///   requested itself is skipped.
    /// - A guild is asked for once per session. A request that fails or
    ///   times out is tried once more, then left until the next session.
    /// - While a shard is disconnected nothing is sent; a resumed session
    ///   goes on where it stopped (Discord replays the chunks that were
    ///   missed). A session resumed after a restart (`persist_sessions`)
    ///   goes on with the guilds whose restored members are fewer than the
    ///   guild has. A new session (`READY`) cancels the shard's requests and
    ///   empties its queue, because each guild's `GUILD_CREATE` arrives
    ///   again. A guild the bot leaves is dropped from the queue.
    ///
    /// Loading every member costs memory and startup time: a bot in many
    /// large guilds needs one answer per guild, each up to 1,000 members a
    /// chunk. Turn it on only when the bot needs every member cached (a
    /// member list, a search by name); for single members,
    /// [`Client::request_members`] or REST is cheaper. A worker that takes
    /// its events from an external source (`ClientBuilder::source`, with
    /// a broker feature) runs no shards and sends
    /// nothing.
    ///
    /// [`build`](Self::build) fails when this is on but the client lacks
    /// the privileged `GUILD_MEMBERS` intent, which every full member list
    /// request needs.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::client::Client;
    /// use rda_model::gateway::Intents;
    /// use rda_model::secret::Token;
    ///
    /// let builder = Client::builder(Token::new("token").unwrap())
    ///     .intents(Intents::GUILDS | Intents::GUILD_MEMBERS)
    ///     .chunk_guilds();
    /// ```
    pub fn chunk_guilds(self) -> Self {
        self.chunk_guilds_if(true)
    }

    /// [`chunk_guilds`](Self::chunk_guilds) if `condition` is true, such as a
    /// setting of the bot; off if it is false.
    pub fn chunk_guilds_if(mut self, condition: bool) -> Self {
        self.chunk_guilds = condition;
        self
    }

    /// How long the client waits at shutdown for what still runs: event and
    /// command handlers, jobs and task runs. What is not done then ends with
    /// the process, and [`Client::run`] returns an error.
    ///
    /// Without this setting it is 10 seconds, or longer when the
    /// [tasks](crate::tasks::Tasks::shutdown_grace) or a
    /// [job worker](crate::jobs::Worker::shutdown_grace) have a longer grace
    /// period: as long as they need. Set it to fix the time yourself, also to
    /// a shorter one, which then cuts them off.
    ///
    /// A process manager must wait longer than this before it kills the bot:
    /// after the handlers, the sessions are saved and the
    /// [`on_stopped`](Self::on_stopped) handlers run.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    /// use rda_model::secret::Token;
    ///
    /// // `docker stop -t 45` and a command that may run for half a minute.
    /// let builder = Client::builder(Token::new("token").unwrap()).shutdown_grace(secs(30));
    /// ```
    pub fn shutdown_grace(mut self, grace: std::time::Duration) -> Self {
        self.shutdown_grace = Some(grace);
        self
    }

    /// Saves the gateway sessions on shutdown and resumes them at the next
    /// start, for deploys without lost events (feature `persist`). Needs a
    /// durable [`store`](Self::store); for one machine, a `LocalStore`
    /// file. See [`persist`](crate::persist) for how it works and
    /// [`Persistence`](crate::persist::Persistence) for the settings.
    ///
    /// [`build`](Self::build) fails if no store was given.
    #[cfg(feature = "persist")]
    pub fn persist_sessions(mut self, persistence: crate::persist::Persistence) -> Self {
        self.persistence = Some(persistence);
        self
    }

    /// Runs the client as a dry run: it connects to the gateway and runs
    /// its handlers on real events, its REST client sends every read, but
    /// every request that would change something on Discord is logged and
    /// fails with [`HttpError::DryRun`](rda_http::error::HttpError::DryRun)
    /// instead of being sent; see [`rda_http::dry_run`]. Interaction
    /// responses are sent unless `dry_run` blocks them too.
    ///
    /// The same mode can be chosen without code: `mode = "dry-run"` in
    /// `rda.toml`, `RDA_MODE=dry-run` or `--mode dry-run` (see
    /// [`Config::mode`](crate::config::Config::mode)); without a
    /// [configuration](Self::config), `RDA_MODE` is read directly. A dry
    /// run is hard to miss: the client logs a warning when it starts,
    /// health reports [`READ_ONLY`](crate::health::DegradedReasons::READ_ONLY)
    /// and `rda_dry_run` is `1`.
    ///
    /// [`build`](Self::build) fails when the configuration explicitly says
    /// `live`: two places disagreeing on whether the bot changes anything
    /// is refused rather than guessed. The command sync of a dry run only
    /// compares (it would be refused anyway).
    pub fn dry_run(mut self, dry_run: DryRun) -> Self {
        self.dry_run = Some(dry_run);
        self
    }

    /// Sends the client's REST requests through a REST proxy
    /// (`rda-proxy rest`), which owns the rate limits of every process
    /// that uses the bot token: the usual setup when several processes run
    /// one bot.
    ///
    /// The REST client [`run`](Client::run) builds then sends every request
    /// made with the bot token to the proxy, and does not rate limit them
    /// itself. Interaction callbacks and follow-ups still go straight to
    /// Discord, so replies keep working while the proxy is down. See
    /// [`HttpBuilder::rest_proxy`](rda_http::client::HttpBuilder::rest_proxy)
    /// for the details, and [`RestProxy`] for the proxy's secret and TLS.
    ///
    /// ```no_run
    /// use rda::prelude::*;
    /// use rda_http::proxy::{ProxySecret, RestProxy};
    ///
    /// # async fn run() -> rda::Result {
    /// let secret = std::fs::read_to_string("/run/secrets/rda-proxy").expect("the proxy secret");
    /// let secret = ProxySecret::new(secret).expect("a long enough secret");
    /// Client::from_env()?
    ///     .rest_proxy(RestProxy::new("http://rest-proxy:8080/api/v10").secret(secret))
    ///     .run()
    ///     .await
    /// # }
    /// ```
    ///
    /// With [`Client::run_with_http`] you build the REST client yourself;
    /// set the proxy on that [`HttpBuilder`](rda_http::client::HttpBuilder)
    /// instead (`run_with_http` refuses a client that has this setting, so
    /// the proxy is never silently skipped).
    pub fn rest_proxy(mut self, proxy: RestProxy) -> Self {
        self.rest_proxy = Some(proxy);
        self
    }

    /// Changes settings of the REST client that [`run`](Client::run) builds,
    /// such as its timeouts, the global rate limit and the circuit breakers.
    ///
    /// `change` gets the settings and returns them changed. It runs at once;
    /// a second call goes on with what the first one set. [`RestSettings`]
    /// lists what can be set, and where to set the rest.
    ///
    /// With [`Client::run_with_http`] you build the REST client yourself, so
    /// it refuses a client that has settings from here.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    ///
    /// // One of two processes that run the shards of a bot over a slow line.
    /// let builder = Client::builder(Token::new("token").unwrap())
    ///     .rest(|http| http.timeout(secs(30)).global_limit_split(2));
    /// # let _ = builder;
    /// ```
    pub fn rest(mut self, change: impl FnOnce(RestSettings) -> RestSettings) -> Self {
        self.rest = change(self.rest);
        self
    }

    /// Reaches Discord through the HTTP proxy of the machine's network,
    /// for a network that allows no direct connections to the internet.
    ///
    /// Usually there is nothing to call: without this setting the client
    /// uses the proxy of the environment, `HTTPS_PROXY` (or `ALL_PROXY`)
    /// with the exceptions of `NO_PROXY`, like `curl` does. Use it when the
    /// address comes from somewhere else, or with [`NetworkProxy::none`] to
    /// connect directly whatever the environment says.
    ///
    /// It is for the shards and for the REST client [`run`](Client::run)
    /// builds; with [`Client::run_with_http`] set it on that client's
    /// [`HttpBuilder`](rda_http::client::HttpBuilder::network_proxy) too.
    /// The proxy only sees which hosts the bot connects to, since TLS runs
    /// through it. A [REST proxy](Self::rest_proxy), Lavalink and other
    /// services with `http://` addresses are reached directly. Voice audio
    /// is UDP and cannot go through an HTTP proxy.
    ///
    /// ```no_run
    /// use rda::http::transport::NetworkProxy;
    /// use rda::prelude::*;
    ///
    /// # async fn run() -> rda::Result {
    /// let proxy = NetworkProxy::new("http://proxy.example:3128").expect("a valid address");
    /// Client::from_env()?.network_proxy(proxy).run().await
    /// # }
    /// ```
    pub fn network_proxy(mut self, proxy: NetworkProxy) -> Self {
        self.network_proxy = Some(proxy);
        self
    }

    /// Records the client's traffic with `recorder` (feature `record`):
    /// every gateway dispatch the shards receive and, when the client
    /// builds its own REST client ([`Client::run`] and
    /// [`run_until`](Client::run_until)), every REST exchange, redacted,
    /// to the recorder's file. With
    /// [`run_with_http`](Client::run_with_http), wrap the transport of
    /// your REST client with
    /// [`Recorder::transport`](crate::record::Recorder::transport) to
    /// record its exchanges too. See [`record`](crate::record).
    ///
    /// The `rda_recording_active` gauge is `1` while it records.
    #[cfg(feature = "record")]
    pub fn record(mut self, recorder: crate::record::Recorder) -> Self {
        self.recorder = Some(recorder);
        self
    }

    /// Connects a voice backend: while the client runs, it can send the
    /// bot's voice state on the right shard, and receives the bot's voice
    /// events before any handler queue; see [`voice`](crate::voice). Adds
    /// the `GUILD_VOICE_STATES` intent, which delivers the bot's voice
    /// states. A later call replaces the backend.
    pub fn voice_connector(mut self, connector: Arc<dyn crate::voice::VoiceConnector>) -> Self {
        self.voice = Some(connector);
        self.setup.add_intents(Intents::GUILD_VOICE_STATES, "voice");
        self
    }

    /// Plays music through Lavalink (feature `lavalink`): connects
    /// `lavalink` as the [voice backend](Self::voice_connector) and
    /// provides it to handlers as `State<Lavalink>`. Its nodes connect
    /// once the first shard is ready. It reports its
    /// [metrics](crate::lavalink::Lavalink::attach_metrics) to the bot's
    /// registry unless it has a sink of its own. See the
    /// [`lavalink`](crate::lavalink) crate for joining channels and
    /// playing tracks.
    #[cfg(feature = "lavalink")]
    pub fn lavalink(self, lavalink: crate::lavalink::Lavalink) -> Self {
        let connector = Arc::new(lavalink.clone());
        self.state(lavalink).voice_connector(connector)
    }

    /// Joins voice channels and plays audio itself, without Lavalink
    /// (feature `voice`): connects `voice` as the
    /// [voice backend](Self::voice_connector) and provides it to handlers
    /// as `State<Voice>`. See [`Voice`](crate::voice::Voice) for joining a
    /// channel and playing tracks. When the client runs, the manager's
    /// metrics (`rda_voice_*`) go to the client's registry and its
    /// `/metrics` endpoint, unless the manager was built with a sink of its
    /// own.
    ///
    /// Lower-level equivalent:
    /// `.voice_connector(Arc::new(voice.clone())).state(voice)`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    /// use rda::voice::Voice;
    ///
    /// # fn main() -> Result {
    /// let client = Client::from_env()?.voice(Voice::new()).build()?;
    /// # Ok(()) }
    /// ```
    #[cfg(feature = "voice")]
    pub fn voice(self, voice: crate::voice::Voice) -> Self {
        let connector = Arc::new(voice.clone());
        self.state(voice).voice_connector(connector)
    }

    /// Uses `config` (usually from [`Config::load`]) for the client's
    /// settings, and keeps it live: on every
    /// [`Reload`](crate::event::Reload) the client reads it again before
    /// the `Reload` handlers run, and hands it to
    /// [`ConfigWatch`](crate::config::ConfigWatch)es
    /// ([`Client::config_watch`], or `State<ConfigWatch>` in handlers).
    ///
    /// From the configuration the client takes:
    ///
    /// - the [dev guild](Self::dev_guild), unless one is set in code (the
    ///   code wins); the configuration's own sources (`rda.toml`,
    ///   `RDA_DEV_GUILD`, `--dev-guild`) decide its value,
    /// - the [`ShardRange`](crate::config::ShardRange) to run, unless one is
    ///   set in code with [`shards`](Self::shards): a full range such as
    ///   `0..4/4` fixes the shard count instead of the count Discord
    ///   recommends, a partial one such as `0..2/4` runs part of the
    ///   shards (see [`shards`](Self::shards)),
    /// - the [`Mode`](crate::config::Mode), when it sets one: `dry-run`
    ///   makes the client a [dry run](Self::dry_run), and `live` together
    ///   with a dry run asked for in code is an error of
    ///   [`build`](Self::build).
    ///
    /// The token is given to [`Client::builder`] (`config.token()?`).
    /// The token, the shards and RDA's other settings do not change while
    /// the client runs; a reload that changes them logs a warning and they
    /// apply at the next start.
    ///
    /// [`Config::load`]: crate::config::Config::load
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::config::Config;
    /// use rda::prelude::*;
    ///
    /// # async fn run() -> rda::Result {
    /// let config = Config::load()?;
    /// Client::builder(config.token()?)
    ///     .config(config)
    ///     .run()
    ///     .await
    /// # }
    /// ```
    pub fn config(mut self, config: crate::config::Config) -> Self {
        self.config = Some(config);
        self
    }

    /// Runs only the shards in `range` (of `range.total()` shards), so that
    /// several processes together run all of the bot's shards; a full
    /// range runs every shard with a fixed shard count. Overrides the
    /// shards of a [configuration](Self::config).
    ///
    /// The processes must pace IDENTIFY together: give them a
    /// [store](Self::store) on Redis (`Store::redis`, feature `redis`),
    /// which brings a shared identify queue, or a shared
    /// [`identify_queue`](Self::identify_queue). Without either, each
    /// process paces only its own shards and may exceed Discord's identify
    /// limit when they start at the same time. With
    /// [`persist_sessions`] on a shared store,
    /// each shard's session lease also keeps two processes from running
    /// the same shard: the second waits until the first releases it.
    ///
    /// When the client starts it checks the range against the bot's
    /// `max_concurrency` and fails if it does not own whole identify
    /// buckets ([`ShardRange::is_aligned`](crate::config::ShardRange::is_aligned)).
    ///
    /// Events without a guild (direct messages, entitlements) arrive on
    /// shard 0 only, so only the process running shard 0 receives them.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::config::ShardRange;
    /// use rda::prelude::*;
    ///
    /// # async fn run(token: rda::model::secret::Token, ordinal: u32) -> rda::Result {
    /// // 64 shards, 16 per process: process 2 runs shards 32..48.
    /// Client::builder(token)
    ///     .shards(ShardRange::from_ordinal(ordinal, 16, 64)?)
    ///     .run()
    ///     .await
    /// # }
    /// ```
    ///
    #[cfg_attr(
        feature = "persist",
        doc = "[`persist_sessions`]: Self::persist_sessions"
    )]
    #[cfg_attr(
        not(feature = "persist"),
        doc = "[`persist_sessions`]: crate#feature-flags"
    )]
    pub fn shards(mut self, range: crate::config::ShardRange) -> Self {
        self.shards = Some(range);
        self
    }

    /// Declares the shard number Discord assigned the bot when it moved it
    /// to large bot sharding (it is in the system DM and email about the
    /// move): the total shard count must be a multiple of it, or Discord
    /// closes every connection with close code 4010 (invalid shard).
    ///
    /// [`build`](Self::build) refuses a [shard range](Self::shards) (set
    /// here or in the configuration) whose total is not a multiple, and
    /// [`Client::run`] refuses to start when the shard count Discord
    /// recommends is not one either, which means the declared number is
    /// wrong. A bot without large bot sharding does not need this.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::config::ShardRange;
    /// use rda::prelude::*;
    ///
    /// # async fn run(token: rda::model::secret::Token) -> rda::Result {
    /// // Assigned 16: 128 shards are fine, 120 would be refused.
    /// Client::builder(token)
    ///     .shard_multiple(16)
    ///     .shards(ShardRange::new(0, 32, 128)?)
    ///     .run()
    ///     .await
    /// # }
    /// ```
    pub fn shard_multiple(mut self, multiple: u32) -> Self {
        self.shard_multiple = Some(multiple);
        self
    }

    /// Whether the client reshards on its own when Discord requires more
    /// shards (default on).
    ///
    /// Discord closes a shard with close code 4011 (sharding required)
    /// when the bot has grown into more guilds than its shard count
    /// allows. With automatic sharding (no [shard range](Self::shards)),
    /// the client then starts a new generation of shards with the count
    /// Discord now recommends next to the running ones, and cuts over once
    /// every new shard is connected:
    ///
    /// - No event is lost: the old shards keep delivering until the cut-over,
    ///   and the processing of what they received finishes after it.
    /// - No event is handled twice: while both generations run, a dispatch
    ///   is handled once, from whichever generation delivered it first (by
    ///   its event name and payload, for 30 seconds after the cut-over).
    /// - Events of one guild may arrive from both generations around the
    ///   cut-over, so one can overtake an earlier one by the lag between the
    ///   two connections.
    /// - Commands (presence, member requests, voice) go to the new shards
    ///   after the cut-over; health reports and shard-affine jobs follow the
    ///   new shard count.
    ///
    /// The guilds of the shard that was closed receive no events until the
    /// new generation is connected. The new shards identify at the pace of
    /// the identify queue, so the cut-over of a large bot takes a while.
    ///
    /// With a shard range (shards split across processes) and a
    /// [store](Self::store) the processes share (Redis, PostgreSQL), the
    /// processes reshard together instead: the one whose shard got 4011
    /// asks for a new shard generation in the store, every process starts
    /// its range scaled to the new count with the new shards' events
    /// withheld from handlers, and all of them cut over once every new
    /// shard of every process is connected. Each keeps its old shards for
    /// five seconds after it saw the cut-over, so an event of that moment
    /// may reach the handlers of two processes. A process started later
    /// scales its configured range to the current generation by itself.
    /// Persisted sessions (`persist`) are kept per shard generation there:
    /// a restart resumes the sessions of the generation the bot runs.
    ///
    /// Persisted sessions work with automatic sharding too: after the
    /// cut-over the sessions of the new shards are the ones saved at
    /// shutdown (see the `persist` module).
    ///
    /// With a shard range and no shared store, 4011 stays fatal:
    /// [`Client::run`] returns an error, and the processes must be
    /// restarted with the new shard count. Turn this off to get that
    /// behaviour always; a client without a shard range then only needs a
    /// restart, which reads the count again, so `#[rda::main]` exits with
    /// code 75 (try again) instead of 78.
    pub fn auto_reshard(mut self, enabled: bool) -> Self {
        self.auto_reshard = enabled;
        self
    }

    /// Lets the shards identify all at once even when that uses the
    /// reserve of the daily session start limit.
    ///
    /// Every IDENTIFY uses one of the bot's daily session starts
    /// (`session_start_limit` of `GET /gateway/bot`); running out makes
    /// Discord end every session and reset the bot token. The client counts
    /// the starts and keeps a reserve of `max(5, 2% of the shard count)`
    /// for single shards that have to identify again. Without this option,
    /// a startup, a new generation of shards or a recovery after an outage
    /// that would dig into the reserve stops the client with an error
    /// saying when the limit resets. Turn it on only when you know the
    /// limit will last, for example for one deployment right after it
    /// reset.
    pub fn allow_mass_identify(self) -> Self {
        self.allow_mass_identify_if(true)
    }

    /// Lets the shards use the reserve like
    /// [`allow_mass_identify`](Self::allow_mass_identify) if `condition` is
    /// true and keeps the reserve (the default) if it is false. Use it
    /// when an operator decides for one deployment, for example through
    /// an environment variable.
    pub fn allow_mass_identify_if(mut self, condition: bool) -> Self {
        self.allow_mass_identify = condition;
        self
    }

    /// Keeps `reserve` daily session starts for single shards instead of
    /// the default `max(5, 2% of the shard count)`.
    ///
    /// The reserve is what a startup, a new generation of shards or a
    /// recovery after an outage may not use (see
    /// [`allow_mass_identify`](Self::allow_mass_identify)); a single shard
    /// that has to identify again may. Raise it when several processes
    /// run shard ranges of one bot and may start at the same moment: each
    /// counts only its own starts until it reads the limit again. Lower it
    /// only for a small bot that restarts all its shards many times a day.
    /// A reserve of 0 lets every start be used, like
    /// [`allow_mass_identify`](Self::allow_mass_identify). The value stays
    /// when the client reshards.
    pub fn session_start_reserve(mut self, reserve: u32) -> Self {
        self.session_start_reserve = Some(reserve);
        self
    }

    /// How long the client keeps trying to start while Discord cannot be
    /// reached or answers with server errors. The default is 10 minutes.
    ///
    /// Before the first shard connects, the client reads the application,
    /// syncs the commands and reads the gateway URL. When one of these
    /// requests fails for a reason that may pass (no connection, a timeout,
    /// a `5xx` status, a rate limit), it is repeated after a wait that grows
    /// from about a second to a minute, with a warning each time. The
    /// [health](crate::health) state stays `Starting` meanwhile, and a stop
    /// signal ends the wait. After `limit`, counted from the start of the
    /// run, [`Client::run`] returns the last error, so the program exits
    /// and whatever watches it takes notice.
    ///
    /// Errors that a repeat does not change (a rejected token, a missing
    /// intent, a refused command list) are returned at once. Pass
    /// [`Duration::ZERO`] to return every error at once, for example in a
    /// deployment check. Raise it where nothing restarts the bot.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::time::Duration;
    ///
    /// use rda::prelude::*;
    ///
    /// # async fn run(token: rda::model::secret::Token) -> rda::Result {
    /// Client::builder(token)
    ///     .start_retry_limit(Duration::from_secs(3600))
    ///     .run()
    ///     .await
    /// # }
    /// ```
    pub fn start_retry_limit(mut self, limit: Duration) -> Self {
        self.start_retry_limit = limit;
        self
    }

    /// Paces IDENTIFY with `queue` instead of the [store](Self::store)'s
    /// shared queue or the in-memory one. Use it to share one queue between
    /// processes through a backend of your own, or to give a
    /// [`RedisIdentifyQueue`] settings the store does not use.
    ///
    /// The queue grants one identify per bucket
    /// ([`IdentifyRequest::bucket`](rda_store::identify::IdentifyRequest::bucket))
    /// every five seconds; resumes skip it.
    ///
    /// [`RedisIdentifyQueue`]: https://docs.rs/rda-redis/latest/rda_redis/struct.RedisIdentifyQueue.html
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::sync::Arc;
    ///
    /// use rda::prelude::*;
    /// use rda::time::RealClock;
    /// use rda_store::identify::MemoryIdentifyQueue;
    ///
    /// # fn build(token: rda::model::secret::Token) {
    /// // Two clients of one bot in this process take turns.
    /// let queue = Arc::new(MemoryIdentifyQueue::new(Arc::new(RealClock::new())));
    /// let client = Client::builder(token).identify_queue(queue).build();
    /// # }
    /// ```
    pub fn identify_queue(mut self, queue: Arc<dyn IdentifyQueue>) -> Self {
        self.identify_queue = Some(queue);
        self
    }

    /// Uses `clock` for all timing (tests pass a test clock). A
    /// [`Store::in_memory`](crate::store::Store::in_memory) given to
    /// [`store`](Self::store) uses it too.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.setup.set_clock(clock);
        self.real_clock = None;
        self
    }

    /// Builds the client and runs it until Ctrl-C; see [`Client::run`].
    ///
    /// # Errors
    ///
    /// The [`BuildError`] (as an internal error) or any error of
    /// [`Client::run`].
    ///
    /// [`BuildError`]: super::BuildError
    pub async fn run(self) -> Result {
        self.build()?.run().await
    }
}

impl fmt::Debug for ClientBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientBuilder")
            .field("router", &self.setup.router)
            .field("intents", &self.intents)
            .field("dev_guild", &self.dev_guild)
            .field("shards", &self.shards)
            .finish_non_exhaustive()
    }
}

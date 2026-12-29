//! [`TestClient`]: a whole bot, connected to a fake gateway and a
//! [`MockDiscord`].
//!
//! [`TestBot`](crate::bot::TestBot) runs a router: commands and components.
//! `TestClient` runs the [`Client`] itself, with everything that hangs on it:
//! event handlers, plugins, the cache, recurring tasks and jobs. A test tells
//! it what happened on Discord and looks at what the bot did.
//!
//! ```
//! use rda::event::{EventCtx, GuildMemberAdd};
//! use rda::prelude::*;
//! use rda_test::client::{TestClient, TestGuild};
//!
//! async fn welcome(member: GuildMemberAdd, ctx: EventCtx) -> Result {
//!     let text = format!("Welcome, {}!", member.user.username);
//!     ChannelId::new(20).unwrap().send(&ctx, text).await?;
//!     Ok(())
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() {
//! let server = TestGuild::new(100).channel(20, "general");
//! let bot = TestClient::start_in([server], |client| client.on(welcome)).await;
//!
//! // Waits until the bot's handlers are done with it.
//! bot.member_join(100, 7).await;
//!
//! let sent = bot.discord().sent_messages();
//! assert_eq!(sent[0].content.as_deref(), Some("Welcome, user-7!"));
//! bot.stop().await;
//! # }
//! ```
//!
//! It works on a paused clock ([`#[rda::test]`](macro@rda::test)) and on the
//! real one (`#[tokio::test]`). Take the real one when the bot talks to a real
//! database: a paused clock runs ahead while the bot waits for it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda::client::{Client, ClientBuilder};
use rda_base::time::Clock;
use rda_http::route::Method;
use rda_http::transport::Transport;
use rda_model::channel::ChannelType;
use rda_model::gateway::Intents;
use rda_model::id::marker::{ChannelMarker, GuildMarker, RoleMarker, UserMarker};
use rda_model::id::{MessageId, ToId};
use rda_model::permissions::Permissions;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::answers::{self, Answers, accept_commands, accept_messages, answer_interactions};
use crate::bot::{APPLICATION_ID, DEFAULT_CHANNEL_ID, HandlerErrors, TestOutcome};
use crate::gateway::{Connection, FakeGateway, Received};
use crate::known::answer_from_known;
use crate::mock::{MockDiscord, MockResponse};
use crate::servers::{Servers, number};

/// The most real time anything may take, to end a test that hangs.
const LIMIT: Duration = Duration::from_secs(30);
/// Longer than any test, so that no heartbeat comes in between, however far a
/// paused clock runs ahead.
const HEARTBEAT: Duration = Duration::from_secs(20 * 24 * 60 * 60);
/// How long a waiting handler may take to answer an interaction.
// discord: developers/interactions/receiving-and-responding.mdx, "Responding
// to an Interaction": the first answer must come within three seconds.
const ANSWER_LIMIT: Duration = Duration::from_secs(3);
/// The application's flags: the privileged intents are allowed.
// discord: developers/resources/application.mdx, "Application Flags":
// GATEWAY_PRESENCE_LIMITED (1 << 13), GATEWAY_GUILD_MEMBERS_LIMITED (1 << 15)
// and GATEWAY_MESSAGE_CONTENT_LIMITED (1 << 19).
const FLAGS: u64 = 1 << 13 | 1 << 15 | 1 << 19;
/// The role of the bot in a [`TestGuild`].
const BOT_ROLE: u64 = 4;

/// A bot under test with everything it consists of; see the
/// [module](self) documentation.
///
/// # What the mock answers
///
/// [`discord`](Self::discord) answers what a bot asks for when it starts
/// (its application, which may use the privileged intents, and the gateway's
/// address), keeps the commands it registers, accepts every answer to an
/// interaction, and gives back the message that the bot sends to a channel.
///
/// What the test has described, it answers from that:
///
/// - messages of the bot and of [`say`](Self::say) can be read, edited,
///   deleted and reacted to (the reactions are not counted), also the message
///   that a click updates;
/// - servers, their channels, roles and members can be read;
/// - giving and taking roles, changing a member or the bot's own profile in a
///   server, a kick and a ban change the [`TestGuild`]. The events that
///   Discord sends for them do not come by themselves: use
///   [`dispatch`](Self::dispatch) for a bot that acts on them;
/// - a direct message channel is opened with everybody.
///
/// Set the answers to other requests with [`MockDiscord::respond`], or other
/// answers to these: without one the bot gets a `404`.
///
/// Every message has an ID of its own ([`SentMessage::id`]), except for the
/// first answer to an interaction, which is always message 900. A click on a
/// message the bot sent brings that message along, as on Discord.
///
/// [`SentMessage::id`]: crate::sent::SentMessage::id
///
/// # Who may do what
///
/// Members and the bot have the roles their [`TestGuild`] gives them, as
/// changed by the events of the test (`GUILD_MEMBER_UPDATE`,
/// `GUILD_ROLE_UPDATE` and so on) and by the bot itself. [`say`](Self::say)
/// and the interactions from that server carry them, also for the members,
/// roles and channels that are chosen in an option or a menu, so permission
/// and role checks work as on Discord. What the test sets itself, such as
/// [`member_permissions`](crate::bot::Invocation::member_permissions) or
/// [`resolved`](crate::bot::Invocation::resolved), wins.
///
/// # Time
///
/// On a paused clock everything the bot measures follows the test, also the
/// time of day: see [`advance`](Self::advance).
///
/// # Ending the test
///
/// [`stop`](Self::stop) shuts the bot down and fails the test if that goes
/// wrong. A `TestClient` that is dropped stops by itself.
pub struct TestClient {
    client: Client,
    clock: Arc<dyn Clock>,
    discord: MockDiscord,
    events: mpsc::UnboundedSender<ToBot>,
    /// The sequence number of the last event given to `events`.
    seq: Mutex<u64>,
    /// Events that were not done when they were last looked at.
    open_events: Mutex<BTreeSet<u64>>,
    interactions: Arc<Mutex<Interactions>>,
    requests: Arc<Mutex<Vec<Value>>>,
    running: JoinHandle<rda::Result>,
    /// How `running` ended, once it has.
    ended: Arc<Mutex<Option<String>>>,
    stop: oneshot::Sender<()>,
    pub(crate) next_id: AtomicU64,
    servers: Servers,
    answers: Answers,
    errors: HandlerErrors,
    /// What the bot asked for when it connected.
    intents: Intents,
    // Refuses new connections once dropped.
    _gateway: FakeGateway,
}

impl fmt::Debug for TestClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestClient").finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Interactions {
    /// Sent, and nobody is done with them.
    open: BTreeSet<u64>,
    /// Whether a waiting handler took it (`true`), or a handler of its own
    /// has ended.
    over: BTreeMap<u64, bool>,
}

impl TestClient {
    /// Starts the bot that `build` puts together, in no server.
    ///
    /// `build` gets a [`Client::builder`] with a token that is not real. Give
    /// it to the function that sets up the real bot, so that the test runs the
    /// same one.
    ///
    /// # Panics
    ///
    /// When the client cannot be built or does not start; the message says
    /// why.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::prelude::*;
    /// use rda_test::client::TestClient;
    ///
    /// /// Says hello
    /// #[command]
    /// async fn hello(ctx: Ctx) -> Result {
    ///     ctx.reply("Hello!").await?;
    ///     Ok(())
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let bot = TestClient::start(|client| client.commands(hello)).await;
    /// bot.slash("hello").send().await.assert_replied_with("Hello!");
    /// # }
    /// ```
    pub async fn start(build: impl FnOnce(ClientBuilder) -> ClientBuilder) -> Self {
        Self::start_in([], build).await
    }

    /// [`start`](Self::start), for a bot that is in `guilds` already. They are
    /// in its cache when this returns, and the handlers of
    /// [`GuildCreate`](rda::event::GuildCreate) are done with them, as after
    /// every start of a bot.
    ///
    /// # Panics
    ///
    /// As [`start`](Self::start).
    pub async fn start_in(
        guilds: impl IntoIterator<Item = TestGuild>,
        build: impl FnOnce(ClientBuilder) -> ClientBuilder,
    ) -> Self {
        Self::start_through(|mock| mock, guilds, build).await
    }

    /// [`start_in`](Self::start_in), with a [`Transport`] of your own between
    /// the bot and the mock Discord. `through` gets the transport of the mock
    /// and returns the one the bot sends its requests with: one that answers
    /// some of them itself, is slow, fails now and then, or writes down what
    /// goes over it.
    ///
    /// For a request that only needs another answer,
    /// [`MockDiscord::respond`] is simpler.
    ///
    /// # Panics
    ///
    /// As [`start`](Self::start).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::pin::Pin;
    /// use std::sync::Arc;
    /// use std::sync::atomic::{AtomicU32, Ordering};
    ///
    /// use rda::http::transport::{Transport, TransportError};
    /// use rda_test::client::TestClient;
    ///
    /// type Answer = Result<http::Response<bytes::Bytes>, TransportError>;
    ///
    /// /// Counts the requests.
    /// struct Counted {
    ///     to: Arc<dyn Transport>,
    ///     requests: Arc<AtomicU32>,
    /// }
    ///
    /// impl Transport for Counted {
    ///     fn send(
    ///         &self,
    ///         request: http::Request<bytes::Bytes>,
    ///     ) -> Pin<Box<dyn Future<Output = Answer> + Send>> {
    ///         self.requests.fetch_add(1, Ordering::Relaxed);
    ///         self.to.send(request)
    ///     }
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let requests = Arc::new(AtomicU32::new(0));
    /// let counted = {
    ///     let requests = Arc::clone(&requests);
    ///     |to| Arc::new(Counted { to, requests }) as Arc<dyn Transport>
    /// };
    /// let bot = TestClient::start_through(counted, [], |client| client).await;
    /// assert!(requests.load(Ordering::Relaxed) > 0);
    /// bot.stop().await;
    /// # }
    /// ```
    pub async fn start_through(
        through: impl FnOnce(Arc<dyn Transport>) -> Arc<dyn Transport>,
        guilds: impl IntoIterator<Item = TestGuild>,
        build: impl FnOnce(ClientBuilder) -> ClientBuilder,
    ) -> Self {
        let guilds: Vec<Value> = guilds.into_iter().map(|guild| guild.json()).collect();
        let token = Token::new("test.token").expect("a valid test token");
        // Its wall time moves with a paused clock, as that of a store in
        // memory then does.
        let clock = TestClock::new(RealClock::new().wall());
        let errors = HandlerErrors::default();
        let builder = Client::builder(token).clock(Arc::new(clock));
        let client = build(builder.state(errors.watch()))
            .build()
            .unwrap_or_else(|error| panic!("the bot cannot be built: {error}"));
        let interactions = Arc::<Mutex<Interactions>>::default();
        rda::__private::watch_interactions(&client, {
            let interactions = Arc::clone(&interactions);
            move |id, claimed| {
                let mut interactions = lock(&interactions);
                interactions.open.remove(&id.get());
                interactions.over.insert(id.get(), claimed);
            }
        });
        let gateway = FakeGateway::start().await.expect("a local port is free");
        let (http, clock) = rda::__private::http_of(&client);
        let servers = Servers::new(Arc::clone(&clock));
        let (discord, answers) = discord(&gateway, &servers);
        for guild in &guilds {
            servers.apply("GUILD_CREATE", guild);
        }
        let tracker = TaskTracker::new();
        let (http, _limiter) = http
            .transport(through(discord.transport()))
            .build(&TokioRuntime::new(tracker.clone()), Arc::clone(&clock))
            .expect("the test client builds");
        let (stop, stopped) = oneshot::channel::<()>();
        let ended = Arc::<Mutex<Option<String>>>::default();
        let mut running = tokio::spawn({
            let (client, ended) = (client.clone(), Arc::clone(&ended));
            async move {
                let run = rda::__private::serve_client(&client, http, tracker, async {
                    // Also when the test client was dropped.
                    let _ = stopped.await;
                });
                let result = Box::pin(run).await;
                *lock(&ended) = Some(match &result {
                    Ok(()) => "it was shut down".to_owned(),
                    Err(error) => error.to_string(),
                });
                result
            }
        });
        let (connection, intents) = held("the bot to connect", async {
            tokio::select! {
                connection = greet(&gateway, &guilds) => connection,
                ended = &mut running => match ended {
                    Ok(Err(error)) => panic!("the bot did not start: {error}"),
                    ended => panic!("the bot stopped while it started: {ended:?}"),
                },
            }
        })
        .await
        .expect("the bot follows the gateway's protocol");
        let requests = Arc::<Mutex<Vec<Value>>>::default();
        let (events, queue) = mpsc::unbounded_channel();
        drop(tokio::spawn(serve(
            connection,
            queue,
            Arc::clone(&requests),
        )));
        let bot = Self {
            client,
            clock,
            discord,
            events,
            // READY.
            seq: Mutex::new(1),
            open_events: Mutex::new(BTreeSet::from([1])),
            interactions,
            requests,
            running,
            ended,
            stop,
            next_id: AtomicU64::new(1000),
            servers,
            answers,
            errors,
            intents,
            _gateway: gateway,
        };
        for guild in &guilds {
            bot.push("GUILD_CREATE", guild);
        }
        bot.events_done().await;
        bot
    }

    /// The client that runs, for its cache, its tasks
    /// ([`Client::tasks`]) and its interactor.
    pub fn client(&self) -> &Client {
        &self.client
    }

    /// The mock Discord, to add responses or look at every request.
    pub fn discord(&self) -> &MockDiscord {
        &self.discord
    }

    pub(crate) fn errors(&self) -> &HandlerErrors {
        &self.errors
    }

    /// Sends the event `name` with `data`, as the gateway would, and waits
    /// until the bot's handlers are done with it.
    ///
    /// `data` is what Discord's documentation shows for the event. An event
    /// with parts missing that the bot needs reaches no handler; the log says
    /// so. What a handler starts with `ctx.spawn(..)` may still run
    /// afterwards.
    ///
    /// The event arrives as it is given, also one that Discord would not send
    /// because the bot lacks the intent for it.
    ///
    /// # Panics
    ///
    /// When a handler is not done after 30 seconds (of the computer, whatever
    /// a paused clock says), or the bot has stopped.
    pub async fn dispatch(&self, name: &str, data: &Value) {
        let seq = self.push(name, data);
        self.event_done(seq).await;
    }

    /// Sends the event `name` without waiting for the handlers: for one that
    /// a waiting handler takes, or to have several at once. Then
    /// [`idle`](Self::idle) waits for all of them.
    pub fn deliver(&self, name: &str, data: &Value) {
        self.push(name, data);
    }

    /// Sends an event, and returns its sequence number.
    fn push(&self, name: &str, data: &Value) -> u64 {
        self.servers.apply(name, data);
        match name {
            "MESSAGE_CREATE" | "MESSAGE_UPDATE" => self.answers.note(data),
            "MESSAGE_DELETE" => {
                if let (Some(channel), Some(id)) =
                    (number(&data["channel_id"]), number(&data["id"]))
                {
                    self.answers.remove(channel, id);
                }
            }
            _ => {}
        }
        // Held while sending, so that the numbers are in the order of the
        // events.
        let mut seq = lock(&self.seq);
        *seq += 1;
        lock(&self.open_events).insert(*seq);
        // Nobody listens when the bot has stopped; the waits say so.
        let _ = self.events.send(ToBot::Event {
            name: name.to_owned(),
            data: data.to_string(),
        });
        *seq
    }

    /// Adds the bot to a server while it runs, and waits until its handlers
    /// ([`GuildJoined`](rda::event::GuildJoined) and
    /// [`GuildCreate`](rda::event::GuildCreate)) are done with that.
    ///
    /// # Panics
    ///
    /// As [`dispatch`](Self::dispatch).
    pub async fn join(&self, guild: TestGuild) {
        self.dispatch("GUILD_CREATE", &guild.json()).await;
    }

    /// Lets the user `user` write `content` in `channel` of the server
    /// `guild`, and waits until the bot's handlers are done with the message.
    /// Returns the ID of the message.
    ///
    /// The bot gets what its intents allow: without `GUILD_MESSAGES` nothing
    /// arrives, and without `MESSAGE_CONTENT` the text is empty unless it
    /// mentions the bot (`<@3>`, its ID in tests). The user has the roles
    /// their [`TestGuild`] says.
    ///
    /// For a message with more than a text, use
    /// [`say_with`](Self::say_with).
    ///
    /// # Panics
    ///
    /// As [`dispatch`](Self::dispatch).
    pub async fn say(
        &self,
        guild: impl ToId<GuildMarker>,
        channel: impl ToId<ChannelMarker>,
        user: impl ToId<UserMarker>,
        content: &str,
    ) -> MessageId {
        self.say_with(guild, channel, user, content, |_| {}).await
    }

    /// As [`say`](Self::say), for a message with more than a text: `change`
    /// adds to the message what Discord's documentation shows, such as
    /// `attachments` or a `message_reference`.
    ///
    /// The message arrives as `change` leaves it, also with parts that
    /// Discord would hold back without the `MESSAGE_CONTENT` intent.
    ///
    /// # Panics
    ///
    /// As [`dispatch`](Self::dispatch).
    ///
    /// # Examples
    ///
    /// ```
    /// # async fn example(bot: rda_test::client::TestClient) {
    /// use serde_json::json;
    ///
    /// bot.say_with(100, 20, 7, "look", |message| {
    ///     message["attachments"] = json!([{"id": "1", "filename": "cat.png", "size": 9,
    ///         "url": "https://example.com/cat.png",
    ///         "proxy_url": "https://example.com/cat.png"}]);
    /// })
    /// .await;
    /// # }
    /// ```
    pub async fn say_with(
        &self,
        guild: impl ToId<GuildMarker>,
        channel: impl ToId<ChannelMarker>,
        user: impl ToId<UserMarker>,
        content: &str,
        change: impl FnOnce(&mut Value),
    ) -> MessageId {
        let guild = guild.to_id().get();
        let channel = channel.to_id().get();
        let user = user.to_id().get();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if !self.intents.contains(Intents::GUILD_MESSAGES) {
            return id.to_id();
        }
        let mentioned = [
            format!("<@{APPLICATION_ID}>"),
            format!("<@!{APPLICATION_ID}>"),
        ];
        let mentioned = mentioned.iter().any(|mention| content.contains(mention));
        // discord: developers/events/gateway.mdx, "Message Content Intent".
        let readable =
            mentioned || user == APPLICATION_ID || self.intents.contains(Intents::MESSAGE_CONTENT);
        let text = if readable { content } else { "" };
        let mut message = answers::message(id, channel, &json!({"content": text}), &[]);
        if mentioned {
            message["mentions"] = json!([bot_user()]);
        }
        let mut member = self.member_of(guild, user);
        // Discord sends the user as the author only.
        message["author"] = member["user"].take();
        if let Some(member) = member.as_object_mut() {
            member.remove("user");
        }
        message["guild_id"] = json!(guild.to_string());
        message["member"] = member;
        change(&mut message);
        self.dispatch("MESSAGE_CREATE", &message).await;
        id.to_id()
    }

    /// Lets the user `user` react to `message` in `channel` of the server
    /// `guild`, and waits until the bot's handlers are done with it. `emoji` is
    /// a Unicode emoji, or a custom one as written in a message
    /// (`<:name:id>`).
    ///
    /// The numbers come in the order of [`say`](Self::say), and the message is
    /// a [`MessageId`], such as the one `say` returns.
    ///
    /// Without the `GUILD_MESSAGE_REACTIONS` intent nothing arrives.
    ///
    /// # Panics
    ///
    /// As [`dispatch`](Self::dispatch).
    pub async fn react(
        &self,
        guild: impl ToId<GuildMarker>,
        channel: impl ToId<ChannelMarker>,
        user: impl ToId<UserMarker>,
        message: MessageId,
        emoji: &str,
    ) {
        let (guild, user) = (guild.to_id(), user.to_id());
        let member = self.member_of(guild.get(), user.get());
        // discord: developers/events/gateway-events.mdx, "Message Reaction
        // Add Event Fields".
        let data = json!({
            "user_id": user.to_string(), "channel_id": channel.to_id().to_string(),
            "message_id": message.to_string(), "guild_id": guild.to_string(),
            "member": member, "emoji": reaction(emoji), "burst": false, "type": 0,
        });
        self.dispatch_with(
            Intents::GUILD_MESSAGE_REACTIONS,
            "MESSAGE_REACTION_ADD",
            &data,
        )
        .await;
    }

    /// Takes back a reaction made with [`react`](Self::react).
    ///
    /// # Panics
    ///
    /// As [`dispatch`](Self::dispatch).
    pub async fn unreact(
        &self,
        guild: impl ToId<GuildMarker>,
        channel: impl ToId<ChannelMarker>,
        user: impl ToId<UserMarker>,
        message: MessageId,
        emoji: &str,
    ) {
        // discord: developers/events/gateway-events.mdx, "Message Reaction
        // Remove Event Fields".
        let data = json!({
            "user_id": user.to_id().to_string(), "channel_id": channel.to_id().to_string(),
            "message_id": message.to_string(), "guild_id": guild.to_id().to_string(),
            "emoji": reaction(emoji), "burst": false, "type": 0,
        });
        let name = "MESSAGE_REACTION_REMOVE";
        self.dispatch_with(Intents::GUILD_MESSAGE_REACTIONS, name, &data)
            .await;
    }

    /// Lets the user `user` join the server `guild`, and waits until the bot's
    /// handlers are done with it. They are called `user-<id>` and have no
    /// roles.
    ///
    /// Without the `GUILD_MEMBERS` intent nothing arrives.
    ///
    /// # Panics
    ///
    /// As [`dispatch`](Self::dispatch).
    pub async fn member_join(&self, guild: impl ToId<GuildMarker>, user: impl ToId<UserMarker>) {
        let user = user.to_id().get();
        let mut data = member(sample_user(user, &format!("user-{user}")), &[]);
        data["guild_id"] = json!(guild.to_id().to_string());
        self.dispatch_with(Intents::GUILD_MEMBERS, "GUILD_MEMBER_ADD", &data)
            .await;
    }

    /// Lets the user `user` leave the server `guild` (or be removed from it),
    /// and waits until the bot's handlers are done with it.
    ///
    /// Without the `GUILD_MEMBERS` intent nothing arrives.
    ///
    /// # Panics
    ///
    /// As [`dispatch`](Self::dispatch).
    pub async fn member_leave(&self, guild: impl ToId<GuildMarker>, user: impl ToId<UserMarker>) {
        let (guild, user) = (guild.to_id().get(), user.to_id().get());
        let mut member = self.member_of(guild, user);
        let data = json!({"guild_id": guild.to_string(), "user": member["user"].take()});
        self.dispatch_with(Intents::GUILD_MEMBERS, "GUILD_MEMBER_REMOVE", &data)
            .await;
    }

    /// Lets the user `user` join the voice channel `channel` of the server
    /// `guild`, or move there from another one, and waits until the bot's
    /// handlers are done with it. They are neither muted nor deafened.
    ///
    /// Without the `GUILD_VOICE_STATES` intent nothing arrives. For the
    /// other changes, such as someone who mutes themselves, use
    /// [`dispatch`](Self::dispatch) with `VOICE_STATE_UPDATE`.
    ///
    /// # Panics
    ///
    /// As [`dispatch`](Self::dispatch).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::cache::CachePolicy;
    /// use rda::event::EventCtx;
    /// use rda::prelude::*;
    /// use rda_test::client::{TestClient, TestGuild};
    ///
    /// async fn count(change: VoiceStateUpdate, ctx: EventCtx) -> Result {
    ///     let Some(channel) = change.channel_id else { return Ok(()) };
    ///     let guild = change.guild_id.and_then(|id| ctx.cache().ok()?.guild(id));
    ///     let here = guild.map_or(0, |guild| guild.voice_channel_states(channel).len());
    ///     ChannelId::new(20).unwrap().send(&ctx, format!("{here} in voice")).await?;
    ///     Ok(())
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() {
    /// let server = TestGuild::new(100).channel(20, "general").voice_channel(30, "Lounge");
    /// // By default, the cache keeps only the bot's own voice state.
    /// let policy = CachePolicy::default().voice_states(true);
    /// let build = |client: ClientBuilder| client.cache(policy).on(count);
    /// let bot = TestClient::start_in([server], build).await;
    /// bot.voice_join(100, 30, 7).await;
    /// bot.voice_join(100, 30, 8).await;
    /// bot.voice_leave(100, 7).await;
    /// let sent = bot.discord().sent_messages();
    /// assert_eq!(sent[1].content.as_deref(), Some("2 in voice"));
    /// # bot.stop().await;
    /// # }
    /// ```
    pub async fn voice_join(
        &self,
        guild: impl ToId<GuildMarker>,
        channel: impl ToId<ChannelMarker>,
        user: impl ToId<UserMarker>,
    ) {
        let channel = channel.to_id().to_string();
        self.voice(guild.to_id().get(), user.to_id().get(), json!(channel))
            .await;
    }

    /// Lets the user `user` leave the voice channel they are in, and waits
    /// until the bot's handlers are done with it; see
    /// [`voice_join`](Self::voice_join).
    ///
    /// # Panics
    ///
    /// As [`dispatch`](Self::dispatch).
    pub async fn voice_leave(&self, guild: impl ToId<GuildMarker>, user: impl ToId<UserMarker>) {
        self.voice(guild.to_id().get(), user.to_id().get(), Value::Null)
            .await;
    }

    async fn voice(&self, guild: u64, user: u64, channel: Value) {
        // discord: developers/resources/voice.mdx, "Voice State Structure".
        let data = json!({
            "guild_id": guild.to_string(), "channel_id": channel, "user_id": user.to_string(),
            "member": self.member_of(guild, user), "session_id": format!("voice-{user}"),
            "deaf": false, "mute": false, "self_deaf": false, "self_mute": false,
            "self_video": false, "suppress": false, "request_to_speak_timestamp": null,
        });
        let intent = Intents::GUILD_VOICE_STATES;
        self.dispatch_with(intent, "VOICE_STATE_UPDATE", &data)
            .await;
    }

    /// The member as the servers of the test describe them, or a plain one.
    fn member_of(&self, guild: u64, user: u64) -> Value {
        let known = self.servers.member(guild, user);
        known.unwrap_or_else(|| member(sample_user(user, &format!("user-{user}")), &[]))
    }

    /// Sends an event that Discord only sends with `intent`.
    async fn dispatch_with(&self, intent: Intents, name: &str, data: &Value) {
        if self.intents.contains(intent) {
            self.dispatch(name, data).await;
        } else {
            // It happened, the bot just does not hear of it.
            self.servers.apply(name, data);
        }
    }

    /// Runs the recurring task `name` now instead of at its time, and waits
    /// until that run is over.
    ///
    /// # Panics
    ///
    /// When there is no such task, it cannot run now (see
    /// [`TaskControl::run_now`](rda::tasks::TaskControl::run_now)), or it is
    /// not done after 30 seconds.
    pub async fn run_task(&self, name: &str) {
        let tasks = self.client.tasks();
        let task = tasks
            .get(name)
            .unwrap_or_else(|| panic!("the bot has no task `{name}`"));
        let before = task.runs();
        let mut waiting = Waiting::new();
        // The tasks start shortly after the bot.
        while let Err(error) = task.run_now() {
            if !matches!(error, rda::tasks::TaskControlError::NotRunning) {
                panic!("the task `{name}` cannot run now: {error}");
            }
            waiting.turn("the tasks to start").await;
        }
        while task.runs() == before || task.is_running() {
            waiting.turn("the task to end").await;
        }
    }

    /// Lets `duration` pass, and waits until the bot has nothing left to do:
    /// what comes due in the meantime happens, such as a
    /// [job](rda::jobs) enqueued for later, a recurring task, or the end of
    /// a wait for a click.
    ///
    /// On a paused clock ([`#[rda::test]`](macro@rda::test)) that takes no
    /// time; on the real one it takes `duration`.
    ///
    /// Jobs and expiry follow the time of the test with
    /// [`Store::in_memory`](rda::store::Store::in_memory). A database has a
    /// clock of its own, which a test cannot move.
    ///
    /// # Panics
    ///
    /// As [`idle`](Self::idle).
    ///
    /// # Examples
    ///
    /// ```
    /// use rda::jobs::{Job, JobCtx, Jobs};
    /// use rda::prelude::*;
    /// use rda::store::Store;
    /// use rda_test::client::TestClient;
    ///
    /// /// Sends a reminder
    /// #[job]
    /// async fn reminder(ctx: JobCtx, Job(text): Job<String>) -> Result {
    ///     ChannelId::new(43).unwrap().send(&ctx, text).await?;
    ///     Ok(())
    /// }
    ///
    /// /// Reminds you in ten minutes
    /// #[command]
    /// async fn remind(ctx: Ctx, State(jobs): State<Jobs>, text: String) -> Result {
    ///     jobs.enqueue(reminder, text).after(mins(10)).await?;
    ///     ctx.reply("I will.").await?;
    ///     Ok(())
    /// }
    ///
    /// # #[tokio::main(flavor = "current_thread", start_paused = true)]
    /// # async fn main() {
    /// let bot = TestClient::start(|client| {
    ///     client.store(Store::in_memory()).jobs(reminder).commands(remind)
    /// })
    /// .await;
    /// bot.slash("remind").option("text", "Tea!").send().await;
    /// bot.advance(mins(9)).await;
    /// assert!(bot.discord().sent_messages().is_empty());
    /// bot.advance(mins(2)).await;
    /// assert_eq!(bot.discord().sent_messages()[0].content.as_deref(), Some("Tea!"));
    /// # bot.stop().await;
    /// # }
    /// ```
    pub async fn advance(&self, duration: Duration) {
        self.clock.sleep(duration).await;
        // What came due at the very end has only just been woken.
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
        self.idle().await;
    }

    /// Waits until the bot has nothing left to do: all handlers of events and
    /// interactions sent so far are over, also those that waited for a click,
    /// and what they sent over the gateway has arrived in
    /// [`gateway_requests`](Self::gateway_requests).
    ///
    /// # Panics
    ///
    /// When one is not over after 30 seconds (of the computer, whatever a
    /// paused clock says).
    pub async fn idle(&self) {
        self.events_done().await;
        let mut waiting = Waiting::new();
        while !lock(&self.interactions).open.is_empty() {
            self.check();
            waiting.turn("the commands and components to end").await;
        }
        self.events_done().await;
        held("the bot's gateway requests", async {
            rda::__private::gateway_commands_sent(&self.client).await;
            let (answered, answer) = oneshot::channel();
            // Fails only when the connection is gone, and nothing comes then.
            if self.events.send(ToBot::Heartbeat(answered)).is_ok() {
                let _ = answer.await;
            }
        })
        .await;
    }

    /// What the bot sent over the gateway so far, without heartbeats:
    /// `{"op": 3, "d": {..}}` for a presence, 4 for a voice state, 8 for a
    /// request of members. Answer such a request with
    /// [`dispatch`](Self::dispatch).
    ///
    /// A request takes a moment to arrive: call [`idle`](Self::idle) first.
    pub fn gateway_requests(&self) -> Vec<Value> {
        lock(&self.requests).clone()
    }

    /// Stops the bot as Ctrl-C would, and waits until it has shut down.
    ///
    /// # Panics
    ///
    /// When it ends with an error, or a task of it does not stop.
    pub async fn stop(self) {
        let _ = self.stop.send(());
        let ended = held("the bot to stop", self.running).await;
        if let Err(error) = ended.expect("the bot does not panic") {
            panic!("the bot did not shut down cleanly: {error}");
        }
    }

    /// Fills in what the servers of the test say about `interaction`.
    pub(crate) fn complete(
        &self,
        interaction: &mut Value,
        roles_given: bool,
        given: &BTreeSet<(String, u64)>,
    ) {
        self.servers.complete(interaction, roles_given);
        self.servers.resolve(interaction, given);
    }

    pub(crate) fn accept(&self, payload: &Value) {
        let id = id_of(payload);
        lock(&self.interactions).open.insert(id);
        let mut payload = payload.clone();
        self.answers.accept(&mut payload);
        self.push("INTERACTION_CREATE", &payload);
    }

    /// Sends an interaction, and waits until its handler has ended or, if a
    /// waiting one took it, has answered.
    pub(crate) async fn run(&self, payload: Value) -> TestOutcome {
        let id = id_of(&payload);
        self.accept(&payload);
        let mut waiting = Waiting::new();
        let claimed = loop {
            if let Some(claimed) = lock(&self.interactions).over.get(&id) {
                break *claimed;
            }
            self.check();
            waiting.turn("the interaction's handler to end").await;
        };
        let outcome = || TestOutcome::of(&self.discord, &self.errors, &id.to_string());
        if claimed {
            let answer = async {
                while outcome().responses().is_empty() {
                    waiting.turn("the answer").await;
                }
            };
            // Discord takes none after that.
            let _ = tokio::time::timeout(ANSWER_LIMIT, answer).await;
        }
        outcome()
    }

    async fn events_done(&self) {
        let open = lock(&self.open_events).clone();
        for seq in open {
            self.event_done(seq).await;
        }
    }

    async fn event_done(&self, seq: u64) {
        let handled = || rda::__private::is_event_handled(&self.client, seq);
        // While it is on its way, a paused clock must not run ahead.
        held("the event to arrive", async {
            while handled().is_none() {
                self.check();
                tokio::task::yield_now().await;
            }
        })
        .await;
        let mut waiting = Waiting::new();
        while handled() == Some(false) {
            self.check();
            waiting.turn("the event's handlers to end").await;
        }
        lock(&self.open_events).remove(&seq);
    }

    /// Fails the test when the bot does not run any more.
    fn check(&self) {
        if self.running.is_finished() {
            let ended = lock(&self.ended).clone();
            let why = ended.unwrap_or_else(|| "it panicked".to_owned());
            panic!("the bot has stopped: {why}");
        }
    }
}

/// Greets the bot, which is in `guilds`; also gives the intents it asks for.
async fn greet(gateway: &FakeGateway, guilds: &[Value]) -> std::io::Result<(Connection, Intents)> {
    let mut connection = gateway.accept().await?;
    let interval = u64::try_from(HEARTBEAT.as_millis()).unwrap_or(u64::MAX);
    connection.hello(interval).await?;
    let identify: Value = serde_json::from_str(&connection.expect_op(2).await?)?;
    let intents = identify["d"]["intents"].as_u64().unwrap_or_default();
    let guilds: Vec<Value> = guilds
        .iter()
        .map(|guild| json!({"id": guild["id"], "unavailable": true}))
        .collect();
    let ready = json!({"v": 10, "session_id": "test", "resume_gateway_url": gateway.url(),
        "user": bot_user(), "guilds": guilds, "shard": [0, 1],
        "application": {"id": APPLICATION_ID.to_string(), "flags": FLAGS}});
    connection.dispatch("READY", &ready.to_string()).await?;
    Ok((connection, Intents::from_bits_retain(intents)))
}

/// What the gateway sends the bot.
enum ToBot {
    /// An event with its data as JSON.
    Event { name: String, data: String },
    /// A request for a heartbeat, and whom to tell when it came: the bot has
    /// sent everything before it, and all of that is kept by then.
    Heartbeat(oneshot::Sender<()>),
}

/// Sends the events of `queue`, and keeps what the bot sends in `requests`.
async fn serve(
    mut connection: Connection,
    mut queue: mpsc::UnboundedReceiver<ToBot>,
    requests: Arc<Mutex<Vec<Value>>>,
) {
    let mut beats = Vec::new();
    loop {
        tokio::select! {
            event = queue.recv() => match event {
                Some(ToBot::Event { name, data }) => {
                    if connection.dispatch(&name, &data).await.is_err() {
                        return;
                    }
                }
                Some(ToBot::Heartbeat(answered)) => {
                    // discord: developers/events/gateway.mdx, "Heartbeat
                    // Requests": the app answers this at once.
                    let request = r#"{"op":1,"s":null,"t":null,"d":null}"#;
                    if connection.send_raw(request).await.is_err() {
                        return;
                    }
                    beats.push(answered);
                }
                None => return,
            },
            received = connection.recv_any() => match received {
                Ok(None) => {
                    for answered in beats.drain(..) {
                        let _ = answered.send(());
                    }
                }
                Ok(Some(Received::Payload { text, .. })) => {
                    if let Ok(request) = serde_json::from_str(&text) {
                        lock(&requests).push(request);
                    }
                }
                Ok(Some(Received::Closed(_))) | Err(_) => return,
            },
        }
    }
}

/// What Discord answers while a bot starts, and to what most bots do.
fn discord(gateway: &FakeGateway, servers: &Servers) -> (MockDiscord, Answers) {
    let discord = MockDiscord::new();
    discord.respond_with(Method::Get, "/users/@me/guilds", {
        let servers = servers.clone();
        Arc::new(move |call| {
            MockResponse::json(200, servers.list(&call.path_and_query).to_string())
        })
    });
    let answers = answer_interactions(&discord);
    answers.own_ids();
    accept_messages(&discord, &answers);
    accept_commands(&discord);
    answer_from_known(&discord, servers, &answers);
    let application = json!({"id": APPLICATION_ID.to_string(), "name": "Test bot",
        "description": "", "flags": FLAGS, "flags_new": FLAGS.to_string(),
        "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
        "owner": sample_user(1, "owner"), "approximate_guild_count": 1,
        "approximate_user_install_count": 0, "approximate_user_authorization_count": 0,
        "explicit_content_filter": 0, "eligible_oauth2_scopes": [],
        "integration_types_config": {"0": {}}, "event_webhooks_status": 1});
    let limits = json!({"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 1});
    let address = json!({"url": gateway.url(), "shards": 1, "session_start_limit": limits});
    for (method, template, answer) in [
        (Method::Get, "/applications/@me", application),
        (Method::Get, "/gateway/bot", address),
    ] {
        discord.respond_always(
            method,
            template,
            MockResponse::json(200, answer.to_string()),
        );
    }
    (discord, answers)
}

fn sample_user(id: u64, name: &str) -> Value {
    json!({"id": id.to_string(), "username": name, "discriminator": "0"})
}

/// The emoji of a reaction, written as in a message.
fn reaction(emoji: &str) -> Value {
    // Not `CustomEmoji::parse`: an ID in a test may be a small number.
    let custom = || {
        let text = emoji.strip_prefix('<')?.strip_suffix('>')?;
        let mut parts = text.splitn(3, ':');
        let animated = parts.next()? == "a";
        let (name, id) = (parts.next()?, parts.next()?.parse::<u64>().ok()?);
        Some(json!({"id": id.to_string(), "name": name, "animated": animated}))
    };
    custom().unwrap_or_else(|| json!({"id": null, "name": emoji}))
}

fn bot_user() -> Value {
    json!({"id": APPLICATION_ID.to_string(), "username": "bot", "discriminator": "0", "bot": true})
}

fn id_of(interaction: &Value) -> u64 {
    interaction["id"]
        .as_str()
        .and_then(|id| id.parse().ok())
        .unwrap_or_default()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A test that panicked must not hide what the bot did.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Waits for `work` without letting a paused clock run ahead, which it does
/// whenever the program has nothing to do: also while something is on its way
/// through a socket.
async fn held<T>(what: &str, work: impl Future<Output = T>) -> T {
    let mut work = pin!(work);
    let waiting = Waiting::new();
    loop {
        tokio::select! {
            biased;
            out = &mut work => return out,
            () = tokio::task::yield_now() => waiting.check(what),
        }
    }
}

/// Waiting for something in turns, but not forever.
pub(crate) struct Waiting {
    turns: u32,
    since: std::time::Instant,
}

impl Waiting {
    // The real time: a paused clock says nothing about a test that hangs.
    #[allow(clippy::disallowed_methods)]
    pub(crate) fn new() -> Self {
        Self {
            turns: 0,
            since: std::time::Instant::now(),
        }
    }

    /// Lets the others work for a moment. `what` is waited for.
    #[track_caller]
    pub(crate) fn turn(&mut self, what: &str) -> impl Future<Output = ()> + use<> {
        self.check(what);
        self.turns += 1;
        // Most things take no time. The rest is asked for less and less often,
        // so that a paused clock gets through a long wait quickly.
        let pause = match self.turns {
            0..200 => None,
            200..1000 => Some(Duration::from_millis(1)),
            _ => Some(Duration::from_millis(20)),
        };
        async move {
            match pause {
                Some(pause) => RealClock::new().sleep(pause).await,
                None => tokio::task::yield_now().await,
            }
        }
    }

    #[track_caller]
    fn check(&self, what: &str) {
        assert!(
            self.since.elapsed() < LIMIT,
            "waited {} seconds for {what}",
            LIMIT.as_secs()
        );
    }
}

/// A server for [`TestClient`], as Discord describes it to a bot that is in
/// it.
///
/// It starts with the channel "general" ([`DEFAULT_CHANNEL_ID`], where
/// interactions come from), the owner (user 1), and the bot, whose role has
/// all permissions.
///
/// # Examples
///
/// ```
/// use rda::model::permissions::Permissions;
/// use rda_test::client::TestGuild;
///
/// let server = TestGuild::new(100)
///     .channel(21, "log")
///     .role(201, "Moderator", Permissions::KICK_MEMBERS)
///     .member(7)
///     .member_role(7, 201)
///     .bot_permissions(Permissions::SEND_MESSAGES);
/// assert_eq!(server.json()["member_count"], 3);
/// ```
#[derive(Clone, Debug)]
pub struct TestGuild {
    json: Value,
}

impl TestGuild {
    /// A server with the ID `id`.
    pub fn new(id: impl ToId<GuildMarker>) -> Self {
        let id = id.to_id().get();
        // discord: developers/resources/guild.mdx, "Guild Object", and
        // developers/events/gateway-events.mdx, "Guild Create Extra Fields".
        let json = json!({
            "id": id.to_string(), "name": "Test server", "icon": null, "splash": null,
            "discovery_splash": null, "owner_id": "1", "afk_channel_id": null,
            "afk_timeout": 300, "verification_level": 0, "default_message_notifications": 1,
            "explicit_content_filter": 0, "emojis": [], "stickers": [], "features": [],
            "mfa_level": 0, "application_id": null, "system_channel_id": null,
            "system_channel_flags": 0, "rules_channel_id": null, "vanity_url_code": null,
            "description": null, "banner": null, "premium_tier": 0,
            "premium_subscription_count": 0, "preferred_locale": "en-US",
            "public_updates_channel_id": null, "nsfw_level": 0,
            "premium_progress_bar_enabled": false, "safety_alerts_channel_id": null,
            "joined_at": "2026-01-01T00:00:00.000000+00:00", "large": false,
            "channels": [], "threads": [], "voice_states": [], "presences": [],
            "stage_instances": [], "guild_scheduled_events": [], "soundboard_sounds": [],
            "roles": [
                role(id, "@everyone", 0, Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES),
                role(BOT_ROLE, "Bot", 1, Permissions::ADMINISTRATOR),
            ],
            "members": [member(sample_user(1, "owner"), &[]), member(bot_user(), &[BOT_ROLE])],
        });
        Self { json }.channel(DEFAULT_CHANNEL_ID, "general")
    }

    /// The name of the server.
    #[must_use]
    pub fn name(self, name: &str) -> Self {
        self.edit(|guild| guild["name"] = json!(name))
    }

    /// Makes the user `user` the owner. Adds them as a member too, if they
    /// are none.
    #[must_use]
    pub fn owner(self, user: impl ToId<UserMarker>) -> Self {
        let user = user.to_id().get();
        let id = user.to_string();
        let known = self.json["members"]
            .as_array()
            .is_some_and(|members| members.iter().any(|m| m["user"]["id"] == *id));
        let guild = if known { self } else { self.member(user) };
        guild.edit(|guild| guild["owner_id"] = json!(id))
    }

    /// Adds a text channel, below the others.
    #[must_use]
    pub fn channel(self, id: impl ToId<ChannelMarker>, name: &str) -> Self {
        self.channel_of(id.to_id().get(), name, ChannelType::GuildText)
    }

    fn channel_of(self, id: u64, name: &str, kind: ChannelType) -> Self {
        self.edit(|guild| {
            let position = guild["channels"].as_array().map_or(0, Vec::len);
            push(
                &mut guild["channels"],
                json!({"id": id.to_string(), "type": kind.value(), "name": name,
                    "position": position, "permission_overwrites": []}),
            );
        })
    }

    /// Adds a voice channel, which everybody can see and join; see
    /// [`TestClient::voice_join`].
    #[must_use]
    pub fn voice_channel(self, id: impl ToId<ChannelMarker>, name: &str) -> Self {
        self.channel_of(id.to_id().get(), name, ChannelType::GuildVoice)
    }

    /// Adds a role: above the ones added before, below the bot's.
    #[must_use]
    pub fn role(self, id: impl ToId<RoleMarker>, name: &str, permissions: Permissions) -> Self {
        let id = id.to_id().get();
        self.edit(|guild| {
            // Before the bot's role, which is the last one and moves up.
            if let Some(roles) = guild["roles"].as_array_mut() {
                let position = roles.len() - 1;
                roles.insert(position, role(id, name, position, permissions));
                roles[position + 1]["position"] = json!(position + 1);
            }
        })
    }

    /// Adds the user `id`, named `user-<id>`, without roles; give it some
    /// with [`member_role`](Self::member_role).
    #[must_use]
    pub fn member(self, id: impl ToId<UserMarker>) -> Self {
        let id = id.to_id().get();
        let user = sample_user(id, &format!("user-{id}"));
        self.edit(|guild| push(&mut guild["members"], member(user, &[])))
    }

    /// Gives the member `user` the role `role`. Call it again for more roles.
    ///
    /// # Panics
    ///
    /// When [`member`](Self::member) has not added `user`.
    #[must_use]
    pub fn member_role(self, user: impl ToId<UserMarker>, role: impl ToId<RoleMarker>) -> Self {
        let (user, role) = (user.to_id().to_string(), role.to_id().to_string());
        self.edit(|guild| {
            let members = guild["members"].as_array_mut();
            let member = members
                .into_iter()
                .flatten()
                .find(|member| member["user"]["id"] == user.as_str())
                .unwrap_or_else(|| panic!("add the member {user} with `member` first"));
            push(&mut member["roles"], role.into());
        })
    }

    /// What the bot's role allows, instead of everything.
    #[must_use]
    pub fn bot_permissions(self, permissions: Permissions) -> Self {
        self.edit(|guild| {
            let roles = guild["roles"].as_array_mut();
            if let Some(role) = roles.and_then(|roles| roles.last_mut()) {
                role["permissions"] = json!(permissions.bits().to_string());
            }
        })
    }

    /// Changes the JSON itself, for what the other methods do not set: a
    /// voice channel, a feature, somebody in a voice channel.
    #[must_use]
    pub fn edit(mut self, change: impl FnOnce(&mut Value)) -> Self {
        change(&mut self.json);
        self
    }

    /// The data of the server's `GUILD_CREATE` event.
    pub fn json(&self) -> Value {
        let mut guild = self.json.clone();
        guild["member_count"] = json!(guild["members"].as_array().map_or(0, Vec::len));
        guild
    }
}

fn push(list: &mut Value, item: Value) {
    if let Some(list) = list.as_array_mut() {
        list.push(item);
    }
}

fn role(id: u64, name: &str, position: usize, permissions: Permissions) -> Value {
    json!({"id": id.to_string(), "name": name, "color": 0,
        "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null},
        "hoist": false, "position": position, "permissions": permissions.bits().to_string(),
        "managed": false, "mentionable": false, "flags": 0})
}

fn member(user: Value, roles: &[u64]) -> Value {
    let roles: Vec<String> = roles.iter().map(ToString::to_string).collect();
    json!({"user": user, "roles": roles, "joined_at": "2026-01-01T00:00:00Z",
        "deaf": false, "mute": false, "flags": 0})
}

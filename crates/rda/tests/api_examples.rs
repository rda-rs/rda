//! API examples: short handlers and client setups covering the developer
//! API, one module per topic. They are compiled with every feature on, so
//! they cannot drift from the API, and the tests at the bottom run some of
//! them against a mock Discord.

#![cfg(all(
    feature = "gateway",
    feature = "cache",
    feature = "flows",
    feature = "local-store",
    feature = "telemetry",
    not(target_arch = "wasm32")
))]
#![allow(dead_code, unreachable_pub, clippy::unused_async)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rda::prelude::*;

/// A stand-in for an application database.
#[derive(Default)]
pub struct Db {
    votes: AtomicU64,
}

impl Db {
    async fn record_vote(&self, _poll: u64, _choice: u8, _user: UserId) -> Result {
        self.votes.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    async fn purge_expired(&self) -> Result {
        Ok(())
    }

    async fn create_ticket(&self, _plan: &str, _detail: &str) -> Result<u64> {
        Ok(17)
    }
}

/// A stand-in for an application's per-roll statistics.
#[derive(Default)]
pub struct Stats {
    rolls: AtomicU64,
}

impl Stats {
    async fn record(&self, _user: UserId, _roll: u64) -> Result {
        self.rolls.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

/// Client setup: the builder with the most common settings.
mod client {
    use super::*;
    use crate::commands::{roll, tag};
    use crate::components::vote;
    use crate::modals::feedback_submitted;
    use crate::tasks::cleanup;

    /// Replies with pong
    #[command]
    pub async fn ping(ctx: Ctx) -> Result {
        ctx.reply("Pong!").await?;
        Ok(())
    }

    pub fn client(token: Token) -> Result<Client> {
        let client = Client::builder(token)
            // most common
            .commands((ping, roll, tag))
            .components(vote)
            .on(async |message: MessageCreate| {
                let _ = message;
                Ok(())
            })
            .state(Db::default())
            .state(Stats::default())
            // intermediate
            .modals(feedback_submitted)
            .tasks(cleanup)
            .on_error(async |ctx: ErrorCtx| {
                ctx.reply_default().await;
                Ok(())
            })
            .intents(Intents::MESSAGE_CONTENT)
            .dev_guild(GuildId::new(123).expect("a valid ID"))
            .allowed_mentions(AllowedMentions::none())
            .build()?;
        Ok(client)
    }
}

/// Errors: user errors with `bail!`, `ensure!` and `.or_user(..)`.
mod errors {
    use super::*;
    use rda::error::ErrorKind;

    /// The channel moderation actions are logged in.
    pub struct ModLog {
        pub channel: Option<ChannelId>,
    }

    /// Bans a member
    #[command(guild_only)]
    pub async fn ban(
        ctx: Ctx,
        cache: Arc<Cache>,
        #[option(desc = "Who to ban")] target: Member,
        #[option(desc = "Why")] reason: Option<String>,
    ) -> Result {
        ensure!(!target.user.is_bot(), "I don't ban bots.");
        if target.id() == ctx.user_id() {
            bail!("You can't ban yourself.");
        }
        ensure!(
            target.bannable(&ctx, &cache)?,
            "My highest role is below {}.",
            target.display_name()
        );
        let State(log) = ctx.state::<ModLog>()?; // internal error if not provided
        let _channel = log
            .channel
            .or_user("Set a mod-log channel with /setup first.")?;
        ctx.guild_id()?
            .ban(&ctx, target.id())
            .reason(reason.as_deref().unwrap_or("-"))
            .await?;
        ctx.reply(format!("Banned **{}**", target.display_name()))
            .await?;
        Ok(())
    }

    pub fn with_error_handler(builder: ClientBuilder) -> ClientBuilder {
        builder.on_error(async |ctx: ErrorCtx| {
            if let ErrorKind::Cooldown { remaining, .. } = ctx.error().kind() {
                ctx.reply(format!("Slow down! Try again in {}s.", remaining.as_secs()))
                    .ephemeral()
                    .await?;
                return Ok(());
            }
            ctx.reply_default().await;
            Ok(())
        })
    }
}

/// Events: closures and named functions with extractors.
mod events {
    use super::*;

    pub struct Config {
        pub welcome_channel: Option<ChannelId>,
    }

    pub async fn on_message_update(event: MessageUpdate, _cache: Arc<Cache>) -> Result {
        // `None` when the old message was not cached.
        let Some(old) = event.old.as_ref() else {
            return Ok(());
        };
        if *old.content != *event.new.content { /* .. */ }
        Ok(())
    }

    pub fn handlers(builder: ClientBuilder) -> ClientBuilder {
        builder
            .on(async |message: MessageCreate| {
                if message.content == "!ping" {
                    message.reply("Pong!").await?;
                }
                Ok(())
            })
            .on(
                async |event: GuildMemberAdd, State(config): State<Config>, ctx: EventCtx| {
                    if let Some(channel) = config.welcome_channel {
                        channel
                            .send(&ctx, format!("Welcome {}!", event.user.id.mention()))
                            .await?;
                    }
                    Ok(())
                },
            )
            .on(on_message_update)
    }
}

/// Commands: options, choices, autocomplete, groups and context menus.
mod commands {
    use super::*;

    /// Rolls a die
    #[command]
    pub async fn roll(
        ctx: Ctx,
        #[option(desc = "Number of sides", min = 2, max = 100)] sides: Option<u8>,
        State(stats): State<Stats>,
    ) -> Result {
        let n = ctx.id().get() % u64::from(sides.unwrap_or(6)) + 1;
        stats.record(ctx.user_id(), n).await?;
        ctx.reply(format!("🎲 {n}")).await?;
        Ok(())
    }

    #[derive(Choice, Clone, Copy, Debug)]
    pub enum Unit {
        Celsius,
        #[choice(name = "°F")]
        Fahrenheit,
    }

    #[derive(Args)]
    pub struct Location {
        /// City name
        #[option(autocomplete = city_names)]
        city: String,
        /// The unit to show
        unit: Option<Unit>,
    }

    /// Shows the weather
    #[command]
    pub async fn weather(ctx: Ctx, location: Location) -> Result {
        let unit = location.unit.map_or("°C", |unit| unit.choice_name());
        ctx.reply(format!("{}: 21 {unit}", location.city)).await?;
        Ok(())
    }

    const CITIES: &[&str] = &["Berlin", "Hamburg", "Munich", "Vienna", "Zurich"];

    pub async fn city_names(ctx: AutocompleteCtx, input: String) -> Vec<&'static str> {
        // The value typed so far in a sibling option, if any.
        let _country: Option<String> = ctx.partial("country");
        let input = input.to_lowercase();
        CITIES
            .iter()
            .copied()
            .filter(|city| city.to_lowercase().contains(&input))
            .take(25)
            .collect()
    }

    /// Manage tags
    #[group(subcommands(tag_add, tag_config))]
    pub struct tag;

    /// Add a tag
    #[command(name = "add")]
    pub async fn tag_add(
        ctx: Ctx,
        #[option(desc = "The tag's name")] name: String,
        #[option(desc = "The text")] content: String,
    ) -> Result {
        ctx.reply(format!("Added `{name}`: {content}")).await?;
        Ok(())
    }

    /// Tag settings
    #[group(name = "config", subcommands(tag_config_set))]
    pub struct tag_config;

    /// Change a tag setting
    #[command(name = "set")]
    pub async fn tag_config_set(ctx: Ctx, #[option(desc = "The value")] value: String) -> Result {
        ctx.reply(format!("Set to {value}.")).await?;
        Ok(())
    }

    #[command(user_menu = "Report user")]
    pub async fn report(ctx: Ctx, target: Target<User>) -> Result {
        ctx.reply(format!("Reported {}.", target.id.mention()))
            .ephemeral()
            .await?;
        Ok(())
    }

    #[command(message_menu = "Translate")]
    pub async fn translate(ctx: Ctx, target: Target<Message>) -> Result {
        ctx.reply(format!("{} characters", target.content.len()))
            .ephemeral()
            .await?;
        Ok(())
    }

    /// Launches the activity
    #[command(entry_point)]
    pub async fn launch(ctx: Ctx) -> Result {
        ctx.launch_activity().await?;
        Ok(())
    }

    /// The same `roll` without the macro.
    pub fn roll_by_hand() -> rda::interaction::builder::BuiltCommand {
        use rda::interaction::builder::CommandBuilder;
        use rda::model::command::CommandOption;

        CommandBuilder::slash("roll", "Rolls a die")
            .option(
                CommandOption::integer("sides", "Number of sides")
                    .value_range(Some(2.0), Some(100.0)),
            )
            .handler(async |ctx: Ctx, State(stats): State<Stats>| {
                let sides: Option<i64> = ctx.option("sides")?;
                let n = ctx.id().get() % sides.unwrap_or(6).unsigned_abs() + 1;
                stats.record(ctx.user_id(), n).await?;
                ctx.reply(format!("🎲 {n}")).await?;
                Ok(())
            })
    }
}

/// Routed components and Views.
mod components {
    use super::*;

    #[component("vote:{poll_id}:{choice}")]
    pub async fn vote(ctx: ComponentCtx, State(db): State<Db>, poll_id: u64, choice: u8) -> Result {
        db.record_vote(poll_id, choice, ctx.user_id()).await?;
        ctx.reply("Vote counted ✅").ephemeral().await?;
        Ok(())
    }

    /// Starts a poll
    #[command]
    pub async fn poll(ctx: Ctx) -> Result {
        let poll_id = ctx.id().get();
        ctx.reply("Pick one")
            .component(Component::row([
                Button::primary("Yes", vote::id(poll_id, 1)),
                Button::danger("No", vote::id(poll_id, 0)),
            ]))
            .await?;
        Ok(())
    }

    pub struct Counter {
        pub count: i64,
    }

    #[view]
    impl Counter {
        fn render(&self, ui: &mut Ui<Self>) {
            ui.content(format!("Count: **{}**", self.count));
            ui.button("+1", Self::inc).button("-1", Self::dec);
        }

        #[action]
        async fn inc(&mut self, _ctx: ComponentCtx) -> Result {
            self.count += 1;
            Ok(())
        }

        #[action]
        async fn dec(&mut self, _ctx: ComponentCtx, State(_db): State<Db>) -> Result {
            self.count -= 1;
            Ok(())
        }
    }

    /// A counter with buttons
    #[command]
    pub async fn counter(ctx: Ctx) -> Result {
        ctx.reply_view(Counter { count: 0 }).await?;
        Ok(())
    }
}

/// Modals: awaited and routed.
mod modals {
    use super::*;

    #[derive(Modal, Default)]
    #[modal(title = "Feedback")]
    pub struct Feedback {
        #[input(label = "Subject", max_length = 100)]
        pub subject: String,
        #[input(
            label = "Details",
            description = "Steps to reproduce",
            paragraph,
            placeholder = "What happened?"
        )]
        pub body: String,
    }

    /// Sends feedback
    #[command]
    pub async fn feedback(ctx: Ctx) -> Result {
        let (form, ctx) = ctx.modal::<Feedback>().timeout(mins(10)).await?;
        ctx.reply(format!("Thanks, got “{}”", form.subject))
            .ephemeral()
            .await?;
        Ok(())
    }

    #[modal("feedback:{ticket}")]
    pub async fn feedback_submitted(ctx: ModalCtx, form: Feedback, ticket: u64) -> Result {
        ctx.reply(format!("Ticket {ticket}: {}", form.subject))
            .ephemeral()
            .await?;
        Ok(())
    }

    /// Sends feedback on a ticket
    #[command]
    pub async fn ticket_feedback(ctx: Ctx, #[option(desc = "The ticket")] ticket: i64) -> Result {
        ctx.show_modal(Feedback::form(feedback_submitted::id(
            ticket.unsigned_abs(),
        )))
        .await
    }
}

/// Flows: several steps in one function.
mod flows {
    use super::*;

    #[derive(Modal, serde::Serialize, serde::Deserialize)]
    #[modal(title = "Your ticket")]
    pub struct Detail {
        #[input(label = "What happened?", paragraph)]
        text: String,
    }

    #[flow(version = 1, idle = mins(10), ttl = hours(24))]
    pub async fn ticket(flow: Flow, State(db): State<Db>) -> Result {
        let plan = flow
            .choose(
                "plan",
                "Which plan are you on?",
                &[("Basic", "basic"), ("Pro", "pro")],
            )
            .await?;
        let detail: Detail = flow.modal("detail").await?;
        if !flow
            .confirm("confirm", format!("Open a {plan} ticket?"))
            .await?
        {
            return flow.finish("Cancelled.").await;
        }
        let id: u64 = flow
            .once("create", async || {
                db.create_ticket(&plan, &detail.text).await
            })
            .await?;
        flow.finish(format!("Ticket #{id} opened")).await
    }

    /// Opens a support ticket
    #[command(defer = off)]
    pub async fn open_ticket(ctx: Ctx) -> Result {
        ctx.start_flow(ticket).await
    }
}

/// Tasks, jobs and background work.
mod tasks {
    use super::*;
    use rda::jobs::Jobs;

    #[task(every = hours(1))]
    pub async fn cleanup(_ctx: TaskCtx, State(db): State<Db>) -> Result {
        db.purge_expired().await?;
        Ok(())
    }

    #[derive(serde::Serialize, serde::Deserialize)]
    pub struct Reminder {
        user: UserId,
        channel: ChannelId,
        text: String,
    }

    #[job(max_attempts = 5, timeout = secs(30))]
    pub async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
        let user = reminder.user.mention();
        reminder
            .channel
            .send(
                &ctx,
                Reply::new()
                    .content(format!("{user} ⏰ {}", reminder.text))
                    .ping(user),
            )
            .await?;
        Ok(())
    }

    /// Reminds you later
    #[command]
    pub async fn remindme(
        ctx: Ctx,
        State(jobs): State<Jobs>,
        #[option(desc = "Minutes", min = 1, max = 10080)] minutes: i64,
        #[option(desc = "What to remind you of")] text: String,
    ) -> Result {
        let reminder = Reminder {
            user: ctx.user_id(),
            channel: ctx.channel_id(),
            text,
        };
        jobs.enqueue(remind, reminder)
            .after(mins(minutes.unsigned_abs()))
            .await?;
        ctx.reply("I'll remind you ⏰").ephemeral().await?;
        Ok(())
    }

    /// Exports in the background
    #[command]
    pub async fn export(ctx: Ctx) -> Result {
        ctx.reply("Working on it.").await?;
        let background = ctx.clone();
        // Dropping the handle leaves the task running.
        let _task = ctx.spawn(async move {
            // heavy work here
            let _ = background.followup("Done!").await;
        });
        Ok(())
    }
}

/// Middleware and plugins.
mod plugins {
    use super::*;
    use rda::middleware::{self, IgnoreBots};

    pub fn with_middleware(builder: ClientBuilder) -> ClientBuilder {
        builder
            .middleware(IgnoreBots)
            .middleware(middleware::command(async |ctx: Ctx, next| {
                let name = ctx.command_name().map(str::to_owned);
                let result = next.run(ctx).await;
                tracing::debug!(?name, ok = result.is_ok(), "command finished");
                result
            }))
            .middleware(middleware::outgoing(async |reply: Reply, next| {
                next.run(reply).await
            }))
    }

    /// Shows your rank
    #[command]
    pub async fn rank(ctx: Ctx, State(leveling): State<Leveling>) -> Result {
        ctx.reply(format!("{} XP per message", leveling.xp_per_message))
            .await?;
        Ok(())
    }

    pub struct Leveling {
        pub xp_per_message: u32,
    }

    impl Plugin for Leveling {
        fn build(self, app: &mut App) -> Result {
            app.state(self)
                .commands(rank)
                .on(async |_: Ready| {
                    tracing::info!("leveling ready");
                    Ok(())
                })
                .tasks(crate::tasks::cleanup);
            Ok(())
        }
    }

    pub fn with_plugin(token: Token) -> ClientBuilder {
        Client::builder(token)
            .plugin(Leveling { xp_per_message: 5 })
            .plugin_fn(|app: &mut App| {
                app.commands(crate::client::ping);
                Ok(())
            })
    }
}

/// REST without a gateway connection.
mod http_only {
    use super::*;

    pub async fn rest(channel: ChannelId) -> Result {
        let http = Http::new(Token::from_env()?);
        channel.send(&http, "Deploy finished ✅").await?;
        let response = http.raw(rda::http::route::Method::Get, "/gateway").await?;
        let _value: serde_json::Value = response.json()?;
        Ok(())
    }

    pub async fn webhook(url: &str) -> Result {
        WebhookHttp::new(url)?
            .send("Build #42 passed")
            .username("CI")
            .await?;
        Ok(())
    }
}

/// The hello bot and a typical production `main`.
mod progressive {
    use super::*;

    /// Replies with pong
    #[command]
    async fn ping(ctx: Ctx) -> Result {
        ctx.reply("Pong! 🏓").await?;
        Ok(())
    }

    pub async fn hello() -> Result {
        Client::builder(Token::from_env()?)
            .commands(ping)
            .run()
            .await
    }

    /// Bans a member
    #[command(
        guild_only,
        default_permissions = BAN_MEMBERS,
        bot_permissions = BAN_MEMBERS
    )]
    pub async fn ban(
        ctx: Ctx,
        cache: Arc<Cache>,
        #[option(desc = "Who to ban")] target: Member,
        #[option(desc = "Why", max_length = 512)] reason: Option<String>,
    ) -> Result {
        ensure!(
            target.bannable(&ctx, &cache)?,
            "I can't ban {}: their role is above mine.",
            target.display_name()
        );
        ctx.guild_id()?
            .ban(&ctx, target.id())
            .reason(reason.as_deref().unwrap_or("No reason"))
            .delete_messages(days(1))
            .await?;
        ctx.reply(format!("🔨 Banned **{}**", target.display_name()))
            .await?;
        Ok(())
    }

    pub async fn production() -> Result {
        rda::telemetry::init()?;
        Client::builder(Token::from_env()?)
            .state(Db::default())
            .state(Stats::default())
            .commands((crate::commands::roll, crate::components::poll, ban))
            .components(crate::components::vote)
            .tasks(crate::tasks::cleanup)
            .jobs(crate::tasks::remind)
            .store(Store::local("data")?)
            .run()
            .await
    }
}

/// The reply family: reply, defer, followup, update and edit.
mod replies {
    use super::*;

    /// Shows a few replies
    #[command]
    pub async fn status(ctx: Ctx) -> Result {
        // Usually unnecessary: an automatic defer runs after 2.5 seconds.
        ctx.defer().await?;
        let handle = ctx
            .reply(Embed::new().title("Status").color(Color::BLURPLE))
            .file(Upload::bytes("status.txt", "all good"))
            .await?;
        handle.edit("Status: all good").await?;
        ctx.followup("Checked just now.").ephemeral().await?;
        // A clickable mention of the slash command `/roll`.
        let roll = ctx.mention_command(crate::commands::roll)?;
        ctx.channel_id().send(&ctx, format!("Try {roll}")).await?;
        Ok(())
    }

    #[component("refresh")]
    pub async fn refresh(ctx: ComponentCtx) -> Result {
        // Edits the message the button is on.
        ctx.update("Refreshed.").await?;
        Ok(())
    }
}

/// Waiting for messages and reactions, and per-guild state.
mod waits {
    use super::*;

    #[derive(Default)]
    pub struct Counter {
        pub uses: AtomicU64,
    }

    /// Asks for your name
    #[command]
    pub async fn name(ctx: Ctx, GuildState(counter): GuildState<Counter>) -> Result {
        counter.uses.fetch_add(1, Ordering::Relaxed);
        let user = ctx.user_id();
        let answer = ctx
            .wait_for(move |message: &MessageCreate| message.author.id == user)
            .timeout(mins(1));
        ctx.reply("What is your name?").await?;
        // A timeout is `None`, not an error.
        let Some(message) = answer.await? else {
            return Ok(());
        };
        message
            .reply(format!("Hello, {}!", message.content))
            .await?;
        Ok(())
    }

    pub async fn count_reactions(ctx: EventCtx, message: MessageId) -> Result<usize> {
        let reactions = ctx
            .collect(move |reaction: &ReactionAdd| reaction.message_id == message)
            .max(10)
            .idle(secs(30))
            .await?;
        Ok(reactions.len())
    }
}

/// A larger deployment: telemetry, cache policy, shard range, health.
mod advanced {
    use super::*;
    use rda::cache::{CachePolicy, MemberPolicy};
    use rda::config::ShardRange;
    use rda::middleware::IgnoreBots;

    pub async fn production() -> Result {
        rda::telemetry::init_with(rda::telemetry::Telemetry::json())?;
        Client::builder(Token::from_env()?)
            .plugin(crate::plugins::Leveling { xp_per_message: 5 })
            .middleware(IgnoreBots)
            .intents(Intents::GUILD_MEMBERS)
            .cache(
                CachePolicy::default()
                    .messages(rda::cache::Lru(100).keep(|message| message.pinned))
                    .members(MemberPolicy::voice().or(MemberPolicy::own())),
            )
            .store(Store::local("data")?)
            .shards(ShardRange::from_ordinal(0, 4, 16)?)
            .health_server(([0, 0, 0, 0], 9000))
            .run()
            .await
    }
}

mod tests {
    use super::*;
    use rda_test::bot::TestBot;

    #[tokio::test(start_paused = true)]
    async fn roll_answers_with_a_number() {
        let bot = TestBot::new(|router| {
            router
                .state(Stats::default())
                .register(crate::commands::roll)
        });
        let out = bot.slash("roll").option("sides", 2).send().await;
        let content = out.reply().and_then(|reply| reply.content());
        assert!(matches!(content, Some("🎲 1" | "🎲 2")), "{content:?}");
        assert!(!out.reply().is_some_and(|reply| reply.ephemeral()));
    }

    #[tokio::test(start_paused = true)]
    async fn the_vote_button_counts() {
        let bot = TestBot::new(|router| {
            router
                .state(Db::default())
                .register(crate::components::poll)
                .register_component(crate::components::vote)
        });
        let click = bot.click("vote:7:1", 1).send().await;
        assert_eq!(
            click.reply().and_then(|reply| reply.content()),
            Some("Vote counted ✅")
        );
        assert!(click.reply().is_some_and(|reply| reply.ephemeral()));
    }

    #[test]
    fn the_client_builds() {
        let token = Token::new("token").expect("a token");
        let client = crate::client::client(token.clone()).expect("a valid setup");
        assert_eq!(client.commands().len(), 3);
        let built = crate::plugins::with_plugin(token)
            .build()
            .expect("a valid setup");
        assert_eq!(built.commands().len(), 2);
    }
}

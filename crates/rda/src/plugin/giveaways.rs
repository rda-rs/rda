//! [`Giveaways`]: members enter with a button, and winners are drawn when
//! the time is up.

use std::sync::Arc;
use std::time::Duration;

use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_http::builders::component::{Button, Component};
use rda_http::builders::{AllowedMentions, Embed, Reply};
use rda_model::color::Color;
use rda_model::command::{CommandOption, CommandSpec};
use rda_model::id::{ChannelId, GuildId, MessageId, UserId};
use rda_model::interaction::InteractionContextType;
use rda_model::permissions::Permissions;
use rda_model::str::Str;
use rda_model::timestamp::Timestamp;
use rda_model::utils::args::MessageLink;
use rda_store::Expect;

use super::settings::{ignore_unknown, saved};
use super::{App, Plugin};
use crate::error::{Error, Result};
use crate::ext::{AsHttp, ChannelIdExt as _, MessageExt as _, MessageRef};
use crate::interaction::builder::{CommandBuilder, ComponentBuilder, GroupBuilder};
use crate::interaction::command::SlashOption as _;
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::Ctx;
use crate::jobs::{JobCtx, JobHandler, Jobs};
use crate::store::Store;

/// The prefix of the button's custom ID.
const BUTTON: &str = "rda-giveaway:";
/// The entries of a giveaway are spread over this many store entries, so
/// that many members can enter at the same time.
const BUCKETS: u64 = 16;
/// How often a write is tried again when others write the same entry.
const ATTEMPTS: usize = 16;
const MAX_WINNERS: u32 = 20;
const MIN_DURATION: Duration = Duration::from_secs(10);
const MAX_DURATION: Duration = Duration::from_secs(90 * 24 * 60 * 60);
/// How long a giveaway can be drawn again after it ended.
const KEEP: Duration = Duration::from_secs(30 * 24 * 60 * 60);

saved! {
    /// A giveaway, saved under its message's ID.
    struct Giveaway {
        guild: Option<GuildId>,
        channel: Option<ChannelId>,
        host: Option<UserId>,
        prize: String,
        winners: u32,
        /// When it ends, in Unix milliseconds.
        ends: i64,
        /// Whether the winners were drawn.
        ended: bool,
        /// Whether they were told.
        announced: bool,
        /// Everyone drawn so far.
        drawn: Vec<UserId>,
        /// How many members had entered when it ended.
        entries: u32,
    }
}

/// A plugin for giveaways. Members who may manage the server start one with
/// `/giveaway start`; everyone can enter with the button under its message,
/// and leave again with another click. When the time is up the bot draws
/// the winners and names them.
///
/// `/giveaway end` ends one early, and `/giveaway reroll` draws a new winner,
/// up to 30 days after the end.
///
/// The plugin needs a store on the client: it holds the giveaways, their
/// entries and the [job](crate::jobs) that ends them. With a store that
/// outlasts a restart, such as `Store::local`, a giveaway that runs out
/// while the bot is offline ends when it is back.
///
/// ```
/// use rda::plugin::Giveaways;
/// use rda::prelude::*;
/// use rda::store::Store;
///
/// let client = Client::builder(Token::new("token").unwrap())
///     .store(Store::in_memory())
///     .plugin(Giveaways::new().button("Count me in"))
///     .build()
///     .expect("a valid setup");
/// # let _ = client;
/// ```
///
/// The bot needs View Channel, Send Messages and Embed Links in the channel
/// of a giveaway.
#[derive(Clone, Debug)]
#[must_use = "a plugin does nothing until it is added to a client"]
pub struct Giveaways {
    button: String,
}

impl Default for Giveaways {
    fn default() -> Self {
        Self {
            button: "Enter".to_owned(),
        }
    }
}

impl Giveaways {
    /// The plugin with its default texts.
    pub fn new() -> Self {
        Self::default()
    }

    /// The label of the button members enter with, by default "Enter"; up to
    /// 80 characters.
    pub fn button(mut self, label: impl Into<String>) -> Self {
        self.button = label.into();
        self
    }
}

impl Plugin for Giveaways {
    fn build(self, app: &mut App<'_>) -> Result {
        app.requires_store();
        app.jobs(EndGiveaway);
        let label: Arc<str> = self.button.into();
        let start = CommandSpec::slash("start", "Starts a giveaway in this channel")
            .option(
                CommandOption::string("prize", "What can be won")
                    .required()
                    .max_length(200),
            )
            .option(Duration::option(
                "duration",
                "How long it runs, such as 2h or 7d",
            ))
            .option(
                CommandOption::integer("winners", "How many win, 1 by default")
                    .min_value(1.0)
                    .max_value(f64::from(MAX_WINNERS)),
            );
        let link = || MessageLink::option("giveaway", "The link to the giveaway's message");
        let group = CommandSpec::slash("giveaway", "Runs giveaways")
            .default_member_permissions(Permissions::MANAGE_GUILD)
            .contexts([InteractionContextType::Guild]);
        app.commands(
            GroupBuilder::from_spec(group)
                .ephemeral()
                .subcommand(CommandBuilder::from_spec(start).handler(move |ctx: Ctx| {
                    let label = Arc::clone(&label);
                    async move { start_giveaway(&ctx, &label).await }
                }))
                .subcommand(
                    CommandBuilder::from_spec(
                        CommandSpec::slash("end", "Ends a giveaway now").option(link()),
                    )
                    .handler(async |ctx: Ctx| {
                        let (store, message, _) = named(&ctx).await?;
                        ctx.defer_ephemeral().await?;
                        finish(&ctx, &store, message).await?;
                        ctx.reply("The giveaway is over.").await?;
                        Ok(())
                    }),
                )
                .subcommand(
                    CommandBuilder::from_spec(
                        CommandSpec::slash("reroll", "Draws a new winner of a giveaway that ended")
                            .option(link()),
                    )
                    .handler(async |ctx: Ctx| {
                        let (store, message, _) = named(&ctx).await?;
                        ctx.defer_ephemeral().await?;
                        reroll(&ctx, &store, message).await
                    }),
                )
                .build(),
        );
        app.components(
            ComponentBuilder::new(BUTTON).handler(async |ctx: ComponentCtx| enter(&ctx).await),
        );
        Ok(())
    }
}

fn key(message: MessageId) -> String {
    format!("rda:giveaway:{message}")
}

/// Reads a giveaway with its version in the store.
async fn load(store: &Store, message: MessageId) -> Result<Option<(Giveaway, u64)>> {
    let Some(mut entry) = store.kv().get(&key(message)).await? else {
        return Ok(None);
    };
    let giveaway = rda_model::json::from_slice(&mut entry.value)?;
    Ok(Some((giveaway, entry.version)))
}

/// How long what belongs to a giveaway is kept from `now`.
fn keep(giveaway: &Giveaway, now: Wall) -> Duration {
    let left = giveaway.ends.saturating_sub(now.as_unix_millis());
    KEEP + Duration::from_millis(u64::try_from(left).unwrap_or(0))
}

/// Saves `giveaway` if it is still at `version`; `false` when it changed.
async fn save(
    store: &Store,
    message: MessageId,
    giveaway: &Giveaway,
    expect: Expect,
) -> Result<bool> {
    let value = rda_model::json::to_vec(giveaway)?;
    let ttl = keep(giveaway, store.kv().now().await?);
    match store
        .kv()
        .put(&key(message), value, Some(ttl), expect)
        .await
    {
        Ok(_) => Ok(true),
        Err(error) if error.is_conflict() => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// The giveaway whose link a command was given, which must be one of this
/// server.
async fn named(ctx: &Ctx) -> Result<(Store, MessageId, Giveaway)> {
    let link: MessageLink = ctx.option("giveaway")?;
    let store = Store::clone(&*ctx.state::<Store>()?);
    let found = load(&store, link.message_id()).await?;
    match found {
        Some((giveaway, _)) if giveaway.guild == Some(ctx.guild_id()?) => {
            Ok((store, link.message_id(), giveaway))
        }
        _ => Err(Error::user(
            "There is no giveaway at this message, or it ended more than 30 days ago.",
        )),
    }
}

/// `/giveaway start`.
async fn start_giveaway(ctx: &Ctx, label: &str) -> Result {
    let prize: String = ctx.option("prize")?;
    let duration: Duration = ctx.option("duration")?;
    let winners: Option<u32> = ctx.option("winners")?;
    if !(MIN_DURATION..=MAX_DURATION).contains(&duration) {
        return Err(Error::user(
            "A giveaway runs for at least 10 seconds and at most 90 days.",
        ));
    }
    ctx.defer_ephemeral().await?;
    let store = Store::clone(&*ctx.state::<Store>()?);
    let ends = store.kv().now().await?.saturating_add(duration);
    let giveaway = Giveaway {
        guild: Some(ctx.guild_id()?),
        channel: Some(ctx.channel_id()),
        host: Some(ctx.user_id()),
        prize,
        winners: winners.unwrap_or(1),
        ends: ends.as_unix_millis(),
        ..Giveaway::default()
    };
    let reply = Reply::new()
        .embed(running(&giveaway))
        .component(Component::row([Button::primary(
            label.to_owned(),
            format!("{BUTTON}enter"),
        )]));
    let message = ctx.channel_id().send(ctx, reply).await?;
    let planned = async {
        save(&store, message.id, &giveaway, Expect::Absent).await?;
        ctx.state::<Jobs>()?
            .enqueue(EndGiveaway, message.id)
            .at(ends)
            .unique(message.id.to_string())
            .await?;
        Ok(())
    }
    .await;
    if let Err(error) = planned {
        // Without its job it would never end.
        message.delete(ctx).await?;
        return Err(error);
    }
    ctx.reply("The giveaway has started.").await?;
    Ok(())
}

/// The message of a giveaway that runs.
fn running(giveaway: &Giveaway) -> Embed {
    let mut lines = Vec::new();
    if let Some(ends) = Timestamp::from_unix_millis(giveaway.ends) {
        lines.push(format!(
            "Ends {} ({})",
            ends.relative(),
            ends.long_date_short_time()
        ));
    }
    lines.push(format!("Winners: **{}**", giveaway.winners));
    if let Some(host) = giveaway.host {
        lines.push(format!("Started by {}", host.mention()));
    }
    Embed::new()
        .title(format!("Giveaway: {}", giveaway.prize))
        .color(Color::BLURPLE)
        .description(lines.join("\n"))
}

/// A click on the button: enters the member, or takes them out again.
async fn enter(ctx: &ComponentCtx) -> Result {
    ctx.defer_ephemeral().await?;
    let store = Store::clone(&*ctx.state::<Store>()?);
    let message = ctx
        .message_id()
        .ok_or_else(|| Error::internal("a giveaway's button without its message"))?;
    let Some((giveaway, _)) = load(&store, message).await? else {
        return Err(Error::user("This giveaway is not open."));
    };
    if giveaway.ended || giveaway.ends <= store.kv().now().await?.as_unix_millis() {
        return Err(Error::user("This giveaway is over."));
    }
    let entered = toggle(&store, message, &giveaway, ctx.user_id()).await?;
    ctx.reply(if entered {
        "You are in, good luck! Click again to leave the giveaway."
    } else {
        "You have left the giveaway."
    })
    .ephemeral()
    .await?;
    Ok(())
}

fn bucket(message: MessageId, number: u64) -> String {
    format!("rda:giveaway:{message}:{number}")
}

/// Adds `user` to the entries or removes them; whether they are in now.
async fn toggle(
    store: &Store,
    message: MessageId,
    giveaway: &Giveaway,
    user: UserId,
) -> Result<bool> {
    // The low bits of an ID count up within a millisecond; the time above
    // them spreads the members evenly.
    let key = bucket(message, (user.get() >> 22) % BUCKETS);
    for _ in 0..ATTEMPTS {
        let (mut users, expect) = match store.kv().get(&key).await? {
            Some(mut entry) => (
                rda_model::json::from_slice::<Vec<UserId>>(&mut entry.value)?,
                Expect::Version(entry.version),
            ),
            None => (Vec::new(), Expect::Absent),
        };
        let before = users.len();
        users.retain(|entered| *entered != user);
        let entered = users.len() == before;
        if entered {
            users.push(user);
        }
        let ttl = keep(giveaway, store.kv().now().await?);
        let value = rda_model::json::to_vec(&users)?;
        match store.kv().put(&key, value, Some(ttl), expect).await {
            Ok(_) => return Ok(entered),
            Err(error) if error.is_conflict() => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(Error::user(
        "Too many members are entering right now; please try again.",
    ))
}

/// Everyone who entered.
async fn entries(store: &Store, message: MessageId) -> Result<Vec<UserId>> {
    let mut all = Vec::new();
    for number in 0..BUCKETS {
        if let Some(mut entry) = store.kv().get(&bucket(message, number)).await? {
            all.append(&mut rda_model::json::from_slice(&mut entry.value)?);
        }
    }
    Ok(all)
}

/// Draws up to `count` of `users` at random, each with the same chance.
fn draw(mut users: Vec<UserId>, count: usize) -> Vec<UserId> {
    let count = count.min(users.len());
    for index in 0..count {
        let left = users.len() - index;
        let step = crate::jobs::random(index) % u64::try_from(left).unwrap_or(1);
        users.swap(index, index + usize::try_from(step).unwrap_or(0));
    }
    users.truncate(count);
    users
}

/// Ends the giveaway of `message`: draws the winners once, however often it
/// runs, and names them.
async fn finish(via: &impl AsHttp, store: &Store, message: MessageId) -> Result {
    let giveaway = loop {
        let Some((mut giveaway, version)) = load(store, message).await? else {
            return Ok(());
        };
        if giveaway.ended {
            break giveaway;
        }
        let users = entries(store, message).await?;
        giveaway.entries = u32::try_from(users.len()).unwrap_or(u32::MAX);
        giveaway.drawn = draw(users, usize::try_from(giveaway.winners).unwrap_or(1));
        giveaway.ended = true;
        if save(store, message, &giveaway, Expect::Version(version)).await? {
            break giveaway;
        }
    };
    let Some(channel) = giveaway.channel.filter(|_| !giveaway.announced) else {
        return Ok(());
    };
    let shown = MessageRef::new(channel, message)
        .edit(via, Reply::new().embed(over(&giveaway)).clear_components())
        .await;
    // The winners are named even when someone deleted the message.
    ignore_unknown(shown.map(drop))?;
    announce(via, &giveaway, message, &giveaway.drawn).await?;
    let announced = Giveaway {
        announced: true,
        ..giveaway
    };
    save(store, message, &announced, Expect::Any).await?;
    Ok(())
}

/// The message of a giveaway that ended.
fn over(giveaway: &Giveaway) -> Embed {
    Embed::new()
        .title(format!("Giveaway: {}", giveaway.prize))
        .color(Color::DARK_GREY)
        .description(format!(
            "Ended\nEntries: **{}**\nWinners: {}",
            giveaway.entries,
            names(&giveaway.drawn)
        ))
}

fn names(users: &[UserId]) -> String {
    if users.is_empty() {
        return "nobody entered".to_owned();
    }
    let names: Vec<_> = users
        .iter()
        .map(|user| user.mention().to_string())
        .collect();
    names.join(", ")
}

/// Names `winners` in the giveaway's channel.
async fn announce(
    via: &impl AsHttp,
    giveaway: &Giveaway,
    message: MessageId,
    winners: &[UserId],
) -> Result {
    let Some(channel) = giveaway.channel else {
        return Ok(());
    };
    let link = rda_model::format::message_link(giveaway.guild, channel, message);
    let text: Str = if winners.is_empty() {
        format!("The giveaway is over, but nobody entered: {link}").into()
    } else {
        format!(
            "Congratulations {}, you won **{}**! {link}",
            names(winners),
            rda_model::format::escape_markdown(&giveaway.prize)
        )
        .into()
    };
    let reply = Reply::new()
        .content(text)
        .mentions(AllowedMentions::none().users(winners.iter().copied()));
    channel.send(via, reply).await?;
    Ok(())
}

/// `/giveaway reroll`: one more winner, who has not won before.
async fn reroll(ctx: &Ctx, store: &Store, message: MessageId) -> Result {
    for _ in 0..ATTEMPTS {
        let Some((mut giveaway, version)) = load(store, message).await? else {
            break;
        };
        if !giveaway.ended {
            return Err(Error::user(
                "This giveaway still runs; end it with `/giveaway end` first.",
            ));
        }
        let mut users = entries(store, message).await?;
        users.retain(|user| !giveaway.drawn.contains(user));
        let winner = draw(users, 1);
        if winner.is_empty() {
            return Err(Error::user("Everyone who entered has already won."));
        }
        giveaway.drawn.extend(&winner);
        if save(store, message, &giveaway, Expect::Version(version)).await? {
            announce(ctx, &giveaway, message, &winner).await?;
            ctx.reply("A new winner was drawn.").await?;
            return Ok(());
        }
    }
    Err(Error::user(
        "The giveaway changed meanwhile; please try again.",
    ))
}

/// The job that ends a giveaway when its time is up.
struct EndGiveaway;

impl JobHandler for EndGiveaway {
    type Payload = MessageId;
    const NAME: &'static str = "rda-giveaway-end";

    fn run(&self, ctx: JobCtx, message: MessageId) -> BoxFuture<'static, Result> {
        Box::pin(async move {
            let store = ctx.jobs().store().clone();
            finish(&ctx, &store, message).await
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn draws_are_fair_and_without_repeats() {
        let users: Vec<_> = (1..=5).map(|id| UserId::new(id).unwrap()).collect();
        let mut wins = std::collections::BTreeMap::<_, u32>::new();
        for _ in 0..5000 {
            let drawn = draw(users.clone(), 2);
            assert_eq!(drawn.iter().collect::<BTreeSet<_>>().len(), 2);
            for user in drawn {
                *wins.entry(user).or_default() += 1;
            }
        }
        // 2000 expected each; 10 standard deviations are about 350.
        assert!(
            wins.len() == 5 && wins.values().all(|&count| (1650..2350).contains(&count)),
            "{wins:?}"
        );
        assert_eq!(draw(users, 9).len(), 5);
        assert!(draw(Vec::new(), 1).is_empty());
    }
}

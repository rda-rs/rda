//! [`Starboard`]: shows messages with many stars in a channel of their own.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use rda_http::builders::{Embed, Reply};
use rda_model::color::Color;
use rda_model::command::{CommandOption, CommandSpec};
use rda_model::format::{custom_emoji, message_link};
use rda_model::id::{ChannelId, GuildId, MessageId, UserId};
use rda_model::interaction::InteractionContextType;
use rda_model::message::{Message, MessageReactionEmoji, ReactionEmoji};
use rda_model::permissions::{MemberView, Permissions};
use rda_store::Expect;

use super::settings::{Guilds, cut, ignore_unknown, saved};
use super::{App, Plugin};
use crate::config::ConfigSection;
use crate::error::{Error, Result};
use crate::event::{EventCtx, ReactionAdd, ReactionRemove};
use crate::ext::{ChannelIdExt as _, MessageExt as _, MessageRef};
use crate::interaction::builder::CommandBuilder;
use crate::interaction::command::SlashOption as _;
use crate::interaction::ctx::Ctx;
use crate::interaction::resolved::TextChannel;
use crate::store::Store;

const DEFAULT_THRESHOLD: u32 = 3;
/// How long reactions are collected before the board is updated, so that
/// many at once cost one update.
const COLLECT: Duration = Duration::from_secs(2);
// discord: developers/resources/message.mdx, "Embed Limits".
const TEXT_CHARS: usize = 4096;

saved! {
    /// One guild's settings.
    struct Settings {
        channel: Option<ChannelId>,
        threshold: Option<u32>,
    }
}

impl ConfigSection for Settings {
    const NAME: &'static str = "rda-starboard";
}

/// A plugin that shows popular messages in a channel of their own: once a
/// message has enough reactions with the star emoji, the bot posts a copy
/// of it to the board with the number of stars, keeps the number current,
/// and removes the copy when too few are left.
///
/// Name each server's board in code with [`channel`](Self::channel), let
/// the servers choose for themselves with [`command`](Self::command), or
/// both: what a server saved with the command wins. The plugin needs a
/// store on the client, in which it remembers the posted copies.
///
/// ```
/// use rda::plugin::Starboard;
/// use rda::prelude::*;
/// use rda::store::Store;
///
/// let (guild, board) = (GuildId::new(1).unwrap(), ChannelId::new(2).unwrap());
/// let client = Client::builder(Token::new("token").unwrap())
///     .store(Store::in_memory())
///     .plugin(Starboard::new().channel(guild, board).threshold(5).command())
///     .build()
///     .expect("a valid setup");
/// # let _ = client;
/// ```
///
/// # What is left out
///
/// Messages are only copied from channels everyone in the server can see,
/// so nothing leaks from a private channel, and messages from
/// age-restricted channels only to an age-restricted board. The plugin
/// reads both from the cache, so it needs the cache on. Messages on the
/// board itself are never copied.
///
/// Members can star their own messages; Discord's count includes them.
///
/// The bot needs Read Message History in the channels and Send Messages in
/// the board. The text of the messages needs the privileged
/// `MESSAGE_CONTENT` intent; without it the copy has only the link, the
/// author and the image.
#[derive(Clone, Debug)]
#[must_use = "a plugin does nothing until it is added to a client"]
pub struct Starboard {
    guilds: Guilds<Settings>,
    emoji: ReactionEmoji,
    threshold: u32,
}

impl Default for Starboard {
    fn default() -> Self {
        Self {
            guilds: Guilds::default(),
            emoji: ReactionEmoji::from("⭐"),
            threshold: DEFAULT_THRESHOLD,
        }
    }
}

impl Starboard {
    /// A starboard for ⭐ from 3 stars, without channels yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Shows the popular messages of `guild` in `channel`.
    pub fn channel(mut self, guild: GuildId, channel: ChannelId) -> Self {
        self.guilds.fixed(guild).channel = Some(channel);
        self
    }

    /// Counts reactions with `emoji`, by default ⭐: a Unicode emoji or a
    /// custom emoji, as for
    /// [`ReactionRoles::bind`](super::ReactionRoles::bind).
    pub fn emoji(mut self, emoji: impl Into<ReactionEmoji>) -> Self {
        self.emoji = emoji.into();
        self
    }

    /// How many stars a message needs, by default 3. A server can choose
    /// another number with the command.
    pub fn threshold(mut self, stars: u32) -> Self {
        self.threshold = stars;
        self
    }

    /// Adds the command `/starboard`, with which members who may manage the
    /// server choose the board and the number of stars. It saves them in
    /// the client's store.
    pub fn command(mut self) -> Self {
        self.guilds.command = true;
        self
    }
}

/// The plugin at work.
struct Board {
    settings: Starboard,
    /// The messages an update is planned for.
    planned: Mutex<HashSet<MessageId>>,
}

impl Plugin for Starboard {
    fn build(self, app: &mut App<'_>) -> Result {
        if self.guilds.is_empty() {
            return Err(Error::user(
                "`Starboard` has no board; name a server's channel with `channel`, or add the \
                 command with `command`.",
            ));
        }
        if self.threshold == 0 {
            return Err(Error::user(
                "A `Starboard` needs a threshold of at least 1.",
            ));
        }
        app.requires_store();
        let command = self.guilds.command;
        let board = Arc::new(Board {
            settings: self,
            planned: Mutex::default(),
        });
        let added = Arc::clone(&board);
        app.on(move |reaction: ReactionAdd, ctx: EventCtx| {
            let board = Arc::clone(&added);
            async move {
                board.plan(
                    &ctx,
                    reaction.guild_id,
                    reaction.channel_id,
                    reaction.message_id,
                    &reaction.emoji,
                )
            }
        });
        let removed = Arc::clone(&board);
        app.on(move |reaction: ReactionRemove, ctx: EventCtx| {
            let board = Arc::clone(&removed);
            async move {
                board.plan(
                    &ctx,
                    reaction.guild_id,
                    reaction.channel_id,
                    reaction.message_id,
                    &reaction.emoji,
                )
            }
        });
        if command {
            let spec = CommandSpec::slash("starboard", "Shows popular messages in a channel")
                .default_member_permissions(Permissions::MANAGE_GUILD)
                .contexts([InteractionContextType::Guild])
                .option(TextChannel::option("channel", "Where to show them").optional())
                .option(
                    CommandOption::integer("stars", "How many stars a message needs")
                        .min_value(1.0)
                        .max_value(1000.0),
                )
                .option(CommandOption::boolean("off", "Turns the starboard off"));
            app.commands(
                CommandBuilder::from_spec(spec)
                    .ephemeral()
                    .handler(move |ctx: Ctx| {
                        let board = Arc::clone(&board);
                        async move { board.set(&ctx).await }
                    }),
            );
        }
        Ok(())
    }
}

impl Board {
    /// Updates the message's copy soon, unless that is planned already.
    fn plan(
        self: Arc<Self>,
        ctx: &EventCtx,
        guild: Option<GuildId>,
        channel: ChannelId,
        message: MessageId,
        emoji: &MessageReactionEmoji,
    ) -> Result {
        let Some(guild) = guild.filter(|_| self.settings.emoji.matches(emoji)) else {
            return Ok(());
        };
        if !self.planned().insert(message) {
            return Ok(());
        }
        let (board, context) = (Arc::clone(&self), ctx.clone());
        let planned = crate::helpers::later::later(ctx, COLLECT, async move {
            // Removed first: a reaction from now on plans another update.
            board.planned().remove(&message);
            board.update(&context, guild, channel, message).await
        });
        if planned.is_err() {
            self.planned().remove(&message);
        }
        planned
    }

    fn planned(&self) -> std::sync::MutexGuard<'_, HashSet<MessageId>> {
        self.planned.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn update(
        &self,
        ctx: &EventCtx,
        guild: GuildId,
        channel: ChannelId,
        id: MessageId,
    ) -> Result {
        let settings = self.settings.guilds.get(ctx, guild).await?;
        let Some(board) = settings.channel.filter(|board| *board != channel) else {
            return Ok(());
        };
        if !may_show(ctx, guild, channel, board)? {
            tracing::debug!(%channel, "not everyone may see this channel; its stars are ignored");
            return Ok(());
        }
        let message = channel.message(ctx, id).await?;
        let reaction = message
            .reactions
            .iter()
            .flatten()
            .find(|reaction| self.settings.emoji.matches(&reaction.emoji));
        let stars = reaction.map_or(0, |reaction| reaction.count);
        let enough = stars >= i64::from(settings.threshold.unwrap_or(self.settings.threshold));
        let text = |emoji: &MessageReactionEmoji| {
            format!(
                "{} **{stars}** · {}",
                markup(emoji),
                message_link(Some(guild), channel, id)
            )
        };

        let store = ctx.state::<Store>()?;
        let key = format!("rda:starboard:{id}");
        let posted = store.kv().get(&key).await?;
        // The copy's channel is saved too: the board may have moved since.
        let copy = posted
            .as_ref()
            .and_then(|entry| serde_json::from_slice::<(ChannelId, MessageId)>(&entry.value).ok());
        match (copy, reaction) {
            (Some((place, copy)), Some(reaction)) if enough => {
                let edited = MessageRef::new(place, copy)
                    .edit(ctx, Reply::new().content(text(&reaction.emoji)))
                    .await;
                // A copy a moderator deleted stays deleted.
                ignore_unknown(edited.map(drop))
            }
            (Some((place, copy)), _) => {
                ignore_unknown(MessageRef::new(place, copy).delete(ctx).await)?;
                store.kv().delete(&key, Expect::Any).await?;
                Ok(())
            }
            (None, Some(reaction)) if enough => {
                // The empty entry claims the message, so that no other
                // process posts it too.
                match store
                    .kv()
                    .put(&key, Vec::new(), Some(CLAIM), Expect::Absent)
                    .await
                {
                    Ok(_) => {}
                    Err(error) if error.is_conflict() => return Ok(()),
                    Err(error) => return Err(error.into()),
                }
                let reply = Reply::new()
                    .content(text(&reaction.emoji))
                    .embed(copy_of(&message));
                match board.send(ctx, reply).await {
                    Ok(copy) => {
                        let value = rda_model::json::to_vec(&(board, copy.id))?;
                        store.kv().put(&key, value, None, Expect::Any).await?;
                        Ok(())
                    }
                    Err(error) => {
                        store.kv().delete(&key, Expect::Any).await?;
                        Err(error)
                    }
                }
            }
            _ => Ok(()),
        }
    }

    /// `/starboard`.
    async fn set(&self, ctx: &Ctx) -> Result {
        let channel: Option<TextChannel> = ctx.option("channel")?;
        let stars: Option<u32> = ctx.option("stars")?;
        let off: Option<bool> = ctx.option("off")?;
        let settings = self
            .settings
            .guilds
            .change(ctx, |settings| {
                if off == Some(true) {
                    settings.channel = None;
                    return;
                }
                if let Some(channel) = &channel {
                    settings.channel = Some(channel.id);
                }
                if stars.is_some() {
                    settings.threshold = stars;
                }
            })
            .await?;
        let stars = settings.threshold.unwrap_or(self.settings.threshold);
        ctx.reply(match settings.channel {
            Some(channel) => format!(
                "Messages with {stars} or more stars are shown in {}.",
                channel.mention()
            ),
            None => "The starboard is off; choose a `channel` to turn it on.".to_owned(),
        })
        .await?;
        Ok(())
    }
}

/// How long a message stays claimed when the process dies while posting it.
const CLAIM: Duration = Duration::from_secs(60);

/// Whether a message of `channel` may be shown in `board`: everyone must be
/// able to see the channel, and the board must be age-restricted if the
/// channel is.
fn may_show(ctx: &EventCtx, guild: GuildId, channel: ChannelId, board: ChannelId) -> Result<bool> {
    let cache = crate::interaction::ctx::cache_from(ctx.states())?;
    let Some(cached) = cache.guild(guild) else {
        return Ok(false);
    };
    // A member without roles that cannot exist, so that no overwrite or
    // ownership applies to them: they have what everyone has.
    let Some(nobody) = UserId::new(1) else {
        return Ok(false);
    };
    let place = match cached.thread(channel) {
        Some(thread) if thread.kind.value() == PRIVATE_THREAD => return Ok(false),
        Some(thread) => match thread.parent_id {
            Some(parent) => parent,
            None => return Ok(false),
        },
        None => channel,
    };
    let everyone = cache.permissions_in(
        guild,
        &MemberView::new(nobody, &[]),
        place,
        ctx.http().clock().wall(),
    );
    let structure = cached.structure();
    let restricted = |id: ChannelId| {
        structure
            .channel(id)
            .and_then(|channel| channel.visible())
            .is_some_and(|channel| channel.nsfw == Some(true))
    };
    Ok(everyone.contains(Permissions::VIEW_CHANNEL) == Some(true)
        && (!restricted(place) || restricted(board)))
}

// discord: developers/resources/channel.mdx, "Channel Types".
const PRIVATE_THREAD: i64 = 12;

/// The copy shown on the board.
fn copy_of(message: &Message) -> Embed {
    let mut embed = Embed::new()
        .author(&message.author)
        .color(Color::GOLD)
        .timestamp(message.timestamp);
    if !message.content.is_empty() {
        embed = embed.description(cut(&message.content, TEXT_CHARS));
    }
    let image = message.attachments.iter().find(|file| {
        // A spoiler stays hidden.
        file.content_type
            .as_deref()
            .is_some_and(|kind| kind.starts_with("image/"))
            && !file.filename.starts_with("SPOILER_")
    });
    if let Some(image) = image {
        embed = embed.image(image.url.clone());
    }
    embed
}

fn markup(emoji: &MessageReactionEmoji) -> String {
    let name = emoji.name.as_deref().unwrap_or("star");
    match emoji.id {
        Some(id) => custom_emoji(name, id, emoji.animated == Some(true)),
        None => name.to_owned(),
    }
}

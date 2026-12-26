//! [`ReactionRoles`]: members get a role by reacting to a message.

use std::sync::Arc;

use rda_model::guild::MemberData as _;
use rda_model::id::{GuildId, MessageId, RoleId, UserId};
use rda_model::message::{MessageReactionEmoji, ReactionEmoji};

use super::{App, Plugin};
use crate::error::{Error, Result};
use crate::event::{EventCtx, ReactionAdd, ReactionRemove};
use crate::ext::{Gate, GuildIdExt as _};

/// The audit log reason of the role changes unless
/// [`ReactionRoles::reason`] sets another.
const DEFAULT_REASON: &str = "Reaction role";

/// How the roles of one [`ReactionRoles`] message follow its reactions.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ReactionRoleMode {
    /// Reacting adds the emoji's role and removing the reaction takes it
    /// away again. The default.
    #[default]
    Toggle,
    /// Reacting adds the role; removing the reaction changes nothing, so
    /// the role stays until someone takes it away.
    AddOnly,
    /// A member holds at most one of the message's roles: reacting adds
    /// the emoji's role and removes the message's other roles the member
    /// has. Removing the reaction takes the role away, as with
    /// [`Toggle`](Self::Toggle). The member's other reactions stay on the
    /// message (removing them would need Manage Messages); they no
    /// longer stand for a role the member has.
    Unique,
}

/// One message's bindings.
#[derive(Clone, Debug)]
struct Group {
    message: MessageId,
    mode: ReactionRoleMode,
    bindings: Vec<(ReactionEmoji, RoleId)>,
}

impl Group {
    /// The role bound to `emoji`, if any.
    fn role_for(&self, emoji: &MessageReactionEmoji) -> Option<RoleId> {
        self.bindings
            .iter()
            .find(|(bound, _)| bound.matches(emoji))
            .map(|(_, role)| *role)
    }
}

/// A plugin that hands out roles for reactions: members react to a
/// message with an emoji and get the role bound to it.
///
/// Name a message with [`message`](Self::message), then bind emojis on it
/// to roles with [`bind`](Self::bind) and choose how its roles follow the
/// reactions with [`mode`](Self::mode) (by default, removing the reaction
/// removes the role). Several messages can follow each other in one
/// chain; add the plugin once with
/// [`ClientBuilder::plugin`](crate::client::ClientBuilder::plugin). A bot
/// has one `ReactionRoles`: a second is a build error, as two plugins
/// share its name.
///
/// ```
/// use rda::plugin::{ReactionRoleMode, ReactionRoles};
/// use rda::prelude::*;
///
/// let (rules, colors) = (MessageId::new(10).unwrap(), MessageId::new(11).unwrap());
/// let (games, news) = (RoleId::new(20).unwrap(), RoleId::new(21).unwrap());
/// let (red, blue) = (RoleId::new(30).unwrap(), RoleId::new(31).unwrap());
/// let client = Client::builder(Token::new("token").unwrap())
///     .plugin(
///         ReactionRoles::new()
///             .message(rules)
///             .bind("🎮", games)
///             .bind("📰", news)
///             // One color at a time.
///             .message(colors)
///             .mode(ReactionRoleMode::Unique)
///             .bind("🟥", red)
///             .bind("🟦", blue),
///     )
///     .build()
///     .expect("a valid setup");
/// # let _ = client;
/// ```
///
/// # How it works
///
/// The plugin listens to `MESSAGE_REACTION_ADD` and
/// `MESSAGE_REACTION_REMOVE`, which need the `GUILD_MESSAGE_REACTIONS`
/// intent; the plugin asks for it by itself (it is not privileged). The
/// events carry the message and emoji, so neither the message nor the
/// member has to be in the cache, and the bindings work in every guild
/// the message can be in. Reactions by bots, the bot itself included, are
/// ignored, so the bot can add the reactions members click.
///
/// Each role change is one request through
/// [`GuildIdExt::add_role`](crate::ext::GuildIdExt::add_role) or
/// [`remove_role`](crate::ext::GuildIdExt::remove_role), with the
/// [reason](Self::reason) in the audit log. The bot needs Manage Roles,
/// and every bound role must be below the bot's highest role. With the
/// permission preflight on, a change the cache knows to fail is not sent;
/// the failure, like one Discord reports, ends up in the bot's logs as an
/// event handler error.
///
/// # Restarts
///
/// The bindings live in the plugin, so they are the same after every
/// start; nothing needs to be stored. Reactions added or removed while
/// the bot is offline are not replayed by Discord and change no roles. Nor
/// does removing all reactions of the message at once, which Discord sends
/// as an event without users.
// discord: developers/events/gateway-events.mdx, "Message Reaction Add"
// (with `member` in guilds) and "Message Reaction Remove"; gateway.mdx,
// "List of Intents" (GUILD_MESSAGE_REACTIONS, 1 << 10).
#[derive(Clone, Debug, Default)]
#[must_use = "a plugin does nothing until it is added to a client"]
pub struct ReactionRoles {
    groups: Vec<Group>,
    reason: Option<String>,
    /// A setting given before any message, reported by `build`.
    misplaced: Option<&'static str>,
}

impl ReactionRoles {
    /// A plugin without bindings yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Starts the bindings of message `message`: the following
    /// [`bind`](Self::bind) and [`mode`](Self::mode) calls apply to it.
    pub fn message(mut self, message: MessageId) -> Self {
        self.groups.push(Group {
            message,
            mode: ReactionRoleMode::default(),
            bindings: Vec::new(),
        });
        self
    }

    /// Binds `emoji` on the current message to `role`: reacting with it
    /// gives the role. `emoji` is a Unicode emoji such as `"🎮"`, a custom
    /// emoji's [`EmojiId`](rda_model::id::EmojiId), or anything else that
    /// converts to a [`ReactionEmoji`] (`"name:id"` text is parsed). A
    /// custom emoji matches by ID, whatever its name.
    pub fn bind(mut self, emoji: impl Into<ReactionEmoji>, role: RoleId) -> Self {
        match self.groups.last_mut() {
            Some(group) => group.bindings.push((emoji.into(), role)),
            None => self.misplaced = Some("bind"),
        }
        self
    }

    /// How the current message's roles follow its reactions; by default
    /// [`Toggle`](ReactionRoleMode::Toggle).
    pub fn mode(mut self, mode: ReactionRoleMode) -> Self {
        match self.groups.last_mut() {
            Some(group) => group.mode = mode,
            None => self.misplaced = Some("mode"),
        }
        self
    }

    /// The reason shown in the guild's audit log for the role changes, up
    /// to 512 characters; by default "Reaction role".
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// Checks the bindings.
    fn check(&self) -> Result {
        if let Some(setting) = self.misplaced {
            return Err(Error::user(format!(
                "`ReactionRoles::{setting}` was called before any `message`; name the message \
                 first."
            )));
        }
        for (index, group) in self.groups.iter().enumerate() {
            if self.groups[..index]
                .iter()
                .any(|other| other.message == group.message)
            {
                return Err(Error::user(format!(
                    "Message {} is named twice in `ReactionRoles`; give all its bindings \
                     after one `message` call.",
                    group.message
                )));
            }
            if group.bindings.is_empty() {
                return Err(Error::user(format!(
                    "Message {} in `ReactionRoles` has no bindings; add them with `bind`.",
                    group.message
                )));
            }
            for (index, (emoji, _)) in group.bindings.iter().enumerate() {
                if group.bindings[..index]
                    .iter()
                    .any(|(other, _)| other == emoji)
                {
                    return Err(Error::user(format!(
                        "The emoji {emoji} is bound twice on message {}.",
                        group.message
                    )));
                }
            }
        }
        Ok(())
    }
}

/// The bindings shared by the plugin's event handlers.
#[derive(Debug)]
struct Table {
    groups: Vec<Group>,
    reason: String,
}

impl Table {
    fn group(&self, message: MessageId) -> Option<&Group> {
        self.groups.iter().find(|group| group.message == message)
    }
}

impl Plugin for ReactionRoles {
    fn build(self, app: &mut App<'_>) -> Result {
        self.check()?;
        let table = Arc::new(Table {
            groups: self.groups,
            reason: self.reason.unwrap_or_else(|| DEFAULT_REASON.to_owned()),
        });
        let added = Arc::clone(&table);
        app.on(move |reaction: ReactionAdd, ctx: EventCtx| {
            let table = Arc::clone(&added);
            async move { on_add(&table, &reaction, &ctx).await }
        });
        app.on(move |reaction: ReactionRemove, ctx: EventCtx| {
            let table = Arc::clone(&table);
            async move { on_remove(&table, &reaction, &ctx).await }
        });
        Ok(())
    }
}

/// Gives the role bound to an added reaction.
async fn on_add(table: &Table, reaction: &ReactionAdd, ctx: &EventCtx) -> Result {
    let (Some(guild), Some(group)) = (reaction.guild_id, table.group(reaction.message_id)) else {
        return Ok(());
    };
    let Some(role) = group.role_for(&reaction.emoji) else {
        return Ok(());
    };
    let member = reaction.member.as_ref();
    if member.is_some_and(|member| member.user.bot == Some(true)) {
        return Ok(());
    }
    let user = reaction.user_id;
    let has = |role: RoleId| member.is_some_and(|member| member.has_role(role));
    if group.mode == ReactionRoleMode::Unique {
        for (_, other) in &group.bindings {
            if *other != role && has(*other) {
                change(table, ctx, guild, user, *other, false).await?;
            }
        }
    }
    if !has(role) {
        change(table, ctx, guild, user, role, true).await?;
    }
    Ok(())
}

/// Takes away the role bound to a removed reaction, unless the message
/// only adds roles.
async fn on_remove(table: &Table, reaction: &ReactionRemove, ctx: &EventCtx) -> Result {
    let (Some(guild), Some(group)) = (reaction.guild_id, table.group(reaction.message_id)) else {
        return Ok(());
    };
    if group.mode == ReactionRoleMode::AddOnly {
        return Ok(());
    }
    let Some(role) = group.role_for(&reaction.emoji) else {
        return Ok(());
    };
    // The removal carries no member, so only the bot itself is known to
    // be a bot here; other bots hold no reaction roles to lose.
    if Gate::of(ctx).is_current_user(reaction.user_id) {
        return Ok(());
    }
    change(table, ctx, guild, reaction.user_id, role, false).await
}

/// Adds or removes one role, preflighted against the role hierarchy.
async fn change(
    table: &Table,
    ctx: &EventCtx,
    guild: GuildId,
    user: UserId,
    role: RoleId,
    add: bool,
) -> Result {
    let request = if add {
        guild.add_role(ctx, user, role)
    } else {
        guild.remove_role(ctx, user, role)
    };
    request.reason(table.reason.as_str()).await
}

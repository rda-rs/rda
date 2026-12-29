//! What changed for a member (roles, timeout, voice channel) or in a message.

use super::VoiceStateUpdate;
#[cfg(feature = "cache")]
use super::{GuildMemberUpdate, MessageUpdate};

/// Whether a timeout that ends at `until` is running at `now`. A time in
/// the past means no timeout.
#[cfg(feature = "cache")]
fn timed_out(until: Option<rda_model::timestamp::Timestamp>, now: rda_base::time::Wall) -> bool {
    until.is_some_and(|until| until.as_unix_millis() > now.as_unix_millis())
}

/// What changed, read by comparing the cached member ([`old`](Self::old))
/// with the new one. Each comparison reports no change when there is no
/// old member: the cache did not keep it (see the event's documentation)
/// or the event came through a wait or a stream.
#[cfg(feature = "cache")]
impl GuildMemberUpdate {
    /// The roles the member has now and did not have before, in the order
    /// of the new role list. Empty when there is no old member.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::cache::{CachePolicy, MemberPolicy};
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder
    ///     .cache(CachePolicy::default().members(MemberPolicy::all()))
    ///     .on(async |update: GuildMemberUpdate| {
    ///         for role in update.added_roles() {
    ///             println!("{} got {}", update.user.id, role.mention());
    ///         }
    ///         Ok(())
    ///     })
    /// # }
    /// ```
    pub fn added_roles(&self) -> Vec<rda_model::id::RoleId> {
        let Some(old) = &self.old else {
            return Vec::new();
        };
        self.new
            .roles
            .iter()
            .filter(|role| !old.roles.contains(role))
            .copied()
            .collect()
    }

    /// The roles the member had before and no longer has, in the order of
    /// the old role list. Empty when there is no old member.
    pub fn removed_roles(&self) -> Vec<rda_model::id::RoleId> {
        let Some(old) = &self.old else {
            return Vec::new();
        };
        old.roles
            .iter()
            .filter(|role| !self.new.roles.contains(role))
            .copied()
            .collect()
    }

    /// Whether the member's server nickname changed, including being set
    /// or removed. `false` when there is no old member.
    pub fn nick_changed(&self) -> bool {
        self.old
            .as_ref()
            .is_some_and(|old| old.nick.as_deref() != self.new.nick.as_deref())
    }

    /// Whether the user behind the member changed their username, global
    /// name or avatar (the one that is not specific to the server). `false`
    /// when there is no old member; `old.user()` has the earlier values.
    ///
    /// Discord sends such a change once for every server the user shares
    /// with the bot, but the cache keeps one user for all of them: only the
    /// first of these events says `true`. A log for each server looks up
    /// where the user is a member, as the example does.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use std::sync::Arc;
    ///
    /// use rda::cache::{CachePolicy, MemberPolicy};
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder
    ///     .cache(CachePolicy::default().members(MemberPolicy::all()))
    ///     .on(async |update: GuildMemberUpdate, cache: Arc<Cache>| {
    ///         if let Some(old) = update.old.as_ref().filter(|_| update.user_changed()) {
    ///             let (before, now) = (old.user(), &update.user);
    ///             for guild in cache.mutual_guilds(now.id) {
    ///                 println!("{guild}: {} is now {}", before.username, now.username);
    ///             }
    ///         }
    ///         Ok(())
    ///     })
    /// # }
    /// ```
    pub fn user_changed(&self) -> bool {
        self.old.as_ref().is_some_and(|old| {
            let (old, new) = (old.user(), &self.new.user);
            old.username != new.username
                || old.discriminator != new.discriminator
                || old.global_name != new.global_name
                || old.avatar != new.avatar
        })
    }

    /// When the member was timed out with this update: the end of the new
    /// timeout, if the member is timed out at `now` and was not before.
    /// `None` when there is no old member, and for a timeout that was only
    /// changed (extended or shortened).
    ///
    /// Pass the current time from the client's clock, usually `ctx.now()` (a
    /// [`Wall`](rda_base::time::Wall) time works too), so tests can control
    /// it.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder.on(async |update: GuildMemberUpdate, ctx: EventCtx| {
    ///     if let Some(until) = update.timeout_started(ctx.now()) {
    ///         println!("{} is timed out until {until}", update.user.id);
    ///     }
    ///     Ok(())
    /// })
    /// # }
    /// ```
    pub fn timeout_started(
        &self,
        now: impl Into<rda_base::time::Wall>,
    ) -> Option<rda_model::timestamp::Timestamp> {
        let now = now.into();
        let old = self.old.as_ref()?;
        let until = self.new.communication_disabled_until;
        (!timed_out(old.communication_disabled_until, now) && timed_out(until, now))
            .then_some(until)
            .flatten()
    }

    /// Whether this update ended the member's timeout: the member was
    /// timed out at `now` before and is not any more, as when a moderator
    /// removes it. `false` when there is no old member.
    ///
    /// Only the two states of this update are compared: a timeout that
    /// runs out by itself is not reported here, so check
    /// `communication_disabled_until` against the time to know whether a
    /// member is still timed out.
    pub fn timeout_ended(&self, now: impl Into<rda_base::time::Wall>) -> bool {
        let now = now.into();
        self.old.as_ref().is_some_and(|old| {
            timed_out(old.communication_disabled_until, now)
                && !timed_out(self.new.communication_disabled_until, now)
        })
    }

    /// Whether the member accepted the rules of the server with this update
    /// (Membership Screening): they were `pending` before and are not any
    /// more. The moment to greet them or to give them a role, as they could
    /// not write until now. `false` when there is no old member.
    ///
    /// The cache does not have to keep every member for it, only those who
    /// have not accepted yet, as in the example. Someone who joined before the
    /// bot started and accepts afterwards may be missed; a bot that must not
    /// miss anybody notes in its database whom it still has to greet.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::cache::{CachePolicy, MemberPolicy};
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// let waiting = MemberPolicy::filter(|member| member.pending);
    /// builder
    ///     .cache(CachePolicy::default().members(MemberPolicy::own().or(waiting)))
    ///     .on(async |update: GuildMemberUpdate| {
    ///         if update.rules_accepted() {
    ///             println!("{} may write now", update.user.username);
    ///         }
    ///         Ok(())
    ///     })
    /// # }
    /// ```
    pub fn rules_accepted(&self) -> bool {
        // discord: developers/resources/guild.mdx, "Guild Member Object":
        // guild events always have `pending`.
        let old = self.old.as_ref().is_some_and(|old| old.pending);
        old && self.new.pending == Some(false)
    }
}

#[cfg(feature = "cache")]
impl MessageUpdate {
    /// Whether the text of the message changed. `None` when there is no old
    /// message to compare with: the message cache is off or did not have it,
    /// or the event came through a wait or a stream.
    ///
    /// Discord sends this event also when it adds the preview of a link and
    /// when a message is pinned, so a log of edits has to tell. A word filter
    /// should check the message unless this says `Some(false)`.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::cache::{CachePolicy, Lru};
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder
    ///     .cache(CachePolicy::default().messages(Lru(1000)))
    ///     .on(async |update: MessageUpdate| {
    ///         if update.content_changed() == Some(true) {
    ///             println!("{} edited a message", update.author.username);
    ///         }
    ///         Ok(())
    ///     })
    /// # }
    /// ```
    pub fn content_changed(&self) -> Option<bool> {
        let old = self.old.as_ref()?;
        Some(*old.content != *self.new.content)
    }
}

/// Channel changes, read by comparing the cached voice state
/// ([`old`](Self::old)) with the new one.
///
/// Discord sends a voice state with no channel when the user leaves voice.
/// The cache keeps the voice states of users in a voice channel only, so
/// with the `voice_states` cache policy on, no
/// old value means the user was not in voice; without it (or for an event
/// that came through a wait or a stream) a user already in voice looks
/// like one who just joined, and the channel a user left is unknown.
impl VoiceStateUpdate {
    /// The voice channel the user was in before, if known.
    pub fn old_channel_id(&self) -> Option<rda_model::id::ChannelId> {
        self.old.as_ref()?.channel_id
    }

    /// The channel the user joined, when they are in a voice channel now
    /// and were in none before (or the old voice state is unknown).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rda::cache::CachePolicy;
    /// use rda::prelude::*;
    ///
    /// # fn build(builder: ClientBuilder) -> ClientBuilder {
    /// builder
    ///     .cache(CachePolicy::default().voice_states(true))
    ///     .on(async |voice: VoiceStateUpdate| {
    ///         if let Some(channel) = voice.joined() {
    ///             println!("{} joined {}", voice.user_id, channel.mention());
    ///         } else if let Some(channel) = voice.left() {
    ///             println!("{} left {}", voice.user_id, channel.mention());
    ///         } else if let Some(moved) = voice.moved() {
    ///             println!("{} moved to {}", voice.user_id, moved.to.mention());
    ///         }
    ///         Ok(())
    ///     })
    /// # }
    /// ```
    pub fn joined(&self) -> Option<rda_model::id::ChannelId> {
        match (self.old_channel_id(), self.new.channel_id) {
            (None, Some(channel)) => Some(channel),
            _ => None,
        }
    }

    /// The channel the user left, when they are in no voice channel now
    /// and the old voice state names one. `None` when the old voice state
    /// is unknown, even though the user did leave: check
    /// `channel_id.is_none()` for that.
    pub fn left(&self) -> Option<rda_model::id::ChannelId> {
        match (self.old_channel_id(), self.new.channel_id) {
            (Some(channel), None) => Some(channel),
            _ => None,
        }
    }

    /// The channels the user moved from and to, when both the old and the
    /// new voice state name a channel and they differ.
    pub fn moved(&self) -> Option<VoiceMove> {
        match (self.old_channel_id(), self.new.channel_id) {
            (Some(from), Some(to)) if from != to => Some(VoiceMove { from, to }),
            _ => None,
        }
    }
}

/// The voice channels a user moved between, from
/// [`VoiceStateUpdate::moved`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct VoiceMove {
    /// The channel the user was in before.
    pub from: rda_model::id::ChannelId,
    /// The channel the user is in now.
    pub to: rda_model::id::ChannelId,
}

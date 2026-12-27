//! Messages: one store for all channels, bounded by an estimate of the
//! bytes it holds, plus a ring of message IDs per channel.
//!
//! The store evicts with S3-FIFO when it is over its byte budget, from any
//! channel. A channel's ring only says which messages the channel had, in
//! order, and is capped by the per-channel limit; an ID whose message the
//! store evicted is a miss and is skipped. Rings start empty and grow as
//! messages arrive.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use rda_base::time::Wall;
use rda_model::component::MessageComponent;
use rda_model::gateway::MessageCreate;
use rda_model::id::{AttachmentId, ChannelId, GuildId, MessageId, RoleId, UserId};
use rda_model::message::{
    MessageEmbed, MessageReaction, MessageReactionEmoji, MessageReference, MessageSnapshot,
    MessageType, Poll,
};
use rda_model::timestamp::Timestamp;
use rda_model::user::User;

use crate::sweep::Evictions;
use crate::user::UserEntry;
use crate::{Cache, CacheResource, ConcurrentMap};

mod weight;

/// Which messages the cache keeps; see [`CachePolicy::messages`].
///
/// Messages are off by default. When on, the cache keeps the newest
/// messages of each channel, up to a per-channel limit, while all cached
/// messages together stay under a byte budget (an estimate of their
/// memory). When the budget is full, the messages read least recently and
/// least often leave first, whatever their channel.
///
/// [`CachePolicy::messages`]: crate::CachePolicy::messages
///
/// # Examples
///
/// ```
/// use rda_cache::{CachePolicy, Lru, MessagePolicy};
///
/// // The newest 200 messages per channel, pinned ones kept beyond that.
/// let policy = CachePolicy::default().messages(Lru(200).keep(|message| message.pinned));
/// # let _ = policy;
/// // The same limit with a 16 MiB budget for all channels.
/// let policy = CachePolicy::default()
///     .messages(MessagePolicy::lru(200).max_bytes(16 * 1024 * 1024));
/// # let _ = policy;
/// ```
#[derive(Clone)]
pub struct MessagePolicy {
    per_channel: usize,
    max_bytes: u64,
    max_age: Option<Duration>,
    only: Option<MessageFilter>,
    keep: Option<MessageFilter>,
}

/// The predicate of [`MessagePolicy::keep`] and [`MessagePolicy::only`].
type MessageFilter = Arc<dyn Fn(&CachedMessage) -> bool + Send + Sync>;

impl std::fmt::Debug for MessagePolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessagePolicy")
            .field("per_channel", &self.per_channel)
            .field("max_bytes", &self.max_bytes)
            .field("max_age", &self.max_age)
            .field("only", &self.only.is_some())
            .field("keep", &self.keep.is_some())
            .finish()
    }
}

impl MessagePolicy {
    /// The byte budget of all cached messages together unless
    /// [`max_bytes`](Self::max_bytes) sets another: 64 MiB, about 200,000
    /// short messages.
    pub const DEFAULT_MAX_BYTES: u64 = 64 * 1024 * 1024;

    /// Keeps the newest `per_channel` messages of each channel, within the
    /// default byte budget ([`DEFAULT_MAX_BYTES`](Self::DEFAULT_MAX_BYTES)).
    /// A `per_channel` of 0 counts as 1.
    pub fn lru(per_channel: usize) -> Self {
        Self {
            per_channel: per_channel.max(1),
            max_bytes: Self::DEFAULT_MAX_BYTES,
            max_age: None,
            only: None,
            keep: None,
        }
    }

    /// Keeps no message for longer than `age` after it was sent, not even one
    /// that [`keep`](Self::keep) exempts from the other limits. For a bot that
    /// tells its users how long it holds what they wrote.
    ///
    /// A sweeper removes them, so a message can stay a little longer: up to a
    /// tenth of `age`, and at most ten minutes. A
    /// [`CachePolicy::sweep`](crate::CachePolicy::sweep) for messages can make
    /// it run more often, not less: a longer interval, and
    /// [`Sweep::off`](crate::Sweep::off), do not apply with a maximum age.
    ///
    /// # Examples
    ///
    /// ```
    /// use rda_base::time::hours;
    /// use rda_cache::{CachePolicy, Lru};
    ///
    /// let policy = CachePolicy::default().messages(Lru(500).max_age(hours(24)));
    /// # let _ = policy;
    /// ```
    #[must_use]
    pub fn max_age(mut self, age: Duration) -> Self {
        self.max_age = Some(age);
        self
    }

    /// Keeps only the messages for which `only` returns `true`, for example
    /// those of servers that turned on a message log. All others never enter.
    ///
    /// `only` runs when a message is stored or changed, and again for every
    /// cached message when the cache is swept (every ten minutes): when a
    /// server turns its log off, its messages leave then. It runs on the
    /// processing task, never under a cache lock, so it must be cheap: look
    /// in a set of server IDs in memory, not in a database.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::collections::HashSet;
    /// use std::sync::{Arc, RwLock};
    /// use rda_cache::{CachePolicy, Lru};
    /// use rda_model::id::GuildId;
    ///
    /// // The bot changes this set when a server changes its settings.
    /// let logged: Arc<RwLock<HashSet<GuildId>>> = Arc::default();
    /// let ask = logged.clone();
    /// let policy = CachePolicy::default().messages(Lru(500).only(move |message| {
    ///     message.guild_id.is_some_and(|guild| ask.read().unwrap().contains(&guild))
    /// }));
    /// # let _ = policy;
    /// ```
    #[must_use]
    pub fn only(mut self, only: impl Fn(&CachedMessage) -> bool + Send + Sync + 'static) -> Self {
        self.only = Some(Arc::new(only));
        self
    }

    /// How often the message sweeper runs, given how often others do.
    pub(crate) fn sweep_interval(&self, default: Duration) -> Duration {
        self.max_age_interval()
            .map_or(default, |needed| default.min(needed))
    }

    /// How often the message sweeper must run to keep the promise of
    /// [`max_age`](Self::max_age), if there is one.
    pub(crate) fn max_age_interval(&self) -> Option<Duration> {
        let needed =
            |age: Duration| (age / 10).clamp(Duration::from_secs(1), Duration::from_secs(10 * 60));
        self.max_age.map(needed)
    }

    /// Exempts the messages `keep` returns `true` for from eviction, both
    /// from the per-channel limit and from the byte budget; they still
    /// count against the budget, and leave when deleted or older than
    /// [`max_age`](Self::max_age). A message [`only`](Self::only) refuses is
    /// not kept, whatever `keep` says.
    ///
    /// `keep` runs on the processing task each time a message is stored or
    /// changed (a reaction or vote changes it too), never under a cache
    /// lock; keep it cheap. Keeping many large messages can leave little
    /// of the budget for the others.
    #[must_use]
    pub fn keep(mut self, keep: impl Fn(&CachedMessage) -> bool + Send + Sync + 'static) -> Self {
        self.keep = Some(Arc::new(keep));
        self
    }

    /// Sets the byte budget of all cached messages together. The size of a
    /// message is an estimate of its memory: the struct, and the lists and
    /// texts of its content, embeds, components, attachments, poll and
    /// forwarded messages. The per-channel ID rings are not counted (8
    /// bytes per ID).
    #[must_use]
    pub fn max_bytes(mut self, bytes: u64) -> Self {
        self.max_bytes = bytes.max(1);
        self
    }

    /// How many messages of one channel are kept, besides those
    /// [`keep`](Self::keep) exempts.
    pub fn channel_capacity(&self) -> usize {
        self.per_channel
    }

    /// The byte budget of all cached messages together.
    pub fn byte_capacity(&self) -> u64 {
        self.max_bytes
    }
}

/// Shorthand for [`MessagePolicy::lru`]: `Lru(n)` keeps the newest `n`
/// messages of each channel. Pass it to
/// [`CachePolicy::messages`](crate::CachePolicy::messages) as is, or turn
/// it into a [`MessagePolicy`] with [`keep`](Self::keep) or
/// [`max_bytes`](Self::max_bytes).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Lru(pub usize);

impl Lru {
    /// [`MessagePolicy::keep`] on this limit.
    pub fn keep(
        self,
        keep: impl Fn(&CachedMessage) -> bool + Send + Sync + 'static,
    ) -> MessagePolicy {
        MessagePolicy::from(self).keep(keep)
    }

    /// [`MessagePolicy::max_age`] on this limit.
    pub fn max_age(self, age: Duration) -> MessagePolicy {
        MessagePolicy::from(self).max_age(age)
    }

    /// [`MessagePolicy::only`] on this limit.
    pub fn only(
        self,
        only: impl Fn(&CachedMessage) -> bool + Send + Sync + 'static,
    ) -> MessagePolicy {
        MessagePolicy::from(self).only(only)
    }

    /// [`MessagePolicy::max_bytes`] on this limit.
    pub fn max_bytes(self, bytes: u64) -> MessagePolicy {
        MessagePolicy::from(self).max_bytes(bytes)
    }
}

impl From<Lru> for MessagePolicy {
    fn from(lru: Lru) -> Self {
        Self::lru(lru.0)
    }
}

/// A cached message: the fields most code reads, with the rarer parts
/// (embeds, attachments, components, poll, reference, forwarded snapshots)
/// stored apart and read through methods.
///
/// The cache keeps messages only with
/// [`CachePolicy::messages`](crate::CachePolicy::messages) set. A message
/// is replaced, never changed in place: an `Arc<CachedMessage>` you hold
/// keeps showing the message as it was when you read it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CachedMessage {
    /// The message's ID.
    pub id: MessageId,
    /// The channel (or thread) the message is in.
    pub channel_id: ChannelId,
    /// The message's guild; `None` in a DM.
    pub guild_id: Option<GuildId>,
    /// The message's text. Empty without the privileged `MESSAGE_CONTENT`
    /// intent, except in DMs, messages that mention the bot and the bot's
    /// own messages.
    pub content: Box<str>,
    /// When the message was sent.
    pub timestamp: Timestamp,
    /// When the message was last edited.
    pub edited_timestamp: Option<Timestamp>,
    /// The message's flags.
    pub flags: rda_model::message::MessageFlags,
    /// The message's type.
    pub kind: MessageType,
    /// Whether the message is pinned.
    pub pinned: bool,
    /// The reactions on the message, kept current by the reaction events.
    pub reactions: Box<[CachedReaction]>,
    author: Arc<UserEntry>,
    author_roles: Box<[RoleId]>,
    cold: Option<Arc<MessageCold>>,
    /// Whether the author is this message's own copy, not the shared user.
    owns_author: bool,
    /// The estimated size in bytes, for the store's budget.
    weight: u32,
    /// Whether the policy's `keep` exempts the message from eviction.
    kept: bool,
}

/// The parts of a message that are rarely there, allocated only when one
/// is.
#[derive(Clone, Debug, Default)]
struct MessageCold {
    embeds: Box<[MessageEmbed]>,
    attachments: Box<[CachedAttachment]>,
    components: Box<[MessageComponent]>,
    poll: Option<CachedPoll>,
    reference: Option<MessageReference>,
    snapshots: Box<[MessageSnapshot]>,
}

/// A file attached to a cached message. The cache keeps no URL: Discord
/// signs attachment URLs and they expire, so fetch the message when you
/// need a link.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CachedAttachment {
    /// The attachment's ID.
    pub id: AttachmentId,
    /// The file's name.
    pub filename: Box<str>,
    /// The file's size in bytes.
    pub size: u64,
    /// The file's media type, if Discord knows it.
    pub content_type: Option<Box<str>>,
}

/// One emoji's reactions on a cached message.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct CachedReaction {
    /// The emoji: a custom emoji has an ID, a Unicode emoji only a name.
    pub emoji: MessageReactionEmoji,
    /// How many users reacted with it, normal and super reactions together.
    pub count: u64,
    /// How many normal reactions.
    pub normal_count: u64,
    /// How many super reactions (burst reactions).
    pub burst_count: u64,
    /// Whether the bot reacted with it.
    pub me: bool,
    /// Whether the bot super-reacted with it.
    pub me_burst: bool,
}

/// The poll of a cached message, with vote counts kept current by the vote
/// events.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct CachedPoll {
    /// The poll as Discord last sent it. Its `results` are from that
    /// moment, and `None` when Discord left them out; read
    /// [`answer_counts`](Self::answer_counts) for the counts since.
    pub poll: Poll,
    /// The votes per answer. An answer without an entry has no votes.
    ///
    /// When a message arrives with a poll whose `results` are missing, the
    /// counts cached for the poll before are kept; with nothing cached
    /// before, the list starts empty and only the vote events fill it.
    pub answer_counts: Vec<PollAnswerCount>,
    /// Whether Discord has counted the votes precisely; while a poll runs,
    /// its counts may be a little off.
    pub is_finalized: bool,
}

/// The votes for one answer of a [`CachedPoll`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PollAnswerCount {
    /// The answer's ID.
    pub answer_id: u32,
    /// How many users voted for it.
    pub count: u64,
    /// Whether the bot voted for it.
    pub me_voted: bool,
}

impl CachedMessage {
    /// The message's author as of when the message was cached, or, if the
    /// author is a cached user, as the cache last saw it then.
    pub fn author(&self) -> Arc<User> {
        self.author.user()
    }

    /// The author's user ID.
    pub fn author_id(&self) -> UserId {
        self.author.user().id
    }

    /// The roles the author had when the message was sent or, if it was
    /// changed since, at the last change. Empty in a DM, for a webhook's
    /// message and for a member without roles.
    pub fn author_roles(&self) -> &[RoleId] {
        &self.author_roles
    }

    /// The reactions with `emoji` on the message, if it has any. Custom
    /// emojis are matched by ID, so a renamed emoji still matches; Unicode
    /// emojis by their text.
    pub fn reaction(&self, emoji: &MessageReactionEmoji) -> Option<&CachedReaction> {
        self.reactions
            .iter()
            .find(|reaction| same_emoji(&reaction.emoji, emoji))
    }

    /// The message's embeds.
    pub fn embeds(&self) -> &[MessageEmbed] {
        self.cold.as_ref().map_or(&[], |cold| &cold.embeds)
    }

    /// The message's attached files.
    pub fn attachments(&self) -> &[CachedAttachment] {
        self.cold.as_ref().map_or(&[], |cold| &cold.attachments)
    }

    /// The message's components (buttons, menus, layout).
    pub fn components(&self) -> &[MessageComponent] {
        self.cold.as_ref().map_or(&[], |cold| &cold.components)
    }

    /// The message's poll, if it has one.
    pub fn poll(&self) -> Option<&CachedPoll> {
        self.cold.as_ref()?.poll.as_ref()
    }

    /// What the message replies to, forwards or was crossposted from.
    pub fn reference(&self) -> Option<&MessageReference> {
        self.cold.as_ref()?.reference.as_ref()
    }

    /// The messages a forward carries.
    pub fn message_snapshots(&self) -> &[MessageSnapshot] {
        self.cold.as_ref().map_or(&[], |cold| &cold.snapshots)
    }

    /// The message from a `MESSAGE_CREATE` or `MESSAGE_UPDATE`, keeping
    /// the reactions and poll of `old` when the event leaves them out.
    fn new(message: &MessageCreate, author: Option<Arc<UserEntry>>, old: Option<&Self>) -> Self {
        let owns_author = author.is_none();
        let reactions = match (&message.reactions, old) {
            (Some(reactions), _) => reactions.iter().map(CachedReaction::new).collect(),
            (None, Some(old)) => old.reactions.clone(),
            (None, None) => Box::default(),
        };
        let poll = match (&message.poll, old) {
            (Some(poll), old) => Some(CachedPoll::new(poll, old.and_then(Self::poll))),
            (None, Some(old)) => old.poll().cloned(),
            (None, None) => None,
        };
        let author_roles = match (&message.member, old) {
            (Some(member), _) => member.roles.clone().into_boxed_slice(),
            (None, Some(old)) => old.author_roles.clone(),
            (None, None) => Box::default(),
        };
        let cold = MessageCold {
            embeds: message.embeds.clone().into_boxed_slice(),
            attachments: message
                .attachments
                .iter()
                .map(|attachment| CachedAttachment {
                    id: attachment.id,
                    filename: attachment.filename.as_str().into(),
                    size: u64::try_from(attachment.size).unwrap_or(0),
                    content_type: attachment.content_type.as_deref().map(Box::from),
                })
                .collect(),
            components: message.components.clone().into_boxed_slice(),
            poll,
            reference: message.message_reference.clone(),
            snapshots: message.message_snapshots.clone().unwrap_or_default().into(),
        };
        let has_cold = !cold.embeds.is_empty()
            || !cold.attachments.is_empty()
            || !cold.components.is_empty()
            || cold.poll.is_some()
            || cold.reference.is_some()
            || !cold.snapshots.is_empty();
        Self {
            id: message.id,
            channel_id: message.channel_id,
            guild_id: message.guild_id,
            content: message.content.as_str().into(),
            timestamp: message.timestamp,
            edited_timestamp: message.edited_timestamp,
            flags: message.flags,
            kind: message.kind,
            pinned: message.pinned,
            reactions,
            author: author.unwrap_or_else(|| UserEntry::detached(&message.author)),
            author_roles,
            cold: has_cold.then(|| Arc::new(cold)),
            owns_author,
            // Both set when the message is stored.
            weight: 0,
            kept: false,
        }
    }

    /// An estimate of the memory the message takes, in bytes.
    fn estimate_weight(&self) -> u32 {
        // The `Arc` header plus the store's entry and its share of the
        // ring.
        const OVERHEAD: usize = 16 + 48;
        let mut bytes = size_of::<Self>()
            + OVERHEAD
            + self.content.len()
            + size_of_val(&*self.author_roles)
            + self.reactions.len() * size_of::<CachedReaction>();
        if self.owns_author {
            bytes += size_of::<User>() + size_of::<UserEntry>() + 16;
        }
        if let Some(cold) = &self.cold {
            bytes += size_of::<MessageCold>()
                + 16
                + weight::embeds(&cold.embeds)
                + weight::components(&cold.components)
                + weight::snapshots(&cold.snapshots)
                + cold
                    .attachments
                    .iter()
                    .map(|attachment| {
                        size_of::<CachedAttachment>()
                            + attachment.filename.len()
                            + attachment.content_type.as_deref().map_or(0, str::len)
                    })
                    .sum::<usize>();
            if let Some(poll) = &cold.poll {
                bytes += weight::poll(&poll.poll) + size_of_val(&*poll.answer_counts);
            }
        }
        u32::try_from(bytes).unwrap_or(u32::MAX)
    }
}

impl CachedReaction {
    fn new(reaction: &MessageReaction) -> Self {
        let count = |value: i64| u64::try_from(value).unwrap_or(0);
        Self {
            emoji: reaction.emoji.clone(),
            count: count(reaction.count),
            normal_count: count(reaction.count_details.normal),
            burst_count: count(reaction.count_details.burst),
            me: reaction.me,
            me_burst: reaction.me_burst,
        }
    }
}

impl CachedPoll {
    /// The poll as Discord sent it. Without `results`, which means Discord
    /// did not fetch them rather than that nobody voted, the counts of
    /// `old`, the poll as cached before, are kept.
    fn new(poll: &Poll, old: Option<&Self>) -> Self {
        // discord: developers/resources/poll.mdx, "Poll Results Object":
        // missing results are unknown results; earlier ones stay usable.
        let Some(results) = &poll.results else {
            return Self {
                answer_counts: old.map(|old| old.answer_counts.clone()).unwrap_or_default(),
                is_finalized: old.is_some_and(|old| old.is_finalized),
                poll: poll.clone(),
            };
        };
        Self {
            answer_counts: results
                .answer_counts
                .iter()
                .map(|entry| PollAnswerCount {
                    answer_id: entry.id,
                    count: u64::try_from(entry.count).unwrap_or(0),
                    me_voted: entry.me_voted,
                })
                .collect(),
            is_finalized: results.is_finalized,
            poll: poll.clone(),
        }
    }
}

/// The store's weight of a message: its estimated size.
#[derive(Copy, Clone, Debug)]
struct ByWeight;

impl quick_cache::Weighter<MessageId, Arc<CachedMessage>> for ByWeight {
    fn weight(&self, _: &MessageId, message: &Arc<CachedMessage>) -> u64 {
        u64::from(message.weight)
    }
}

/// Pins the messages the policy's `keep` exempts, and counts the messages
/// the byte budget evicts.
#[derive(Clone, Debug)]
struct KeepExempt(Evictions);

impl quick_cache::Lifecycle<MessageId, Arc<CachedMessage>> for KeepExempt {
    type RequestState = ();

    fn is_pinned(&self, _: &MessageId, message: &Arc<CachedMessage>) -> bool {
        message.kept
    }

    // Also called for a message too large to be stored at all, which is
    // pushed out by the budget as well.
    fn on_evict(&self, _: &mut (), _: MessageId, _: Arc<CachedMessage>) {
        self.0.add(CacheResource::Messages, 1);
    }
}

type Store = quick_cache::sync::Cache<
    MessageId,
    Arc<CachedMessage>,
    ByWeight,
    hashbrown::DefaultHashBuilder,
    KeepExempt,
>;

/// The message IDs of one channel, each list oldest first: those the
/// per-channel limit applies to, and those `keep` exempts from it.
#[derive(Debug, Default)]
struct Ring {
    /// The channel's guild, so a guild's rings can be found when it goes.
    guild_id: Option<GuildId>,
    ids: VecDeque<MessageId>,
    kept: Vec<MessageId>,
    /// Removed from the ring map: a writer holding it must look again.
    dead: bool,
}

impl Ring {
    /// Records `id` in the list its `kept` flag selects, and out of the
    /// other (a message moves when an update changes whether it is kept).
    fn insert(&mut self, id: MessageId, kept: bool) {
        // Usually the end; earlier when events arrive out of order.
        if kept {
            remove_sorted(&mut self.ids, id);
            if let Err(index) = self.kept.binary_search(&id) {
                self.kept.insert(index, id);
            }
        } else {
            if let Ok(index) = self.kept.binary_search(&id) {
                self.kept.remove(index);
            }
            if let Err(index) = self.ids.binary_search(&id) {
                self.ids.insert(index, id);
            }
        }
    }

    fn remove(&mut self, id: MessageId) {
        remove_sorted(&mut self.ids, id);
        if let Ok(index) = self.kept.binary_search(&id) {
            self.kept.remove(index);
        }
    }

    /// The IDs of both lists, newest first.
    fn newest_first(&self) -> impl Iterator<Item = MessageId> + '_ {
        let mut ids = self.ids.iter().rev().copied().peekable();
        let mut kept = self.kept.iter().rev().copied().peekable();
        std::iter::from_fn(move || match (ids.peek(), kept.peek()) {
            (Some(id), Some(kept_id)) if kept_id > id => kept.next(),
            (Some(_), _) => ids.next(),
            (None, _) => kept.next(),
        })
    }
}

fn remove_sorted(ids: &mut VecDeque<MessageId>, id: MessageId) {
    if let Ok(index) = ids.binary_search(&id) {
        ids.remove(index);
    }
}

/// The message cache: the store and the rings.
pub(crate) struct Messages {
    store: Store,
    rings: ConcurrentMap<ChannelId, Arc<Mutex<Ring>>>,
    policy: MessagePolicy,
    /// Counts the messages the per-channel limit and the byte budget push
    /// out.
    evictions: Evictions,
}

impl Messages {
    /// A message cache that counts what its limits push out in
    /// `evictions`.
    pub(crate) fn new(policy: MessagePolicy, evictions: Evictions) -> Self {
        // An average message is about 320 bytes; the estimate only sizes
        // the store's tables.
        let items = usize::try_from(policy.max_bytes / 320).unwrap_or(usize::MAX);
        let options = quick_cache::OptionsBuilder::new()
            .estimated_items_capacity(items.max(1))
            .weight_capacity(policy.max_bytes)
            // Fixed, so the store never asks the platform for its thread
            // count (which some targets cannot answer).
            .shards(16)
            .build()
            .expect("the weight capacity is set");
        Self {
            store: Store::with_options(
                options,
                ByWeight,
                Default::default(),
                KeepExempt(evictions.clone()),
            ),
            rings: ConcurrentMap::default(),
            policy,
            evictions,
        }
    }

    /// Stores `message` if the policy wants it and records it in its channel's
    /// ring, dropping the
    /// channel's oldest messages over the per-channel limit.
    fn put(&self, mut message: CachedMessage) {
        if self
            .policy
            .only
            .as_ref()
            .is_some_and(|only| !only(&message))
        {
            // It may have passed before it was changed.
            self.remove(message.channel_id, &[message.id]);
            return;
        }
        message.weight = message.estimate_weight();
        message.kept = self.policy.keep.as_ref().is_some_and(|keep| keep(&message));
        let (id, channel, guild, kept) = (
            message.id,
            message.channel_id,
            message.guild_id,
            message.kept,
        );
        self.store.insert(id, Arc::new(message));
        let rings = self.rings.pin();
        loop {
            let ring = Arc::clone(rings.get_or_insert_with(channel, || {
                Arc::new(Mutex::new(Ring {
                    guild_id: guild,
                    ..Ring::default()
                }))
            }));
            let mut locked = ring.lock();
            if locked.dead {
                // The sweeper is removing this ring: help, then retry.
                drop(locked);
                let _ = rings.remove_if(&channel, |_, current| Arc::ptr_eq(current, &ring));
                continue;
            }
            locked.insert(id, kept);
            while locked.ids.len() > self.policy.per_channel {
                // An ID whose message the byte budget already evicted was
                // counted then.
                if let Some(oldest) = locked.ids.pop_front()
                    && self.store.remove(&oldest).is_some()
                {
                    self.evictions.add(CacheResource::Messages, 1);
                }
            }
            return;
        }
    }

    /// Replaces message `id` with what `change` makes of a copy, unless
    /// it is not cached or `change` returns `false` (nothing changed).
    fn modify(&self, id: MessageId, change: impl FnOnce(&mut CachedMessage) -> bool) {
        // Peeked, not read: an event is not a use.
        let Some(old) = self.store.peek(&id) else {
            return;
        };
        let mut message = CachedMessage::clone(&old);
        if change(&mut message) {
            // `keep` may look at what changed, so the message is stored
            // anew rather than replaced in place.
            self.put(message);
        }
    }

    /// Removes the messages of channel `channel` and its ring.
    fn forget_channel(&self, channel: ChannelId) {
        let Some(ring) = self.rings.pin().remove(&channel).cloned() else {
            return;
        };
        let mut ring = ring.lock();
        ring.dead = true;
        for id in ring.ids.iter().chain(&ring.kept) {
            self.store.remove(id);
        }
    }

    /// Removes the messages of every channel of guild `guild`.
    fn forget_guild(&self, guild: GuildId) {
        let channels: Vec<ChannelId> = self
            .rings
            .pin()
            .iter()
            .filter(|(_, ring)| ring.lock().guild_id == Some(guild))
            .map(|(channel, _)| *channel)
            .collect();
        for channel in channels {
            self.forget_channel(channel);
        }
    }

    /// Removes the messages that are too old at `now` or that the policy's
    /// `only` does not want any more; returns how many.
    fn expire(&self, now: Wall) -> usize {
        let MessagePolicy { max_age, only, .. } = &self.policy;
        if max_age.is_none() && only.is_none() {
            return 0;
        }
        let expired = |message: &CachedMessage| {
            max_age.is_some_and(|age| message.timestamp.to_wall().saturating_add(age) <= now)
                || only.as_ref().is_some_and(|only| !only(message))
        };
        let rings: Vec<(ChannelId, Arc<Mutex<Ring>>)> = self
            .rings
            .pin()
            .iter()
            .map(|(channel, ring)| (*channel, Arc::clone(ring)))
            .collect();
        let mut removed = 0;
        for (channel, ring) in rings {
            // Copied, so that `only` runs without the lock.
            let ids: Vec<MessageId> = ring.lock().newest_first().collect();
            let expired: Vec<MessageId> = ids
                .into_iter()
                .filter(|id| self.store.peek(id).is_some_and(|message| expired(&message)))
                .collect();
            if !expired.is_empty() {
                self.remove(channel, &expired);
                removed += expired.len();
            }
        }
        self.evictions.add(CacheResource::Messages, removed);
        removed
    }

    /// Removes expired messages, the IDs of evicted messages from the rings
    /// and rings left empty; returns how many messages and IDs.
    fn sweep(&self, now: Wall) -> usize {
        let expired = self.expire(now);
        let rings = self.rings.pin();
        let all: Vec<(ChannelId, Arc<Mutex<Ring>>)> = rings
            .iter()
            .map(|(channel, ring)| (*channel, Arc::clone(ring)))
            .collect();
        let mut dropped = 0;
        for (channel, ring) in all {
            let mut locked = ring.lock();
            if locked.dead {
                continue;
            }
            let before = locked.ids.len() + locked.kept.len();
            locked.ids.retain(|id| self.store.contains_key(id));
            locked.kept.retain(|id| self.store.contains_key(id));
            let after = locked.ids.len() + locked.kept.len();
            dropped += before - after;
            if after == 0 {
                // A writer that already holds this ring sees `dead` and
                // starts a new one.
                locked.dead = true;
                drop(locked);
                let _ = rings.remove_if(&channel, |_, current| Arc::ptr_eq(current, &ring));
            } else if locked.ids.capacity() > 4 * locked.ids.len() {
                locked.ids.shrink_to_fit();
            }
        }
        expired + dropped
    }

    /// Removes messages `ids` of channel `channel`.
    fn remove(&self, channel: ChannelId, ids: &[MessageId]) {
        for id in ids {
            self.store.remove(id);
        }
        if let Some(ring) = self.rings.pin().get(&channel) {
            let mut ring = ring.lock();
            for &id in ids {
                ring.remove(id);
            }
        }
    }
}

impl Cache {
    /// Message `id`, if cached. Reading a message counts as a use: the
    /// store evicts the least used messages first.
    ///
    /// Messages are cached only with
    /// [`CachePolicy::messages`](crate::CachePolicy::messages) set, from
    /// `MESSAGE_CREATE` and `MESSAGE_UPDATE`; they leave when deleted, when
    /// their channel, thread or guild goes, when newer messages push them
    /// over their channel's limit, when they are older than the policy's
    /// [`max_age`](crate::MessagePolicy::max_age), or when the byte budget
    /// evicts them. A message the policy's
    /// [`only`](crate::MessagePolicy::only) refuses never enters.
    /// Messages sent before the bot connected are not cached until an
    /// update about them arrives.
    pub fn message(&self, id: MessageId) -> Option<Arc<CachedMessage>> {
        self.messages.as_ref()?.store.get(&id)
    }

    /// The newest `limit` cached messages of channel or thread `channel`,
    /// newest first (the order Discord lists them in).
    ///
    /// Fewer when the cache has fewer: it holds at most the channel's limit
    /// of the [`MessagePolicy`] (plus messages it exempts), and the byte
    /// budget may have evicted some of those. See
    /// [`message`](Self::message) for what is cached.
    pub fn channel_messages(&self, channel: ChannelId, limit: usize) -> Vec<Arc<CachedMessage>> {
        let Some(messages) = &self.messages else {
            return Vec::new();
        };
        let Some(ring) = messages.rings.pin().get(&channel).cloned() else {
            return Vec::new();
        };
        let ring = ring.lock();
        ring.newest_first()
            .filter_map(|id| messages.store.get(&id))
            .take(limit)
            .collect()
    }

    /// How many messages the cache holds.
    pub fn message_count(&self) -> usize {
        self.messages
            .as_ref()
            .map_or(0, |messages| messages.store.len())
    }

    /// Stores the message of a `MESSAGE_CREATE` or `MESSAGE_UPDATE`.
    /// Discord sends the full message in both; an update without reactions
    /// or poll keeps the cached ones.
    // discord: developers/events/gateway-events.mdx, "Message Update"
    pub(crate) fn message_upsert(&self, message: &MessageCreate) {
        let Some(messages) = &self.messages else {
            return;
        };
        let old = messages.store.peek(&message.id);
        // Shares the cached user when there is one, without holding a
        // membership reference: the message keeps that version alive.
        let author = self.users.pin().get(&message.author.id).cloned();
        messages.put(CachedMessage::new(message, author, old.as_deref()));
    }

    /// Removes messages `ids` of channel `channel` after a delete event.
    pub(crate) fn message_remove(&self, channel: ChannelId, ids: &[MessageId]) {
        if let Some(messages) = &self.messages {
            messages.remove(channel, ids);
        }
    }

    /// A reaction by `user` with `emoji` was added (`added`) or removed.
    pub(crate) fn message_reaction(
        &self,
        id: MessageId,
        emoji: &MessageReactionEmoji,
        user: UserId,
        burst: bool,
        added: bool,
    ) {
        let Some(messages) = &self.messages else {
            return;
        };
        let me = self.current_user_id() == Some(user);
        messages.modify(id, |message| {
            let mut reactions = message.reactions.to_vec();
            let changed = if added {
                add_reaction(&mut reactions, emoji, burst, me)
            } else {
                remove_reaction(&mut reactions, emoji, burst, me)
            };
            message.reactions = reactions.into();
            changed
        });
    }

    /// Every reaction (`emoji` `None`), or every reaction with `emoji`,
    /// was removed from message `id`.
    pub(crate) fn message_reactions_cleared(
        &self,
        id: MessageId,
        emoji: Option<&MessageReactionEmoji>,
    ) {
        let Some(messages) = &self.messages else {
            return;
        };
        messages.modify(id, |message| {
            let before = message.reactions.len();
            message.reactions = message
                .reactions
                .iter()
                .filter(|reaction| emoji.is_some_and(|emoji| !same_emoji(&reaction.emoji, emoji)))
                .cloned()
                .collect();
            message.reactions.len() != before
        });
    }

    /// `user` voted for answer `answer` of the poll of message `id`
    /// (`added`) or took the vote back.
    pub(crate) fn message_poll_vote(&self, id: MessageId, answer: u32, user: UserId, added: bool) {
        let Some(messages) = &self.messages else {
            return;
        };
        let me = self.current_user_id() == Some(user);
        messages.modify(id, |message| {
            if message.poll().is_none() {
                return false;
            }
            let Some(poll) = message
                .cold
                .as_mut()
                .and_then(|cold| Arc::make_mut(cold).poll.as_mut())
            else {
                return false;
            };
            let counts = &mut poll.answer_counts;
            let index = counts.iter().position(|count| count.answer_id == answer);
            if added {
                let index = index.unwrap_or_else(|| {
                    counts.push(PollAnswerCount {
                        answer_id: answer,
                        count: 0,
                        me_voted: false,
                    });
                    counts.len() - 1
                });
                let count = &mut counts[index];
                if me && count.me_voted {
                    // Already counted: the event came twice.
                    return false;
                }
                count.count += 1;
                count.me_voted |= me;
            } else {
                let Some(index) = index else {
                    return false;
                };
                let count = &mut counts[index];
                count.count = count.count.saturating_sub(1);
                count.me_voted &= !me;
                // discord: developers/resources/poll.mdx, "Poll Results
                // Object": an answer without votes has no entry.
                if count.count == 0 {
                    counts.remove(index);
                }
            }
            true
        });
    }

    /// Removes the messages of channel or thread `channel`, which was
    /// deleted or hidden from the bot.
    pub(crate) fn forget_channel_messages(&self, channel: ChannelId) {
        if let Some(messages) = &self.messages {
            messages.forget_channel(channel);
        }
    }

    /// Removes the messages of guild `guild`, which the bot left.
    pub(crate) fn forget_guild_messages(&self, guild: GuildId) {
        if let Some(messages) = &self.messages {
            messages.forget_guild(guild);
        }
    }

    /// Runs [`Sweeper::Messages`](crate::Sweeper::Messages).
    pub(crate) fn sweep_messages(&self, now: Wall) -> usize {
        self.messages
            .as_ref()
            .map_or(0, |messages| messages.sweep(now))
    }

    /// The message count, their estimated bytes and the number of rings.
    pub(crate) fn message_stats(&self) -> (usize, u64, usize) {
        self.messages.as_ref().map_or((0, 0, 0), |messages| {
            (
                messages.store.len(),
                messages.store.weight(),
                messages.rings.len(),
            )
        })
    }

    /// The cached message an update or delete of message `id` replaces,
    /// without counting as a use.
    pub(crate) fn old_message(&self, id: MessageId) -> Option<Arc<CachedMessage>> {
        self.messages.as_ref()?.store.peek(&id)
    }
}

/// Whether two reaction emojis are the same: custom emojis by ID, Unicode
/// emojis by their text.
fn same_emoji(a: &MessageReactionEmoji, b: &MessageReactionEmoji) -> bool {
    match (a.id, b.id) {
        (Some(a), Some(b)) => a == b,
        (None, None) => a.name == b.name,
        _ => false,
    }
}

/// Counts a reaction; `false` if the bot's own reaction was counted
/// already (a repeated event).
fn add_reaction(
    reactions: &mut Vec<CachedReaction>,
    emoji: &MessageReactionEmoji,
    burst: bool,
    me: bool,
) -> bool {
    let index = match reactions
        .iter()
        .position(|reaction| same_emoji(&reaction.emoji, emoji))
    {
        Some(index) => index,
        None => {
            reactions.push(CachedReaction {
                emoji: emoji.clone(),
                count: 0,
                normal_count: 0,
                burst_count: 0,
                me: false,
                me_burst: false,
            });
            reactions.len() - 1
        }
    };
    let reaction = &mut reactions[index];
    let (kind_count, mine) = if burst {
        (&mut reaction.burst_count, &mut reaction.me_burst)
    } else {
        (&mut reaction.normal_count, &mut reaction.me)
    };
    if me && *mine {
        return false;
    }
    *kind_count += 1;
    *mine |= me;
    reaction.count += 1;
    true
}

/// Uncounts a reaction, dropping the emoji when none is left.
fn remove_reaction(
    reactions: &mut Vec<CachedReaction>,
    emoji: &MessageReactionEmoji,
    burst: bool,
    me: bool,
) -> bool {
    let Some(index) = reactions
        .iter()
        .position(|reaction| same_emoji(&reaction.emoji, emoji))
    else {
        return false;
    };
    let reaction = &mut reactions[index];
    let (kind_count, mine) = if burst {
        (&mut reaction.burst_count, &mut reaction.me_burst)
    } else {
        (&mut reaction.normal_count, &mut reaction.me)
    };
    *kind_count = kind_count.saturating_sub(1);
    *mine &= !me;
    reaction.count = reaction.count.saturating_sub(1);
    if reaction.count == 0 {
        reactions.remove(index);
    }
    true
}

#[cfg(test)]
mod tests;

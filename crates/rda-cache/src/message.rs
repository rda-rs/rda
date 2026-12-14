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

use parking_lot::Mutex;
use rda_model::component::MessageComponent;
use rda_model::gateway::MessageCreate;
use rda_model::id::{AttachmentId, ChannelId, GuildId, MessageId, UserId};
use rda_model::message::{
    MessageEmbed, MessageReaction, MessageReactionEmoji, MessageReference, MessageSnapshot,
    MessageType, Poll,
};
use rda_model::timestamp::Timestamp;
use rda_model::user::User;

use crate::Cache;
use crate::user::UserEntry;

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
    keep: Option<KeepFilter>,
}

/// The predicate of [`MessagePolicy::keep`].
type KeepFilter = Arc<dyn Fn(&CachedMessage) -> bool + Send + Sync>;

impl std::fmt::Debug for MessagePolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MessagePolicy")
            .field("per_channel", &self.per_channel)
            .field("max_bytes", &self.max_bytes)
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
            keep: None,
        }
    }

    /// Exempts the messages `keep` returns `true` for from eviction, both
    /// from the per-channel limit and from the byte budget; they still
    /// count against the budget, and leave when deleted.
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
    /// message is an estimate of its memory: the struct, its text, and a
    /// fixed amount per embed, component and other attached data. The
    /// per-channel ID rings are not counted (8 bytes per ID).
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
    /// The message's flags, as Discord's raw bit field.
    pub flags: i64,
    /// The message's type.
    pub kind: MessageType,
    /// Whether the message is pinned.
    pub pinned: bool,
    /// The reactions on the message, kept current by the reaction events.
    pub reactions: Box<[CachedReaction]>,
    author: Arc<UserEntry>,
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
    /// moment; read [`answer_counts`](Self::answer_counts) for the counts
    /// since.
    pub poll: Poll,
    /// The votes per answer. An answer without an entry has no votes.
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
    pub answer_id: i64,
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
            (Some(poll), _) => Some(CachedPoll::new(poll)),
            (None, Some(old)) => old.poll().cloned(),
            (None, None) => None,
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
        let mut cached = Self {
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
            cold: has_cold.then(|| Arc::new(cold)),
            owns_author,
            weight: 0,
            kept: false,
        };
        cached.weight = cached.estimate_weight();
        cached
    }

    /// An estimate of the memory the message takes, in bytes.
    fn estimate_weight(&self) -> u32 {
        // The `Arc` header plus the store's entry and its share of the
        // ring.
        const OVERHEAD: usize = 16 + 48;
        // The heap of an embed, component, snapshot or poll answer, which
        // are too varied to measure cheaply.
        const PER_ITEM: usize = 256;
        let mut bytes = size_of::<Self>()
            + OVERHEAD
            + self.content.len()
            + self.reactions.len() * size_of::<CachedReaction>();
        if self.owns_author {
            bytes += size_of::<User>() + size_of::<UserEntry>() + 16;
        }
        if let Some(cold) = &self.cold {
            bytes += size_of::<MessageCold>()
                + 16
                + (cold.embeds.len() + cold.components.len() + cold.snapshots.len()) * PER_ITEM
                + cold
                    .attachments
                    .iter()
                    .map(|attachment| size_of::<CachedAttachment>() + attachment.filename.len())
                    .sum::<usize>();
            if let Some(poll) = &cold.poll {
                bytes += size_of::<CachedPoll>() + poll.poll.answers.len() * PER_ITEM;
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
    fn new(poll: &Poll) -> Self {
        Self {
            answer_counts: poll
                .results
                .answer_counts
                .iter()
                .map(|entry| PollAnswerCount {
                    answer_id: entry.id,
                    count: u64::try_from(entry.count).unwrap_or(0),
                    me_voted: entry.me_voted,
                })
                .collect(),
            is_finalized: poll.results.is_finalized,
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

/// Pins the messages the policy's `keep` exempts.
#[derive(Copy, Clone, Debug)]
struct KeepExempt;

impl quick_cache::Lifecycle<MessageId, Arc<CachedMessage>> for KeepExempt {
    type RequestState = ();

    fn is_pinned(&self, _: &MessageId, message: &Arc<CachedMessage>) -> bool {
        message.kept
    }
}

type Store = quick_cache::sync::Cache<
    MessageId,
    Arc<CachedMessage>,
    ByWeight,
    quick_cache::DefaultHashBuilder,
    KeepExempt,
>;

/// The message IDs of one channel, each list oldest first: those the
/// per-channel limit applies to, and those `keep` exempts from it.
#[derive(Debug, Default)]
struct Ring {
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
    rings: papaya::HashMap<ChannelId, Arc<Mutex<Ring>>>,
    policy: MessagePolicy,
}

impl Messages {
    pub(crate) fn new(policy: MessagePolicy) -> Self {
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
            store: Store::with_options(options, ByWeight, Default::default(), KeepExempt),
            rings: papaya::HashMap::default(),
            policy,
        }
    }

    /// Stores `message` and records it in its channel's ring, dropping the
    /// channel's oldest messages over the per-channel limit.
    fn put(&self, message: Arc<CachedMessage>) {
        let (id, channel, kept) = (message.id, message.channel_id, message.kept);
        self.store.insert(id, message);
        let rings = self.rings.pin();
        loop {
            let ring = Arc::clone(rings.get_or_insert_with(channel, Arc::default));
            let mut locked = ring.lock();
            if locked.dead {
                // The sweeper is removing this ring: help, then retry.
                drop(locked);
                let _ = rings.remove_if(&channel, |_, current| Arc::ptr_eq(current, &ring));
                continue;
            }
            locked.insert(id, kept);
            while locked.ids.len() > self.policy.per_channel {
                if let Some(oldest) = locked.ids.pop_front() {
                    self.store.remove(&oldest);
                }
            }
            return;
        }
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
    /// over their channel's limit, or when the byte budget evicts them.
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
        let mut cached = CachedMessage::new(message, author, old.as_deref());
        cached.kept = messages
            .policy
            .keep
            .as_ref()
            .is_some_and(|keep| keep(&cached));
        messages.put(Arc::new(cached));
    }

    /// Removes messages `ids` of channel `channel` after a delete event.
    pub(crate) fn message_remove(&self, channel: ChannelId, ids: &[MessageId]) {
        if let Some(messages) = &self.messages {
            messages.remove(channel, ids);
        }
    }
}

#[cfg(test)]
mod tests;

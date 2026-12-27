//! The tags of a forum or media channel, for creating and editing one.

use rda_http::api::{CreateOrUpdateThreadTagRequest, UpdateThreadTagRequest};
use rda_model::channel::ForumTag;
use rda_model::id::TagId;
use rda_model::message::ReactionEmoji;
use rda_model::str::Str;

/// A tag for a forum or media channel, for `available_tags(..)` of
/// [`CreateChannel`](super::CreateChannel) and
/// [`EditChannel`](super::EditChannel).
///
/// A [`ForumTag`] of a channel converts into the draft of the same tag, with
/// its ID: editing a channel with it keeps the tag on its posts, also under
/// another [`name`](Self::name).
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx, forum: rda::model::guild::GuildChannel) -> rda::Result {
/// use rda::ext::ForumTagDraft;
/// use rda::prelude::*;
///
/// // Renames one tag and keeps the others.
/// let tags = forum.available_tags.iter().flatten().map(|tag| {
///     let draft = ForumTagDraft::from(tag);
///     if &*tag.name == "Done" { draft.name("Solved") } else { draft }
/// });
/// forum.id.edit(&ctx).available_tags(tags).await?;
/// # Ok(()) }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForumTagDraft {
    id: Option<TagId>,
    name: Str,
    moderated: bool,
    emoji: Option<ReactionEmoji>,
}

impl ForumTagDraft {
    /// A new tag, up to 20 characters long, that everybody can put on their
    /// posts.
    // discord: developers/resources/channel.mdx, "Forum Tag Structure".
    pub fn new(name: impl Into<Str>) -> Self {
        Self {
            id: None,
            name: name.into(),
            moderated: false,
            emoji: None,
        }
    }

    /// Changes the name.
    pub fn name(mut self, name: impl Into<Str>) -> Self {
        self.name = name.into();
        self
    }

    /// The tag of the channel that this is, when the channel is edited. A tag
    /// without an ID is a new one. Creating a channel ignores it.
    pub fn id(mut self, id: TagId) -> Self {
        self.id = Some(id);
        self
    }

    /// The emoji shown before the name: a standard emoji (`"✅"`), or a custom
    /// one of the server as its [`EmojiId`](rda_model::id::EmojiId) or as text
    /// (`<:name:id>`).
    pub fn emoji(mut self, emoji: impl Into<ReactionEmoji>) -> Self {
        self.emoji = Some(emoji.into());
        self
    }

    /// Takes the emoji away.
    pub fn no_emoji(mut self) -> Self {
        self.emoji = None;
        self
    }

    /// Whether only members with the Manage Threads permission can put the
    /// tag on a post or take it off.
    pub fn moderated(mut self, moderated: bool) -> Self {
        self.moderated = moderated;
        self
    }

    /// The tag of a new channel.
    pub(super) fn for_new(self) -> CreateOrUpdateThreadTagRequest {
        let mut tag = CreateOrUpdateThreadTagRequest::new(self.name);
        if self.moderated {
            tag = tag.moderated(true);
        }
        match self.emoji {
            Some(ReactionEmoji::Unicode(emoji)) => tag.emoji_name(emoji),
            Some(ReactionEmoji::Custom { id, .. }) => tag.emoji_id(id),
            _ => tag,
        }
    }

    /// The tag of a channel that is edited.
    pub(super) fn for_edit(self) -> UpdateThreadTagRequest {
        let mut tag = UpdateThreadTagRequest::new(self.name).moderated(self.moderated);
        if let Some(id) = self.id {
            tag = tag.id(id);
        }
        match self.emoji {
            Some(ReactionEmoji::Unicode(emoji)) => tag.emoji_name(emoji),
            Some(ReactionEmoji::Custom { id, .. }) => tag.emoji_id(id),
            _ => tag,
        }
    }
}

impl From<&ForumTag> for ForumTagDraft {
    fn from(tag: &ForumTag) -> Self {
        let custom = tag.emoji_id.map(ReactionEmoji::from);
        let standard = || tag.emoji_name.clone().map(ReactionEmoji::Unicode);
        Self {
            id: Some(tag.id),
            name: tag.name.clone(),
            moderated: tag.moderated,
            emoji: custom.or_else(standard),
        }
    }
}

impl From<ForumTag> for ForumTagDraft {
    fn from(tag: ForumTag) -> Self {
        Self::from(&tag)
    }
}

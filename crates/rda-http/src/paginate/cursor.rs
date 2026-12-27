//! Positions in a paginated list: [`Key`], [`Cursor`] and [`Bound`].

use std::cmp::Ordering;
use std::fmt;
use std::num::NonZeroU64;
use std::str::FromStr;

use rda_model::id::Id;
use rda_model::timestamp::Timestamp;

/// The value a paginated list is sorted and paged by: a snowflake ID for
/// most lists, a time for the few Discord pages by time (such as pins,
/// paged by when each message was pinned).
///
/// Keys of the same kind compare in list order: IDs by value (which is
/// creation order), times chronologically. An ID and a time do not
/// compare (`partial_cmp` is `None`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Key {
    /// A snowflake ID.
    Id(NonZeroU64),
    /// A point in time.
    Time(Timestamp),
}

impl Key {
    /// The key as an ID of kind `M`, if it is an ID.
    pub fn id<M>(self) -> Option<Id<M>> {
        match self {
            Self::Id(id) => Some(Id::from_nonzero(id)),
            Self::Time(_) => None,
        }
    }

    /// The key as a time, if it is one.
    pub fn time(self) -> Option<Timestamp> {
        match self {
            Self::Time(time) => Some(time),
            Self::Id(_) => None,
        }
    }

    /// Whether the key is an ID or a time.
    pub fn kind(self) -> KeyKind {
        match self {
            Self::Id(_) => KeyKind::Id,
            Self::Time(_) => KeyKind::Time,
        }
    }
}

/// The kind of [`Key`] a list is paged by.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum KeyKind {
    /// Snowflake IDs.
    Id,
    /// Times.
    Time,
}

impl PartialOrd for Key {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        match (self, other) {
            (Self::Id(a), Self::Id(b)) => Some(a.cmp(b)),
            (Self::Time(a), Self::Time(b)) => Some(a.cmp(b)),
            _ => None,
        }
    }
}

impl<M> From<Id<M>> for Key {
    fn from(id: Id<M>) -> Self {
        Self::Id(id.into_nonzero())
    }
}

impl From<Timestamp> for Key {
    fn from(time: Timestamp) -> Self {
        Self::Time(time)
    }
}

/// Where a pager is in its list, saved to continue the walk later: after
/// a restart, in a later job run, or after an error.
///
/// A cursor is the [`Key`] of the last item the pager handed out (or the
/// starting bound, before the first item), or the mark that the list was
/// walked to its end. It does not carry the pager's filters, `limit` or
/// page size: make the same pager again and pass the cursor to its
/// `resume` method.
///
/// # Text form and serialization
///
/// A cursor has a short, stable text form for storing it anywhere:
/// `start`, `end`, `id:<snowflake>` or `time:<RFC 3339 timestamp>`. It
/// is what [`Display`](fmt::Display) writes and [`FromStr`] reads, and how
/// the cursor serializes with serde (as a string).
///
/// # Examples
///
/// ```
/// use rda_http::paginate::{Cursor, Key};
/// use rda_model::id::UserId;
///
/// let cursor = Cursor::at(UserId::new(80351110224678912).unwrap());
/// assert_eq!(cursor.to_string(), "id:80351110224678912");
/// assert_eq!("id:80351110224678912".parse::<Cursor>().unwrap(), cursor);
/// assert_eq!(cursor.key().and_then(Key::id), UserId::new(80351110224678912));
/// assert_eq!(Cursor::start().to_string(), "start");
/// ```
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Cursor {
    key: Option<Key>,
    finished: bool,
}

impl Cursor {
    /// The cursor of a walk that has not started: resuming from it walks
    /// the whole list.
    pub const fn start() -> Self {
        Self {
            key: None,
            finished: false,
        }
    }

    /// The cursor of a walk that reached the end of its list: resuming from
    /// it gives nothing and sends no request.
    pub const fn end() -> Self {
        Self {
            key: None,
            finished: true,
        }
    }

    /// The cursor just past the item with key `key`: resuming gives the
    /// items after it in list order.
    pub fn at(key: impl Into<Key>) -> Self {
        Self {
            key: Some(key.into()),
            finished: false,
        }
    }

    /// The key of the last item handed out, `None` at the start and the
    /// end.
    pub const fn key(&self) -> Option<Key> {
        self.key
    }

    /// Whether the walk reached the end of its list.
    pub const fn is_finished(&self) -> bool {
        self.finished
    }
}

impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.finished, self.key) {
            (true, _) => f.write_str("end"),
            (false, None) => f.write_str("start"),
            (false, Some(Key::Id(id))) => write!(f, "id:{id}"),
            (false, Some(Key::Time(time))) => write!(f, "time:{time}"),
        }
    }
}

impl FromStr for Cursor {
    type Err = CursorError;

    fn from_str(text: &str) -> Result<Self, CursorError> {
        let invalid = || CursorError::Invalid(text.to_owned());
        match text {
            "start" => Ok(Self::start()),
            "end" => Ok(Self::end()),
            _ => match text.split_once(':') {
                Some(("id", id)) => id
                    .parse::<NonZeroU64>()
                    .map(|id| Self::at(Key::Id(id)))
                    .map_err(|_| invalid()),
                Some(("time", time)) => Timestamp::parse(time).map(Self::at).map_err(|_| invalid()),
                _ => Err(invalid()),
            },
        }
    }
}

impl serde_core::Serialize for Cursor {
    fn serialize<S: serde_core::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> serde_core::Deserialize<'de> for Cursor {
    fn deserialize<D: serde_core::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(CursorVisitor)
    }
}

struct CursorVisitor;

impl serde_core::de::Visitor<'_> for CursorVisitor {
    type Value = Cursor;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a pagination cursor such as `id:123` or `start`")
    }

    fn visit_str<E: serde_core::de::Error>(self, value: &str) -> Result<Cursor, E> {
        value.parse().map_err(E::custom)
    }
}

/// Why a [`Cursor`] could not be used.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CursorError {
    /// The text is not a cursor's text form (`start`, `end`, `id:<n>` or
    /// `time:<RFC 3339>`).
    Invalid(String),
    /// The cursor's key is of the other kind than the list is paged by: a
    /// time cursor for a list paged by ID, or the reverse. It was most
    /// likely saved from a different pager.
    #[non_exhaustive]
    WrongKind {
        /// The cursor, in its text form.
        cursor: String,
    },
}

impl fmt::Display for CursorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(text) => write!(
                f,
                "`{text}` is not a pagination cursor; expected `start`, `end`, \
                 `id:<snowflake>` or `time:<RFC 3339 timestamp>`"
            ),
            Self::WrongKind { cursor } => write!(
                f,
                "the cursor `{cursor}` does not fit this list (an ID cursor for a list \
                 paged by time, or the reverse); resume with a cursor saved from the same \
                 kind of pager"
            ),
        }
    }
}

impl std::error::Error for CursorError {}

/// One end of a range of snowflake IDs, given as an ID or as a time.
///
/// Pagers over lists sorted by ID accept either for their `before` and
/// `after` bounds; a time is turned into the snowflake that bounds
/// everything created before or after it (see
/// [`Id::from_created_at`] and [`Id::max_from_created_at`]). Both forms
/// convert with `into`, so a pager method taking `impl Into<Bound<M>>`
/// takes an `Id<M>` or a [`Timestamp`].
///
/// # Examples
///
/// ```
/// use rda_http::paginate::Bound;
/// use rda_model::id::{marker::MessageMarker, MessageId};
/// use rda_model::timestamp::Timestamp;
///
/// let time: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
/// let after = Bound::<MessageMarker>::from(time).after_id().unwrap();
/// // The last snowflake of that millisecond: `after` it means strictly later.
/// assert_eq!(after.created_at(), time.to_wall());
/// let id = MessageId::new(42 << 22).unwrap();
/// assert_eq!(Bound::from(id).before_id(), Some(id));
/// ```
#[non_exhaustive]
pub enum Bound<M> {
    /// An ID; the bound is exclusive.
    Id(Id<M>),
    /// A time; `before` means created strictly earlier, `after` strictly
    /// later.
    Time(Timestamp),
}

impl<M> Bound<M> {
    /// The ID to pass as an exclusive `before` bound: the ID itself, or for
    /// a time the first snowflake of its millisecond, so everything created
    /// strictly earlier is below it.
    ///
    /// A time at or before the Discord epoch gives the smallest ID (nothing
    /// is earlier); `None` for a time too far in the future for a
    /// snowflake, where no bound is needed.
    pub fn before_id(&self) -> Option<Id<M>> {
        match self {
            Self::Id(id) => Some(*id),
            // discord: developers/reference.mdx, "Snowflake IDs in Pagination":
            // a snowflake made from a timestamp bounds by time.
            Self::Time(time) => match Id::from_created_at(time.to_wall()) {
                Some(id) => Some(id),
                None if time.as_unix_millis() <= rda_model::id::DISCORD_EPOCH_MILLIS => Id::new(1),
                None => None,
            },
        }
    }

    /// The ID to pass as an exclusive `after` bound: the ID itself, or for
    /// a time the last snowflake of its millisecond, so everything created
    /// strictly later is above it.
    ///
    /// `None` for a time before the Discord epoch, where no bound is
    /// needed; a time too far in the future for a snowflake gives the
    /// largest ID (nothing is later).
    pub fn after_id(&self) -> Option<Id<M>> {
        match self {
            Self::Id(id) => Some(*id),
            Self::Time(time) => match Id::max_from_created_at(time.to_wall()) {
                Some(id) => Some(id),
                None if time.as_unix_millis() < rda_model::id::DISCORD_EPOCH_MILLIS => None,
                None => Id::new(u64::MAX),
            },
        }
    }
}

impl<M> From<Id<M>> for Bound<M> {
    fn from(id: Id<M>) -> Self {
        Self::Id(id)
    }
}

impl<M> From<Timestamp> for Bound<M> {
    fn from(time: Timestamp) -> Self {
        Self::Time(time)
    }
}

// Manual impls: derives would require `M: Clone` and friends, and markers
// implement nothing.
impl<M> Clone for Bound<M> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M> Copy for Bound<M> {}

impl<M> PartialEq for Bound<M> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Id(a), Self::Id(b)) => a == b,
            (Self::Time(a), Self::Time(b)) => a == b,
            _ => false,
        }
    }
}

impl<M> Eq for Bound<M> {}

impl<M> fmt::Debug for Bound<M> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => f.debug_tuple("Id").field(id).finish(),
            Self::Time(time) => f.debug_tuple("Time").field(time).finish(),
        }
    }
}

#[cfg(test)]
mod tests {
    use rda_model::id::UserId;
    use rda_model::id::marker::MessageMarker;

    use super::*;

    fn time(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn text_form_round_trips() {
        for cursor in [
            Cursor::start(),
            Cursor::end(),
            Cursor::at(UserId::new(7).unwrap()),
            Cursor::at(time("2026-05-10T00:00:00Z")),
        ] {
            assert_eq!(cursor.to_string().parse::<Cursor>(), Ok(cursor));
            let json = serde_json::to_string(&cursor).unwrap();
            assert_eq!(serde_json::from_str::<Cursor>(&json).unwrap(), cursor);
        }
        assert_eq!(
            Cursor::at(time("2026-05-10T00:00:00Z")).to_string(),
            "time:2026-05-10T00:00:00.000+00:00"
        );
    }

    #[test]
    fn bad_text_is_rejected() {
        for text in ["", "id:", "id:0", "id:x", "time:yesterday", "page:3", "END"] {
            assert!(
                matches!(text.parse::<Cursor>(), Err(CursorError::Invalid(_))),
                "{text}"
            );
        }
        assert!(serde_json::from_str::<Cursor>("\"id:0\"").is_err());
    }

    #[test]
    fn keys_compare_only_within_a_kind() {
        let id = |n| Key::Id(NonZeroU64::new(n).unwrap());
        assert!(id(1) < id(2));
        assert!(Key::from(time("2026-01-01T00:00:00Z")) < Key::from(time("2026-01-02T00:00:00Z")));
        assert_eq!(
            id(1).partial_cmp(&Key::from(time("2026-01-01T00:00:00Z"))),
            None
        );
        assert_eq!(
            Key::from(time("2026-01-01T00:00:00Z")).kind(),
            KeyKind::Time
        );
    }

    #[test]
    fn time_bounds_become_snowflakes() {
        // discord: developers/reference.mdx, Discord epoch 1420070400000.
        let at = time("2015-01-01T00:00:01Z");
        let bound = Bound::<MessageMarker>::from(at);
        assert_eq!(bound.before_id().unwrap().get(), 1000 << 22);
        assert_eq!(
            bound.after_id().unwrap().get(),
            (1000 << 22) | ((1 << 22) - 1)
        );

        let ancient = Bound::<MessageMarker>::from(time("2010-01-01T00:00:00Z"));
        assert_eq!(ancient.before_id().unwrap().get(), 1, "nothing is earlier");
        assert_eq!(ancient.after_id(), None, "everything is later");

        let far = Bound::<MessageMarker>::from(time("9999-01-01T00:00:00Z"));
        assert_eq!(far.before_id(), None, "everything is earlier");
        assert_eq!(far.after_id().unwrap().get(), u64::MAX, "nothing is later");
    }
}

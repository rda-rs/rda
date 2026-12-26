//! [`Paginator`]: the state machine every pager is built on.

use std::collections::VecDeque;
use std::fmt;

use super::cursor::{Cursor, CursorError, Key, KeyKind};
use crate::client::Priority;

/// The direction a walk goes through its list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Order {
    /// Smallest key first; each page asks for keys `after` the last one
    /// seen (reaction users, poll voters, bans, members).
    Ascending,
    /// Largest key first; each page asks for keys `before` the last one
    /// seen (messages, audit log, pins).
    Descending,
}

/// What the next page request should ask for, from
/// [`Paginator::next_request`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PageRequest {
    /// How many items to ask for: the page size, or fewer when the
    /// `limit` needs fewer.
    pub size: u16,
    /// The exclusive bound to page from: send it as `after` for an
    /// [`Ascending`](Order::Ascending) walk and as `before` for a
    /// [`Descending`](Order::Descending) one. `None` on the first page
    /// without a start bound.
    pub from: Option<Key>,
    /// The priority to send the request with; `None` keeps the request's
    /// default (the priority of the enclosing
    /// [`Priority::scope`], or
    /// `Realtime`). Without a priority set on the pager, pages after the
    /// first go as [`Priority::Background`] outside of a scope; see
    /// [`Paginator::set_priority`].
    pub priority: Option<Priority>,
}

/// The shared engine behind every pager: buffering, the total `limit`,
/// page sizes, de-duplication at page boundaries, end detection, the
/// far bound and the resumable [`Cursor`].
///
/// A pager owns a `Paginator` and adds what is specific to its endpoint:
/// building the request and reading the items out of the response. Its
/// `next` method follows the same loop:
///
/// 1. [`next_request`](Self::next_request) says whether a page is needed
///    and what to ask for;
/// 2. the pager sends it and hands the items to [`accept`](Self::accept)
///    (or reports a failure with [`fail`](Self::fail));
/// 3. [`pop`](Self::pop) gives the next item.
///
/// The engine is public so that walks over endpoints without a ready-made
/// pager can be written the same way.
///
/// # Behaviour
///
/// - Items whose key is not past the page's starting bound (repeated at a
///   page boundary) are dropped, so each item is given once.
/// - Items at or past the far bound ([`set_stop`](Self::set_stop)) are
///   dropped and end the walk; it is how a descending walk honours an
///   `after` bound (and an ascending one a `before` bound) without asking
///   Discord for the reverse order.
/// - The walk ends at a page Discord says is the last (`has_more: false`),
///   otherwise at a page shorter than asked for, at a page that does not
///   move the position (which would repeat forever), at the far bound, or
///   when the `limit` is reached.
/// - The walk also ends after [`set_max_pages`](Self::set_max_pages)
///   pages; the [`cursor`](Self::cursor) then points after the last item
///   given, so the walk can be resumed later.
/// - After [`fail`](Self::fail) nothing more is given, but the
///   [`cursor`](Self::cursor) still points after the last item given, so
///   a new pager can resume there.
///
/// # Examples
///
/// ```
/// use rda_http::paginate::{Key, Order, Paginator};
/// use rda_model::id::UserId;
///
/// let id = |n| UserId::new(n).unwrap();
/// let mut pages = Paginator::new(Order::Ascending, 2, |user: &UserId| Key::from(*user));
/// let request = pages.next_request().unwrap();
/// assert_eq!((request.size, request.from), (2, None));
/// pages.accept(vec![id(1), id(2)], None);
/// assert_eq!(pages.pop(), Some(id(1)));
/// assert_eq!(pages.pop(), Some(id(2)));
/// // The next page starts after user 2; it is short (one user of two
/// // asked for), so the walk ends.
/// assert_eq!(pages.next_request().unwrap().from, Some(Key::from(id(2))));
/// pages.accept(vec![id(3)], None);
/// assert_eq!(pages.pop(), Some(id(3)));
/// assert_eq!(pages.next_request(), None);
/// assert!(pages.cursor().is_finished());
/// ```
pub struct Paginator<T> {
    order: Order,
    key: fn(&T) -> Key,
    /// Where the next page starts (exclusive): the furthest key fetched.
    from: Option<Key>,
    /// The key of the last item given out, or the start bound.
    given: Option<Key>,
    /// Items at or past this key end the walk.
    stop: Option<Key>,
    page_size: u16,
    max_page_size: u16,
    left: Option<usize>,
    priority: Option<Priority>,
    /// How many more pages may be fetched; `None` without a bound.
    pages_left: Option<u32>,
    /// How many pages were fetched.
    fetched: u32,
    buffered: VecDeque<T>,
    /// The list has no more pages to fetch.
    exhausted: bool,
    /// Fetched items were dropped since the last item given out.
    skipped: bool,
    /// A request failed; nothing more is fetched.
    failed: bool,
}

impl<T> Paginator<T> {
    /// A walk in `order` over a list whose pages hold at most
    /// `max_page_size` items (also the starting page size), reading each
    /// item's key with `key`.
    ///
    /// # Panics
    ///
    /// When `max_page_size` is zero.
    pub fn new(order: Order, max_page_size: u16, key: fn(&T) -> Key) -> Self {
        assert!(max_page_size > 0, "a page holds at least one item");
        Self {
            order,
            key,
            from: None,
            given: None,
            stop: None,
            page_size: max_page_size,
            max_page_size,
            left: None,
            priority: None,
            pages_left: None,
            fetched: 0,
            buffered: VecDeque::new(),
            exhausted: false,
            skipped: false,
            failed: false,
        }
    }

    /// The direction of the walk.
    pub fn order(&self) -> Order {
        self.order
    }

    /// Sets how many items to ask for per request, clamped to 1 through
    /// the list's maximum.
    pub fn set_page_size(&mut self, size: u16) {
        self.page_size = size.clamp(1, self.max_page_size);
    }

    /// How many items are asked for per request.
    pub fn page_size(&self) -> u16 {
        self.page_size
    }

    /// Gives at most `limit` more items in total; the last page asks only
    /// for what is still needed. `None` gives every item.
    pub fn set_limit(&mut self, limit: Option<usize>) {
        self.left = limit;
    }

    /// How many more items the walk gives at most; `None` without a limit.
    pub fn limit(&self) -> Option<usize> {
        self.left
    }

    /// Sets the priority of the page requests.
    ///
    /// With `None` (the default) the first page goes with the request's
    /// default priority: that of the enclosing
    /// [`Priority::scope`], or `Realtime`
    /// outside of one, since a user may be waiting for it. The pages after
    /// it go as [`Priority::Background`] when no scope is set: a long walk
    /// then takes a smaller share of a contended global rate limit than
    /// the bot's replies, waits up to 60 seconds for its turn instead of
    /// 10, and slows down near the invalid request limit instead of
    /// adding to it. Set [`Priority::Realtime`] to send every page as
    /// realtime work.
    pub fn set_priority(&mut self, priority: Option<Priority>) {
        self.priority = priority;
    }

    /// The priority of the page requests, if one was set.
    pub fn priority(&self) -> Option<Priority> {
        self.priority
    }

    /// Fetches at most `pages` more pages; `None` (the default) fetches
    /// until the list, the `limit` or the far bound ends the walk. The
    /// items of the last page allowed are still given. A walk ended by
    /// this bound is not finished: its [`cursor`](Self::cursor) points
    /// after the last item given, so a later walk can go on from there,
    /// for example a job that walks a long list a few pages per run.
    pub fn set_max_pages(&mut self, pages: Option<u32>) {
        self.pages_left = pages;
    }

    /// How many more pages the walk fetches at most; `None` without a
    /// bound.
    pub fn max_pages(&self) -> Option<u32> {
        self.pages_left
    }

    /// How many pages the walk has fetched so far.
    pub fn pages_fetched(&self) -> u32 {
        self.fetched
    }

    /// Starts the walk past `key` (exclusive): `after` it for an ascending
    /// walk, `before` it for a descending one. `None` starts at the
    /// beginning of the list.
    pub fn set_start(&mut self, key: Option<Key>) {
        self.from = key;
        self.given = key;
        self.skipped = false;
    }

    /// Ends the walk at `key` (exclusive): items at or past it are not
    /// given. `None` walks to the end of the list.
    pub fn set_stop(&mut self, key: Option<Key>) {
        self.stop = key;
    }

    /// Continues a walk saved with [`cursor`](Self::cursor): the walk
    /// starts after the cursor's key, or gives nothing if the cursor is
    /// [finished](Cursor::is_finished). Nothing is buffered after this.
    ///
    /// # Errors
    ///
    /// [`CursorError::WrongKind`] when the cursor's key is not of the kind
    /// `kind` the list is paged by (an ID cursor for a list paged by time,
    /// or the reverse); the paginator is left unchanged.
    pub fn resume(&mut self, cursor: Cursor, kind: KeyKind) -> Result<(), CursorError> {
        if let Some(key) = cursor.key()
            && key.kind() != kind
        {
            return Err(CursorError::WrongKind {
                cursor: cursor.to_string(),
            });
        }
        self.buffered.clear();
        self.set_start(cursor.key());
        self.exhausted = cursor.is_finished();
        self.failed = false;
        Ok(())
    }

    /// Where the walk is: after the last item given out. A walk that
    /// reached the end of the list and gave every item gives
    /// [`Cursor::end`]; one stopped by its `limit` or an error does not,
    /// nor does one whose last items were
    /// [dropped](Self::discard_buffered), so it can be resumed.
    pub fn cursor(&self) -> Cursor {
        if self.exhausted && self.buffered.is_empty() && !self.skipped {
            Cursor::end()
        } else {
            self.given.map_or_else(Cursor::start, Cursor::at)
        }
    }

    /// The key of the last item given out (or the start bound), also
    /// once the walk has finished, when [`cursor`](Self::cursor) only
    /// says [`Cursor::end`].
    pub fn position(&self) -> Option<Key> {
        self.given
    }

    /// How many fetched items wait to be given out.
    pub fn buffered(&self) -> usize {
        self.buffered.len()
    }

    /// Whether nothing more will be given.
    pub fn is_done(&self) -> bool {
        self.left == Some(0)
            || (self.buffered.is_empty()
                && (self.exhausted || self.failed || self.pages_left == Some(0)))
    }

    /// The next page to fetch, or `None` when no request is needed: items
    /// are still buffered, or the walk is [done](Self::is_done).
    pub fn next_request(&self) -> Option<PageRequest> {
        if !self.buffered.is_empty() || self.is_done() {
            return None;
        }
        Some(PageRequest {
            size: self.wanted(),
            from: self.from,
            priority: self.priority.or_else(|| self.follow_up_priority()),
        })
    }

    /// The priority of a page after the first when none was set:
    /// `Background`, unless a [`Priority::scope`] chose one.
    fn follow_up_priority(&self) -> Option<Priority> {
        (self.fetched > 0 && Priority::current().is_none()).then_some(Priority::Background)
    }

    fn wanted(&self) -> u16 {
        match self.left {
            Some(left) => u16::try_from(left).unwrap_or(u16::MAX).min(self.page_size),
            None => self.page_size,
        }
    }

    /// Takes a fetched page, in the order Discord sent it.
    ///
    /// `has_more` is Discord's own "more pages" flag for lists that have
    /// one; with `None` a page shorter than asked for is the last.
    pub fn accept(&mut self, page: impl IntoIterator<Item = T>, has_more: Option<bool>) {
        self.fetched = self.fetched.saturating_add(1);
        if let Some(left) = &mut self.pages_left {
            *left = left.saturating_sub(1);
        }
        let asked = usize::from(self.wanted());
        let start = self.from;
        let mut received = 0;
        let mut reached_stop = false;
        for item in page {
            received += 1;
            let key = (self.key)(&item);
            if start.is_some_and(|start| !self.past(key, start)) {
                // Repeated at the page boundary: already given.
                continue;
            }
            if self.from.is_none_or(|from| self.past(key, from)) {
                self.from = Some(key);
            }
            if self.stop.is_some_and(|stop| !self.past(stop, key)) {
                reached_stop = true;
                continue;
            }
            self.buffered.push_back(item);
        }
        let last_page = has_more.map_or(received < asked, |more| !more);
        // A page that did not move the position would be asked for again.
        let stuck = self.from == start;
        if last_page || stuck || reached_stop {
            self.exhausted = true;
        }
    }

    /// Whether `key` comes after `bound` in walk order.
    fn past(&self, key: Key, bound: Key) -> bool {
        match self.order {
            Order::Ascending => key > bound,
            Order::Descending => key < bound,
        }
    }

    /// Marks the walk failed: nothing more is fetched, and the items still
    /// buffered are dropped. The [`cursor`](Self::cursor) stays after the
    /// last item given, so the walk can be resumed.
    pub fn fail(&mut self) {
        self.buffered.clear();
        self.failed = true;
    }

    /// The next buffered item, counting it against the `limit`; `None`
    /// when the buffer is empty or the limit is reached.
    pub fn pop(&mut self) -> Option<T> {
        if self.left == Some(0) {
            return None;
        }
        let item = self.buffered.pop_front()?;
        self.given = Some((self.key)(&item));
        self.skipped = false;
        if let Some(left) = &mut self.left {
            *left -= 1;
        }
        Some(item)
    }

    /// Every buffered item, up to the `limit`, as one batch (for pagers
    /// that also hand out whole pages); the rest is dropped.
    pub fn drain(&mut self) -> Vec<T> {
        let take = self
            .left
            .map_or(self.buffered.len(), |left| left.min(self.buffered.len()));
        let items: Vec<T> = self.buffered.drain(..take).collect();
        if let Some(last) = items.last() {
            self.given = Some((self.key)(last));
            self.skipped = false;
        }
        self.discard_buffered();
        if let Some(left) = &mut self.left {
            *left -= items.len();
        }
        items
    }

    /// Drops the buffered items without giving them. The walk goes on
    /// with the page after them; the [`cursor`](Self::cursor) does not
    /// move past them, so a walk resumed from it fetches them again. That
    /// holds until the next item is given: the cursor then points after
    /// that one, and so past the dropped ones.
    pub fn discard_buffered(&mut self) {
        self.skipped |= !self.buffered.is_empty();
        self.buffered.clear();
    }
}

impl<T> fmt::Debug for Paginator<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Paginator")
            .field("order", &self.order)
            .field("cursor", &self.cursor())
            .field("stop", &self.stop)
            .field("page_size", &self.page_size)
            .field("left", &self.left)
            .field("priority", &self.priority)
            .field("pages_left", &self.pages_left)
            .field("buffered", &self.buffered.len())
            .field("exhausted", &self.exhausted)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use rda_model::id::UserId;
    use rda_model::timestamp::Timestamp;

    use super::*;

    fn id(n: u64) -> UserId {
        UserId::new(n).unwrap()
    }

    fn ascending(size: u16) -> Paginator<UserId> {
        Paginator::new(Order::Ascending, size, |user| Key::from(*user))
    }

    fn drain_all(pages: &mut Paginator<UserId>) -> Vec<u64> {
        std::iter::from_fn(|| pages.pop())
            .map(UserId::get)
            .collect()
    }

    #[test]
    fn the_limit_shrinks_the_last_page_and_keeps_the_cursor_resumable() {
        let mut pages = ascending(3);
        pages.set_limit(Some(4));
        assert_eq!(pages.next_request().unwrap().size, 3);
        pages.accept([1, 2, 3].map(id), None);
        assert_eq!(drain_all(&mut pages), [1, 2, 3]);
        assert_eq!(pages.next_request().unwrap().size, 1);
        pages.accept([4].map(id), None);
        assert_eq!(drain_all(&mut pages), [4]);
        assert!(pages.is_done());
        assert_eq!(pages.next_request(), None);
        let cursor = pages.cursor();
        assert_eq!(
            cursor,
            Cursor::at(id(4)),
            "a limit is not the end of the list"
        );

        let mut resumed = ascending(3);
        resumed.resume(cursor, KeyKind::Id).unwrap();
        assert_eq!(resumed.next_request().unwrap().from, Some(Key::from(id(4))));
    }

    #[test]
    fn the_cursor_stays_on_the_last_item_given_not_fetched() {
        let mut pages = ascending(3);
        pages.accept([1, 2, 3].map(id), None);
        assert_eq!(pages.pop(), Some(id(1)));
        assert_eq!(pages.cursor(), Cursor::at(id(1)));
        pages.fail();
        assert!(pages.is_done());
        assert_eq!(
            pages.cursor(),
            Cursor::at(id(1)),
            "an error keeps the position"
        );
    }

    #[test]
    fn a_descending_walk_stops_at_its_far_bound() {
        let mut pages = Paginator::new(Order::Descending, 3, |user: &UserId| Key::from(*user));
        pages.set_start(Some(Key::from(id(100))));
        pages.set_stop(Some(Key::from(id(55))));
        assert_eq!(pages.next_request().unwrap().from, Some(Key::from(id(100))));
        pages.accept([90, 80, 70].map(id), None);
        assert_eq!(drain_all(&mut pages), [90, 80, 70]);
        pages.accept([60, 55, 40].map(id), None);
        assert_eq!(drain_all(&mut pages), [60]);
        assert_eq!(pages.cursor(), Cursor::end());
    }

    #[test]
    fn has_more_wins_over_the_page_length_and_a_stuck_page_ends() {
        let mut pages = Paginator::new(Order::Descending, 50, |time: &Timestamp| Key::from(*time));
        let time =
            |day: u32| -> Timestamp { format!("2026-05-{day:02}T00:00:00Z").parse().unwrap() };
        pages.accept([time(20), time(10)], Some(true));
        assert_eq!(std::iter::from_fn(|| pages.pop()).count(), 2);
        assert!(pages.next_request().is_some(), "Discord said there is more");
        pages.accept([time(10)], Some(true));
        assert_eq!(pages.pop(), None);
        assert!(
            pages.is_done(),
            "a page that repeats the cursor ends the walk"
        );
    }

    #[test]
    fn resuming_checks_the_kind_and_a_finished_cursor_fetches_nothing() {
        let mut pages = ascending(10);
        let time: Timestamp = "2026-01-01T00:00:00Z".parse().unwrap();
        assert!(matches!(
            pages.resume(Cursor::at(time), KeyKind::Id),
            Err(CursorError::WrongKind { .. })
        ));
        pages.resume(Cursor::end(), KeyKind::Id).unwrap();
        assert_eq!(pages.next_request(), None);
        assert_eq!(pages.cursor(), Cursor::end());
    }

    #[test]
    fn drain_honours_the_limit_and_discard_skips() {
        let mut pages = ascending(5);
        pages.set_limit(Some(2));
        pages.accept([1, 2].map(id), None);
        assert_eq!(pages.drain(), [id(1), id(2)]);
        assert!(pages.is_done());

        let mut pages = ascending(2);
        pages.accept([1, 2].map(id), None);
        pages.discard_buffered();
        assert_eq!(pages.next_request().unwrap().from, Some(Key::from(id(2))));
        assert_eq!(
            pages.cursor(),
            Cursor::start(),
            "a resumed walk fetches them again"
        );
    }

    #[test]
    fn dropped_items_of_the_last_page_are_not_behind_the_cursor() {
        let mut pages = ascending(5);
        pages.accept([1, 2, 3].map(id), None);
        assert_eq!(pages.pop(), Some(id(1)));
        pages.discard_buffered();
        assert_eq!(pages.next_request(), None, "a short page is the last");
        let cursor = pages.cursor();
        assert_eq!(cursor, Cursor::at(id(1)));

        let mut resumed = ascending(5);
        resumed.resume(cursor, KeyKind::Id).unwrap();
        assert_eq!(resumed.next_request().unwrap().from, Some(Key::from(id(1))));
        resumed.accept([2, 3].map(id), None);
        assert_eq!(resumed.drain(), [id(2), id(3)]);
        assert_eq!(resumed.cursor(), Cursor::end());

        // Items over the limit are dropped too.
        let mut limited = ascending(5);
        limited.set_limit(Some(1));
        limited.accept([1, 2].map(id), None);
        assert_eq!(limited.drain(), [id(1)]);
        assert_eq!(limited.cursor(), Cursor::at(id(1)));
    }

    #[test]
    fn max_pages_ends_the_walk_resumably() {
        let mut pages = ascending(2);
        pages.set_max_pages(Some(2));
        pages.accept([1, 2].map(id), None);
        assert_eq!(pages.max_pages(), Some(1));
        pages.pop();
        pages.pop();
        pages.accept([3, 4].map(id), None);
        assert_eq!(pages.pages_fetched(), 2);
        assert!(!pages.is_done(), "the last page's items are still given");
        assert_eq!(pages.pop(), Some(id(3)));
        assert_eq!(pages.pop(), Some(id(4)));
        assert!(pages.is_done());
        assert_eq!(pages.next_request(), None);
        assert_eq!(pages.cursor(), Cursor::at(id(4)), "not finished");

        let mut next = ascending(2);
        next.resume(pages.cursor(), KeyKind::Id).unwrap();
        assert_eq!(next.next_request().unwrap().from, Some(Key::from(id(4))));
    }

    #[test]
    fn pages_after_the_first_go_in_the_background_unless_chosen() {
        let mut pages = ascending(2);
        assert_eq!(pages.next_request().unwrap().priority, None);
        pages.accept([1, 2].map(id), None);
        pages.pop();
        pages.pop();
        assert_eq!(
            pages.next_request().unwrap().priority,
            Some(Priority::Background)
        );
        // A scope keeps its own priority for every page.
        let scoped =
            poll_once(Priority::Bulk.scope(async { pages.next_request().unwrap().priority }));
        assert_eq!(scoped, None);
        pages.set_priority(Some(Priority::Realtime));
        assert_eq!(
            pages.next_request().unwrap().priority,
            Some(Priority::Realtime)
        );
    }

    /// Polls `future` once; it must be ready.
    fn poll_once<F: std::future::Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let waker = std::task::Waker::noop();
        match future
            .as_mut()
            .poll(&mut std::task::Context::from_waker(waker))
        {
            std::task::Poll::Ready(output) => output,
            std::task::Poll::Pending => panic!("the future is not ready"),
        }
    }
}

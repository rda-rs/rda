//! Users, kept once for all guilds and counted by the memberships that use
//! them.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use arc_swap::ArcSwap;
use rda_model::gateway::PresenceUser;
use rda_model::id::UserId;
use rda_model::user::User;

use crate::ConcurrentMap;

/// A reference count that will never rise again: the entry is being
/// removed from the map.
const DEAD: u32 = u32::MAX;

/// One cached user and the number of cached memberships that use it.
#[derive(Debug)]
pub(crate) struct UserEntry {
    user: ArcSwap<User>,
    refs: AtomicU32,
}

impl UserEntry {
    pub(crate) fn user(&self) -> Arc<User> {
        self.user.load_full()
    }

    /// Runs `read` on the user without taking a share of it: cheaper than
    /// [`user`](Self::user) where many users are looked at.
    #[inline]
    pub(crate) fn read<T>(&self, read: impl FnOnce(&User) -> T) -> T {
        read(&self.user.load())
    }

    /// An entry outside the map, for looking at a member before deciding
    /// whether to cache it.
    pub(crate) fn detached(user: &User) -> Arc<Self> {
        Self::frozen(Arc::new(user.clone()))
    }

    /// An entry outside the map that keeps showing `user`, for a member as
    /// it was: the shared entry shows every later change.
    pub(crate) fn frozen(user: Arc<User>) -> Arc<Self> {
        Arc::new(Self {
            user: ArcSwap::new(user),
            refs: AtomicU32::new(0),
        })
    }

    /// Makes `user`, from a member payload, the entry's user. Those carry
    /// full users, so replacing is not a downgrade.
    fn renew(&self, user: &User) {
        if **self.user.load() != *user {
            self.user.store(Arc::new(user.clone()));
        }
    }

    /// Takes a reference unless the entry is dead.
    fn try_acquire(&self) -> bool {
        // A plain compare-exchange loop: `fetch_update` is deprecated on
        // newer toolchains and its replacement is not on the MSRV.
        let mut refs = self.refs.load(Ordering::Acquire);
        loop {
            if refs == DEAD {
                return false;
            }
            match self.refs.compare_exchange_weak(
                refs,
                refs + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(current) => refs = current,
            }
        }
    }
}

/// The global user map. Unlike a guild, it has many writers (every shard),
/// so updates are last-writer-wins.
pub(crate) type Users = ConcurrentMap<UserId, Arc<UserEntry>>;

/// The entry for `user`, with one more reference, created if needed; the
/// cached user object becomes `user`. `held` is the entry of a membership of
/// the same user that is about to be replaced, if there is one.
pub(crate) fn acquire(users: &Users, user: &User, held: Option<&Arc<UserEntry>>) -> Arc<UserEntry> {
    // The reference of that membership keeps the entry in the map, so there
    // is no need to look it up.
    if let Some(entry) = held
        && entry.try_acquire()
    {
        entry.renew(user);
        return Arc::clone(entry);
    }
    let users = users.pin();
    loop {
        let inserted = users.try_insert_with(user.id, || {
            Arc::new(UserEntry {
                user: ArcSwap::from_pointee(user.clone()),
                refs: AtomicU32::new(0),
            })
        });
        let (entry, is_new) = match inserted {
            Ok(entry) => (entry, true),
            Err(entry) => (entry, false),
        };
        if entry.try_acquire() {
            if !is_new {
                entry.renew(user);
            }
            return Arc::clone(entry);
        }
        // A release is removing this entry right now: help, then retry
        // with a fresh one.
        let dead = Arc::clone(entry);
        let _ = users.remove_if(&user.id, |_, current| Arc::ptr_eq(current, &dead));
    }
}

/// Drops one reference to `entry`, removing it from the map on the last.
pub(crate) fn release(users: &Users, entry: &Arc<UserEntry>) {
    if entry.refs.fetch_sub(1, Ordering::AcqRel) != 1 {
        return;
    }
    // Zero now; mark it dead unless someone took a reference meanwhile.
    if entry
        .refs
        .compare_exchange(0, DEAD, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        let id = entry.user().id;
        let _ = users
            .pin()
            .remove_if(&id, |_, current| Arc::ptr_eq(current, entry));
    }
}

/// Merges the user of a presence update into the cached user, if there is
/// one. Presence users are often partial: only a payload with a username
/// is taken as a full profile (the rest are just an ID), so a partial one
/// never erases cached fields. Nothing is written when nothing changed;
/// returns the user before and after when something did.
pub(crate) fn merge_presence_user(
    users: &Users,
    partial: &PresenceUser,
) -> Option<(Arc<User>, Arc<User>)> {
    // discord: developers/events/gateway-events.mdx, "Presence Update":
    // only `id` is guaranteed in `user`.
    let username = partial.username.as_ref()?;
    let users = users.pin();
    let entry = users.get(&partial.id)?;
    let current = entry.user.load_full();
    let mut merged = User::clone(&current);
    merged.username = username.clone();
    if let Some(discriminator) = &partial.discriminator {
        merged.discriminator = discriminator.clone();
    }
    merged.global_name = partial.global_name.clone();
    merged.avatar = partial.avatar.clone();
    if partial.bot.is_some() {
        merged.bot = partial.bot;
    }
    if merged == *current {
        return None;
    }
    let merged = Arc::new(merged);
    entry.user.store(Arc::clone(&merged));
    Some((current, merged))
}

/// Makes `user`, a full user, the cached one, if there is one. Nothing is
/// written when nothing changed; returns the user before and after when
/// something did.
pub(crate) fn replace_known(users: &Users, user: &User) -> Option<(Arc<User>, Arc<User>)> {
    let users = users.pin();
    let entry = users.get(&user.id)?;
    let before = entry.user.load_full();
    if *before == *user {
        return None;
    }
    let after = Arc::new(user.clone());
    entry.user.store(Arc::clone(&after));
    Some((before, after))
}

/// How many changes [`Renames`] remembers.
const RENAMES: usize = 256;

/// The latest changes of users that presence updates, and `USER_UPDATE` for
/// the bot, brought. Discord sends a change of a user's name or avatar as a
/// presence update and as a member update for each guild; when the presence
/// comes first, the member update finds the new user in the cache already,
/// and this has the one it replaced. The oldest are dropped, so a bot that
/// gets no member updates keeps a bounded number.
#[derive(Debug, Default)]
pub(crate) struct Renames(parking_lot::Mutex<VecDeque<Rename>>);

/// One change: the user before and after.
#[derive(Debug)]
struct Rename {
    before: Arc<User>,
    after: Arc<User>,
}

impl Rename {
    /// Whether the change made the user what a member update says they are,
    /// as far as a presence tells.
    fn made(&self, user: &User) -> bool {
        self.after.id == user.id
            && self.after.username == user.username
            && self.after.discriminator == user.discriminator
            && self.after.global_name == user.global_name
            && self.after.avatar == user.avatar
    }
}

impl Renames {
    pub(crate) fn remember(&self, before: Arc<User>, after: Arc<User>) {
        let mut renames = self.0.lock();
        if renames.len() >= RENAMES {
            renames.pop_front();
        }
        renames.push_back(Rename { before, after });
    }

    /// The user before the change that a presence told and a member update
    /// with `user` is about to tell again.
    pub(crate) fn before(&self, user: &User) -> Option<Arc<User>> {
        let renames = self.0.lock();
        let rename = renames.iter().rev().find(|rename| rename.made(user))?;
        Some(Arc::clone(&rename.before))
    }

    /// Forgets that change and the user's earlier ones: a member update
    /// with `user` was applied.
    pub(crate) fn told(&self, user: &User) {
        let mut renames = self.0.lock();
        if let Some(last) = renames.iter().rposition(|rename| rename.made(user)) {
            let mut index = 0;
            renames.retain(|rename| {
                index += 1;
                index > last + 1 || rename.after.id != user.id
            });
        }
    }
}

/// Removes the users no membership references; returns how many. An
/// entry is marked dead before it is removed, so an `acquire` racing with
/// this starts over with a fresh entry instead of using a removed one.
pub(crate) fn sweep_unused(users: &Users) -> usize {
    let users = users.pin();
    let unused: Vec<(UserId, Arc<UserEntry>)> = users
        .iter()
        .filter(|(_, entry)| entry.refs.load(Ordering::Acquire) == 0)
        .map(|(id, entry)| (*id, Arc::clone(entry)))
        .collect();
    unused
        .into_iter()
        .filter(|(id, entry)| {
            entry
                .refs
                .compare_exchange(0, DEAD, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
                && matches!(
                    users.remove_if(id, |_, current| Arc::ptr_eq(current, entry)),
                    Ok(Some(_))
                )
        })
        .count()
}

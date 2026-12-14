//! Users, kept once for all guilds and counted by the memberships that use
//! them.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use arc_swap::ArcSwap;
use rda_model::gateway::PresenceUser;
use rda_model::id::UserId;
use rda_model::user::User;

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

    /// An entry outside the map, for looking at a member before deciding
    /// whether to cache it.
    pub(crate) fn detached(user: &User) -> Arc<Self> {
        Arc::new(Self {
            user: ArcSwap::from_pointee(user.clone()),
            refs: AtomicU32::new(0),
        })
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
pub(crate) type Users = papaya::HashMap<UserId, Arc<UserEntry>>;

/// The entry for `user`, with one more reference, created if needed; the
/// cached user object becomes `user`.
pub(crate) fn acquire(users: &Users, user: &User) -> Arc<UserEntry> {
    let users = users.pin();
    loop {
        let entry = users.get_or_insert_with(user.id, || {
            Arc::new(UserEntry {
                user: ArcSwap::from_pointee(user.clone()),
                refs: AtomicU32::new(0),
            })
        });
        if entry.try_acquire() {
            // Member payloads carry full users, so replacing is not a
            // downgrade.
            if **entry.user.load() != *user {
                entry.user.store(Arc::new(user.clone()));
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
/// never erases cached fields. Nothing is written when nothing changed.
pub(crate) fn merge_presence_user(users: &Users, partial: &PresenceUser) {
    // discord: developers/events/gateway-events.mdx, "Presence Update":
    // only `id` is guaranteed in `user`.
    let Some(username) = &partial.username else {
        return;
    };
    let users = users.pin();
    let Some(entry) = users.get(&partial.id) else {
        return;
    };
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
    if merged != *current {
        entry.user.store(Arc::new(merged));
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

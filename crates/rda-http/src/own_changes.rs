//! The changes to roles and permissions a client made itself a moment ago.
//!
//! A cache hears of them only when the gateway event arrives, a little after
//! the answer to the request. A check against the cache in between works
//! with the old permissions.

use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rda_base::time::Mono;
use rda_model::id::{ChannelId, GuildId, UserId};

use crate::route::{Major, Method, Route};

/// How long after a change the cache may still be behind.
const WINDOW: Duration = Duration::from_secs(5);
/// How many changes are remembered; with more, the oldest goes.
const MAX_REMEMBERED: usize = 64;

/// What a request changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum OwnChange {
    /// The roles of a server, or the order of its channels.
    Guild(GuildId),
    /// A channel, or one of its overwrites.
    Channel(ChannelId),
    /// The roles of a member.
    Member(GuildId, UserId),
}

impl OwnChange {
    /// What a successful request on `route` may have changed.
    fn of(route: &Route) -> Option<Self> {
        if route.method() == Method::Get {
            return None;
        }
        match (route.major(), route.template()) {
            (
                Major::Channel(channel),
                "/channels/{channel_id}" | "/channels/{channel_id}/permissions/{overwrite_id}",
            ) => ChannelId::new(channel).map(Self::Channel),
            (Major::Guild(guild), template) => {
                let guild = GuildId::new(guild)?;
                let rest = template.strip_prefix("/guilds/{guild_id}/")?;
                if rest.starts_with("roles") || rest == "channels" {
                    Some(Self::Guild(guild))
                } else if rest.starts_with("members/{user_id}") {
                    let user = route.path().split('/').nth(4)?.parse().ok()?;
                    Some(Self::Member(guild, UserId::new(user)?))
                } else {
                    None
                }
            }
            _ => None,
        }
    }
}

/// The latest [`OwnChange`]s, the oldest first.
#[derive(Default)]
pub(crate) struct OwnChanges(Mutex<VecDeque<(OwnChange, Mono)>>);

impl OwnChanges {
    fn lock(&self) -> MutexGuard<'_, VecDeque<(OwnChange, Mono)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes what a successful request on `route` changed.
    pub(crate) fn note(&self, route: &Route, now: Mono) {
        let Some(change) = OwnChange::of(route) else {
            return;
        };
        let mut changes = self.lock();
        changes.retain(|(known, _)| *known != change);
        if changes.len() >= MAX_REMEMBERED {
            changes.pop_front();
        }
        changes.push_back((change, now));
    }

    /// The changes that a cache may not know yet.
    pub(crate) fn recent(&self, now: Mono) -> Vec<OwnChange> {
        let mut changes = self.lock();
        changes.retain(|(_, at)| now.saturating_duration_since(*at) < WINDOW);
        changes.iter().map(|(change, _)| *change).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_to_permissions_are_known_for_a_moment() {
        let changes = OwnChanges::default();
        let at = |seconds: u64| Mono::from_nanos(seconds * 1_000_000_000);
        let note = |method, path: &str, now| {
            changes.note(&Route::recognize(method, path).unwrap(), now);
        };
        note(Method::Get, "/channels/7", at(1));
        note(Method::Post, "/channels/7/messages", at(1));
        note(Method::Put, "/guilds/3/bans/4", at(1));
        assert!(changes.recent(at(1)).is_empty());

        note(Method::Put, "/channels/7/permissions/3", at(1));
        note(Method::Patch, "/guilds/3/roles/9", at(2));
        note(Method::Put, "/guilds/3/members/5/roles/9", at(3));
        let guild = GuildId::new(3).unwrap();
        let (channel, role, member) = (
            OwnChange::Channel(ChannelId::new(7).unwrap()),
            OwnChange::Guild(guild),
            OwnChange::Member(guild, UserId::new(5).unwrap()),
        );
        assert_eq!(changes.recent(at(4)), [channel, role, member]);
        assert_eq!(changes.recent(at(6)), [role, member]);
        note(Method::Patch, "/guilds/3/roles/9", at(7));
        assert_eq!(changes.recent(at(7)), [member, role]);
        assert!(changes.recent(at(60)).is_empty());
    }
}

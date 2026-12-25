//! The DM channels a client has opened, by user.
//!
//! A message to a user goes to the DM channel the bot has with them, whose
//! ID only a [`create_dm`](crate::client::Api::create_dm) request tells.
//! The ID never changes, so one request per user is enough. Discord also
//! limits bots that open many DMs quickly. [`DmChannels`] remembers the
//! channels; `UserId::send` of the `rda` crate uses it.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Mutex, MutexGuard, PoisonError};

use rda_model::id::{ChannelId, UserId};

/// The most DM channels remembered; about 500 KB of memory when full.
const MAX_REMEMBERED: usize = 10_000;

/// The DM channels a client remembers, from
/// [`Http::dm_channels`](crate::client::Http::dm_channels).
///
/// It holds the last 10,000 channels in memory and forgets the oldest one
/// when another comes in. Group DMs do not belong here: they have several
/// users.
///
/// # Examples
///
/// Opening a DM by hand, only when the channel is not known yet:
///
/// ```no_run
/// use rda_http::api::CreatePrivateChannelRequest;
/// use rda_http::client::Http;
/// use rda_http::error::HttpError;
/// use rda_model::channel::DmChannel;
/// use rda_model::id::{ChannelId, UserId};
///
/// async fn dm_channel(http: &Http, user: UserId) -> Result<Option<ChannelId>, HttpError> {
///     if let Some(channel) = http.dm_channels().get(user) {
///         return Ok(Some(channel));
///     }
///     let body = CreatePrivateChannelRequest::new().recipient_id(user);
///     let DmChannel::Dm(dm) = http.api().create_dm(body).await? else {
///         return Ok(None);
///     };
///     http.dm_channels().insert(user, dm.id);
///     Ok(Some(dm.id))
/// }
/// ```
#[derive(Default)]
pub struct DmChannels(Mutex<Remembered>);

#[derive(Default)]
struct Remembered {
    channels: HashMap<UserId, ChannelId>,
    /// The users of `channels`, the oldest first.
    order: VecDeque<UserId>,
}

impl DmChannels {
    fn lock(&self) -> MutexGuard<'_, Remembered> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The DM channel with `user`, if it is remembered.
    pub fn get(&self, user: UserId) -> Option<ChannelId> {
        self.lock().channels.get(&user).copied()
    }

    /// Remembers `channel` as the DM channel with `user`, in place of the
    /// one remembered before.
    pub fn insert(&self, user: UserId, channel: ChannelId) {
        let mut remembered = self.lock();
        if remembered.channels.insert(user, channel).is_some() {
            return;
        }
        remembered.order.push_back(user);
        if remembered.order.len() > MAX_REMEMBERED
            && let Some(oldest) = remembered.order.pop_front()
        {
            remembered.channels.remove(&oldest);
        }
    }

    /// Forgets the DM channel with `user` and returns it, for example after
    /// Discord answered that the channel is unknown (error 10003).
    pub fn remove(&self, user: UserId) -> Option<ChannelId> {
        let mut remembered = self.lock();
        let channel = remembered.channels.remove(&user)?;
        remembered.order.retain(|known| *known != user);
        Some(channel)
    }
}

impl fmt::Debug for DmChannels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DmChannels")
            .field("remembered", &self.lock().channels.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: u64) -> UserId {
        UserId::new(id).unwrap()
    }

    fn channel(id: u64) -> ChannelId {
        ChannelId::new(id).unwrap()
    }

    #[test]
    fn channels_are_remembered_replaced_and_forgotten() {
        let known = DmChannels::default();
        assert_eq!(known.get(user(1)), None);
        known.insert(user(1), channel(10));
        known.insert(user(1), channel(11));
        assert_eq!(known.get(user(1)), Some(channel(11)));
        assert_eq!(known.remove(user(1)), Some(channel(11)));
        assert_eq!(known.remove(user(1)), None);
        assert!(known.lock().order.is_empty());
    }

    #[test]
    fn the_oldest_channel_makes_room() {
        let known = DmChannels::default();
        let last = MAX_REMEMBERED as u64 + 1;
        for id in 1..=last {
            known.insert(user(id), channel(id));
        }
        assert_eq!(known.get(user(1)), None);
        assert_eq!(known.get(user(2)), Some(channel(2)));
        assert_eq!(known.get(user(last)), Some(channel(last)));
        assert_eq!(known.lock().channels.len(), MAX_REMEMBERED);
    }
}

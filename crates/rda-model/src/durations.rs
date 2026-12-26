//! Fields that are lengths of time, as a [`Duration`]: slowmode, how long an
//! invite or a token lasts, a timeout and how long to wait.

use std::time::Duration;

use crate::channel::{CreatedThread, Thread};
use crate::gateway::{InviteCreate, ThreadCreate};
use crate::guild::{GuildChannel, GuildTemplateChannel, IntegrationExpireGracePeriodType};
use crate::interaction::ResolvedChannel;
use crate::invite::{FriendInvite, GroupDmInvite, GuildInvite};
use crate::message::SearchIndexNotReady;
use crate::oauth::{ProvisionalToken, TokenResponse};
use crate::user::UserCommunicationDisabledActionMetadata;

/// `seconds` as a length of time; `None` for 0, which stands for no limit in
/// all of these fields, and for a negative number.
fn length(seconds: i64) -> Option<Duration> {
    let seconds = u64::try_from(seconds).ok().filter(|seconds| *seconds > 0)?;
    Some(Duration::from_secs(seconds))
}

macro_rules! slowmode {
    ($($type:ident),+) => {$(
        impl $type {
            /// How long a member waits between two messages here
            /// ([`rate_limit_per_user`](Self::rate_limit_per_user)); `None`
            /// without slowmode.
            pub fn slowmode(&self) -> Option<Duration> {
                self.rate_limit_per_user.and_then(length)
            }
        }
    )+};
}

slowmode!(
    CreatedThread,
    GuildChannel,
    ResolvedChannel,
    Thread,
    ThreadCreate
);

impl GuildTemplateChannel {
    /// How long a member waits between two messages in the channel
    /// ([`rate_limit_per_user`](Self::rate_limit_per_user)); `None` without
    /// slowmode.
    pub fn slowmode(&self) -> Option<Duration> {
        length(self.rate_limit_per_user)
    }
}

macro_rules! thread_slowmode {
    ($($type:ident),+) => {$(
        impl $type {
            /// The slowmode a new thread in this channel starts with
            /// ([`default_thread_rate_limit_per_user`](Self::default_thread_rate_limit_per_user));
            /// `None` when it starts without one.
            pub fn thread_slowmode(&self) -> Option<Duration> {
                self.default_thread_rate_limit_per_user.and_then(length)
            }
        }
    )+};
}

thread_slowmode!(GuildChannel, GuildTemplateChannel);

macro_rules! lifetime {
    ($($type:ident),+) => {$(
        impl $type {
            /// How long the invite works after it was created
            /// ([`max_age`](Self::max_age)). `None` when it never expires,
            /// and also when Discord left `max_age` out, as it does for an
            /// invite fetched by its code:
            /// [`expires_at`](Self::expires_at) tells those apart.
            pub fn lifetime(&self) -> Option<Duration> {
                self.max_age.and_then(length)
            }
        }
    )+};
}

lifetime!(FriendInvite, GroupDmInvite, GuildInvite);

impl InviteCreate {
    /// How long the invite works after it was created
    /// ([`max_age`](Self::max_age)); `None` when it never expires.
    pub fn lifetime(&self) -> Option<Duration> {
        length(self.max_age)
    }
}

impl TokenResponse {
    /// How long the access token works, counted from the response
    /// ([`expires_in`](Self::expires_in)).
    pub fn lifetime(&self) -> Duration {
        Duration::from_secs(self.expires_in)
    }
}

impl ProvisionalToken {
    /// How long the access token works, counted from the response
    /// ([`expires_in`](Self::expires_in)).
    pub fn lifetime(&self) -> Duration {
        Duration::from_secs(u64::try_from(self.expires_in).unwrap_or(0))
    }
}

impl IntegrationExpireGracePeriodType {
    /// How long a member keeps the subscriber role after their
    /// subscription ended.
    ///
    /// ```
    /// use rda_model::guild::IntegrationExpireGracePeriodType;
    ///
    /// let grace = IntegrationExpireGracePeriodType::ThreeDays.duration();
    /// assert_eq!(grace.as_secs(), 3 * 24 * 60 * 60);
    /// ```
    pub fn duration(self) -> Duration {
        let days = u64::try_from(self.value()).unwrap_or(0);
        Duration::from_secs(days.saturating_mul(24 * 60 * 60))
    }
}

impl UserCommunicationDisabledActionMetadata {
    /// How long the member is timed out
    /// ([`duration_seconds`](Self::duration_seconds)).
    pub fn duration(&self) -> Duration {
        Duration::from_secs(u64::try_from(self.duration_seconds).unwrap_or(0))
    }
}

impl SearchIndexNotReady {
    /// How long to wait before the next try
    /// ([`retry_after`](Self::retry_after)); zero when Discord only asks for
    /// a short pause.
    pub fn wait(&self) -> Duration {
        Duration::from_secs(u64::try_from(self.retry_after).unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn slowmode_is_a_length_of_time() {
        let channel = |fields: serde_json::Value| -> GuildChannel {
            let mut channel = json!({"id": "1", "type": 0, "guild_id": "2", "name": "a"});
            let all = channel.as_object_mut().unwrap();
            all.extend(fields.as_object().unwrap().clone());
            serde_json::from_value(channel).unwrap()
        };
        let slow = channel(json!({
            "rate_limit_per_user": 90, "default_thread_rate_limit_per_user": 5
        }));
        assert_eq!(slow.slowmode(), Some(Duration::from_secs(90)));
        assert_eq!(slow.thread_slowmode(), Some(Duration::from_secs(5)));
        // 0 and a missing field both mean that there is no slowmode.
        assert_eq!(channel(json!({"rate_limit_per_user": 0})).slowmode(), None);
        assert_eq!(channel(json!({})).slowmode(), None);
        assert_eq!(channel(json!({})).thread_slowmode(), None);
    }

    #[test]
    fn the_age_of_an_invite_is_a_length_of_time() {
        let invite = |max_age: i64| -> InviteCreate {
            let invite = json!({
                "channel_id": "1", "guild_id": "2", "code": "abc", "max_age": max_age,
                "created_at": "2026-01-02T03:04:05+00:00", "max_uses": 0, "uses": 0,
                "temporary": false, "expires_at": null
            });
            serde_json::from_value(invite).unwrap()
        };
        assert_eq!(invite(3600).lifetime(), Some(Duration::from_secs(3600)));
        assert_eq!(invite(0).lifetime(), None);
    }

    #[test]
    fn tokens_timeouts_and_waits_are_lengths_of_time() {
        let token: TokenResponse = serde_json::from_value(json!({
            "access_token": "a", "token_type": "Bearer", "expires_in": 604_800, "scope": ""
        }))
        .unwrap();
        assert_eq!(token.lifetime(), Duration::from_secs(604_800));
        let timeout: UserCommunicationDisabledActionMetadata =
            serde_json::from_value(json!({"duration_seconds": 60})).unwrap();
        assert_eq!(timeout.duration(), Duration::from_secs(60));
        let index: SearchIndexNotReady = serde_json::from_value(json!({
            "code": 110_000, "documents_indexed": 0, "message": "", "retry_after": 2
        }))
        .unwrap();
        assert_eq!(index.wait(), Duration::from_secs(2));
    }
}

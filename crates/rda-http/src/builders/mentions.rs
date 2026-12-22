//! [`AllowedMentions`]: who a message may ping.

use rda_model::id::{RoleId, UserId};
use rda_model::message::AllowedMentionType;

use crate::api::MessageAllowedMentionsRequest;

/// The most users, and the most roles, a message may list to ping.
// discord: developers/resources/message.mdx, "Allowed Mentions Structure".
pub(crate) const MAX_LISTED: usize = 100;

/// Who a message may ping: the users, roles and `@everyone`/`@here`
/// mentions in its text that notify someone.
///
/// A mention only pings when it is in the message's text *and* allowed
/// here; mentions that are not allowed still show as mentions. RDA's
/// replies allow [`none`](Self::none) unless they choose otherwise (see
/// [`Reply::ping`](crate::builders::Reply::ping) and
/// [`Reply::mentions`](crate::builders::Reply::mentions)).
///
/// For users and for roles, either every mention pings
/// ([`all_users`](Self::all_users), [`all_roles`](Self::all_roles)) or
/// only the listed ones ([`users`](Self::users), [`roles`](Self::roles));
/// the later call wins. Discord takes at most 100 IDs of each kind;
/// [`Reply::validate`](crate::builders::Reply::validate) checks it.
///
/// # Examples
///
/// ```
/// use rda_http::builders::AllowedMentions;
/// use rda_model::id::UserId;
///
/// let winner = UserId::new(80351110224678912).unwrap();
/// // Only the winner is pinged, whoever else the text mentions.
/// let mentions = AllowedMentions::none().users([winner]);
/// # let _ = mentions;
/// ```
// discord: developers/resources/message.mdx, "Allowed Mentions Object":
// `parse` (users, roles, everyone), `users`/`roles` (max 100 each),
// `replied_user` (default false); `parse` and the matching list exclude
// each other.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[must_use]
pub struct AllowedMentions {
    users: Targets<UserId>,
    roles: Targets<RoleId>,
    everyone: bool,
    replied_user: bool,
}

/// Which mentions of one kind ping.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Targets<T> {
    #[default]
    None,
    All,
    Only(Vec<T>),
}

impl AllowedMentions {
    /// Pings nobody: no user, no role, no `@everyone`, not the author of
    /// a replied-to message.
    pub fn none() -> Self {
        Self::default()
    }

    /// Pings every mention in the text: users, roles and
    /// `@everyone`/`@here` (Discord's behavior without allowed mentions).
    /// The author of a replied-to message is not pinged unless
    /// [`replied_user`](Self::replied_user) is added.
    pub fn all() -> Self {
        Self::none().all_users().all_roles().everyone()
    }

    /// Lets every user mention in the text ping.
    pub fn all_users(mut self) -> Self {
        self.users = Targets::All;
        self
    }

    /// Lets only the mentions of `users` ping (and adds them to users
    /// allowed before by this method).
    pub fn users(mut self, users: impl IntoIterator<Item = UserId>) -> Self {
        let mut list = match self.users {
            Targets::Only(list) => list,
            Targets::None | Targets::All => Vec::new(),
        };
        for user in users {
            if !list.contains(&user) {
                list.push(user);
            }
        }
        self.users = Targets::Only(list);
        self
    }

    /// Lets every role mention in the text ping.
    pub fn all_roles(mut self) -> Self {
        self.roles = Targets::All;
        self
    }

    /// Lets only the mentions of `roles` ping (and adds them to roles
    /// allowed before by this method).
    pub fn roles(mut self, roles: impl IntoIterator<Item = RoleId>) -> Self {
        let mut list = match self.roles {
            Targets::Only(list) => list,
            Targets::None | Targets::All => Vec::new(),
        };
        for role in roles {
            if !list.contains(&role) {
                list.push(role);
            }
        }
        self.roles = Targets::Only(list);
        self
    }

    /// Lets `@everyone` and `@here` in the text ping.
    pub fn everyone(self) -> Self {
        self.everyone_if(true)
    }

    /// Lets `@everyone` and `@here` in the text ping if `condition` is
    /// true and keeps them silent if it is false, undoing an earlier
    /// [`everyone`](Self::everyone). Use it for announcements where
    /// pinging everyone is a setting.
    pub fn everyone_if(mut self, condition: bool) -> Self {
        self.everyone = condition;
        self
    }

    /// Pings the author of the message this one replies to.
    pub fn replied_user(self) -> Self {
        self.replied_user_if(true)
    }

    /// Pings the author of the message this one replies to if `condition`
    /// is true and leaves them unpinged if it is false, undoing an earlier
    /// [`replied_user`](Self::replied_user).
    pub fn replied_user_if(mut self, condition: bool) -> Self {
        self.replied_user = condition;
        self
    }

    /// How many users and how many roles are listed by ID.
    pub(crate) fn listed(&self) -> (usize, usize) {
        fn count<T>(targets: &Targets<T>) -> usize {
            match targets {
                Targets::Only(list) => list.len(),
                Targets::None | Targets::All => 0,
            }
        }
        (count(&self.users), count(&self.roles))
    }

    /// Whether this pings nobody at all.
    pub fn is_none(&self) -> bool {
        *self == Self::none()
    }
}

impl From<AllowedMentions> for MessageAllowedMentionsRequest {
    fn from(mentions: AllowedMentions) -> Self {
        let mut parse = Vec::new();
        let mut request = Self::new();
        match mentions.users {
            Targets::None => {}
            Targets::All => parse.push(Some(AllowedMentionType::Users)),
            Targets::Only(users) => {
                request = request.users(users.into_iter().map(Some));
            }
        }
        match mentions.roles {
            Targets::None => {}
            Targets::All => parse.push(Some(AllowedMentionType::Roles)),
            Targets::Only(roles) => request = request.roles(roles.into_iter().map(Some)),
        }
        if mentions.everyone {
            parse.push(Some(AllowedMentionType::Everyone));
        }
        if mentions.replied_user {
            request = request.replied_user(true);
        }
        request.parse(parse)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(mentions: AllowedMentions) -> String {
        serde_json::to_string(&MessageAllowedMentionsRequest::from(mentions)).unwrap()
    }

    #[test]
    fn none_parses_nothing() {
        assert_eq!(json(AllowedMentions::none()), r#"{"parse":[]}"#);
        assert!(AllowedMentions::none().is_none());
    }

    #[test]
    fn flag_setters_with_a_condition_match_the_plain_ones() {
        assert_eq!(
            AllowedMentions::none()
                .everyone_if(true)
                .replied_user_if(true),
            AllowedMentions::none().everyone().replied_user()
        );
        let off = AllowedMentions::none()
            .everyone()
            .replied_user()
            .everyone_if(false)
            .replied_user_if(false);
        assert!(off.is_none());
        assert_eq!(json(off), r#"{"parse":[]}"#);
    }

    #[test]
    fn all_parses_every_kind() {
        assert_eq!(
            json(AllowedMentions::all()),
            r#"{"parse":["users","roles","everyone"]}"#
        );
    }

    #[test]
    fn listed_ids_replace_parsing_their_kind() {
        let user = UserId::new(1).unwrap();
        let role = RoleId::new(2).unwrap();
        let mentions = AllowedMentions::all()
            .users([user, user])
            .roles([role])
            .replied_user();
        assert_eq!(
            json(mentions),
            r#"{"parse":["everyone"],"replied_user":true,"roles":["2"],"users":["1"]}"#
        );
    }
}

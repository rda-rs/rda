//! Ready-made checks: commands only members with a certain role may use.
//!
//! [`requires_role`] lets members with one role through, [`any_role`]
//! members with at least one of several roles. They work everywhere a
//! check does, for slash and prefix uses alike:
//!
//! - in `#[command]` and `#[group]` as `check = requires_role(MODERATOR)`
//!   or `check = any_role(MODERATOR, ADMIN)`, also inside
//!   `check = all(..)` and `check = any(..)`;
//! - on [`CommandBuilder`](super::builder::CommandBuilder) and
//!   [`GroupBuilder`](super::builder::GroupBuilder) with
//!   `.requires_role(..)` and `.any_role(..)`;
//! - for a whole plugin, a scope or the client as command middleware:
//!   `app.middleware(requires_role(MODERATOR))`;
//! - in your own checks, with [`RoleCheck::check`].
//!
//! ```no_run
//! use rda::prelude::*;
//!
//! const MODERATOR: RoleId = RoleId::new(80351110224678912).unwrap();
//! const ADMIN: RoleId = RoleId::new(80351110224678913).unwrap();
//!
//! /// Warns a member
//! #[command(prefix, guild_only, check = any_role(MODERATOR, ADMIN))]
//! async fn warn(ctx: Ctx, user: UserId) -> Result {
//!     ctx.reply(format!("Warned <@{user}>.")).await?;
//!     Ok(())
//! }
//! # let _ = warn;
//! ```
//!
//! # Where the roles come from
//!
//! The member's roles are the ones Discord sends with the use: the
//! interaction's member for a slash command, the message's member for a
//! prefix command. They are current as of the use; no cache and no
//! request are needed.
//!
//! # Outside servers
//!
//! Roles exist only in servers. A use in a DM (or a group DM of a
//! user-installed command) has no member, so a role check refuses it with
//! the user error "This only works in a server." (key `rda-guild-only`).
//! Make such commands `guild_only` as well, so that Discord hides the slash
//! command in DMs and the reason is clear from the start.
//!
//! # Administrators
//!
//! A role check looks at roles only: a member with the Administrator
//! permission but without the role is refused too. Combine it with your
//! own check in `any(..)` to let administrators through, or use
//! `user_permissions` where a permission, not a role, is what matters.
//!
//! # The answer
//!
//! A refused member gets the user error "You don't have the role needed
//! to use this." ([`any_role`] with several roles: "You don't have any of
//! the roles that can use this."), key `rda-missing-role` with the
//! variable `$count`, the number of roles that would have been accepted.
//! The roles are not named, so the answer never mentions (and pings) a
//! role.

use std::fmt;
use std::sync::Arc;

use rda_model::id::RoleId;

use super::ctx::{Ctx, GUILD_ONLY};
use crate::error::{Error, Result};
use crate::messages::{self, Value};
use crate::middleware::{Middleware, Next, point};

/// A check that lets members with one of its roles through. Made by
/// [`requires_role`] and [`any_role`]; see the [module docs](self).
///
/// Cheap to clone: clones share the role list.
#[derive(Clone, PartialEq, Eq)]
pub struct RoleCheck {
    roles: Arc<[RoleId]>,
}

impl fmt::Debug for RoleCheck {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoleCheck")
            .field("roles", &self.roles)
            .finish()
    }
}

/// A check that passes for members with the role `role`.
///
/// # Examples
///
/// ```
/// use rda::interaction::checks::requires_role;
/// use rda::model::id::RoleId;
///
/// let check = requires_role(RoleId::new(30).unwrap());
/// assert_eq!(check.roles(), [RoleId::new(30).unwrap()]);
/// ```
pub fn requires_role(role: RoleId) -> RoleCheck {
    RoleCheck {
        roles: Arc::from([role]),
    }
}

/// A check that passes for members with at least one of `roles`.
///
/// An empty list lets nobody through: there is no role to have.
///
/// # Examples
///
/// ```
/// use rda::interaction::checks::any_role;
/// use rda::model::id::RoleId;
///
/// let moderators = any_role([RoleId::new(30).unwrap(), RoleId::new(31).unwrap()]);
/// assert_eq!(moderators.roles().len(), 2);
/// ```
pub fn any_role(roles: impl IntoIterator<Item = RoleId>) -> RoleCheck {
    RoleCheck {
        roles: roles.into_iter().collect(),
    }
}

impl RoleCheck {
    /// The roles that are accepted; one of them is enough.
    pub fn roles(&self) -> &[RoleId] {
        &self.roles
    }

    /// Whether `roles`, a member's roles, include one of the accepted
    /// ones.
    pub fn accepts(&self, roles: &[RoleId]) -> bool {
        self.roles.iter().any(|role| roles.contains(role))
    }

    /// Checks the member who used the command.
    ///
    /// # Errors
    ///
    /// The user error "This only works in a server." outside a server,
    /// and the `rda-missing-role` user error for a member without any of
    /// the roles (see the [module docs](self)).
    pub fn check(&self, ctx: &Ctx) -> Result {
        let Some(member) = ctx.member() else {
            return Err(Error::user_text(messages::GUILD_ONLY, GUILD_ONLY));
        };
        if self.accepts(&member.member.roles) {
            Ok(())
        } else {
            Err(missing_role(self.roles.len()))
        }
    }

    /// The check as a function for `CommandBuilder::check`.
    pub(crate) fn into_fn(
        self,
    ) -> impl Fn(Ctx) -> std::future::Ready<Result>
    + Clone
    + rda_base::rt::MaybeSend
    + rda_base::rt::MaybeSync
    + 'static {
        move |ctx: Ctx| std::future::ready(self.check(&ctx))
    }
}

/// The user error for a member without any of `count` accepted roles.
fn missing_role(count: usize) -> Error {
    let english = if count == 1 {
        "You don't have the role needed to use this."
    } else {
        "You don't have any of the roles that can use this."
    };
    let count = u64::try_from(count).unwrap_or(u64::MAX);
    Error::user_text_with(
        messages::MISSING_ROLE,
        english,
        vec![("count", Value::Number(count))],
    )
}

/// Refuses command uses by members without one of the roles, before the
/// handler and the command's own checks run. As middleware it covers
/// command uses only: autocomplete requests and component clicks pass,
/// unlike a `check = ..` key, which also withholds suggestions.
impl Middleware<point::Command> for RoleCheck {
    async fn call(&self, ctx: Ctx, next: Next<point::Command>) -> Result {
        self.check(&ctx)?;
        next.run(ctx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn role(id: u64) -> RoleId {
        RoleId::new(id).unwrap()
    }

    #[test]
    fn one_accepted_role_is_enough() {
        let check = any_role([role(1), role(2)]);
        assert!(check.accepts(&[role(5), role(2)]));
        assert!(!check.accepts(&[role(5)]));
        assert!(!check.accepts(&[]));
        assert!(!any_role([]).accepts(&[role(1)]));
        assert!(requires_role(role(1)).accepts(&[role(1)]));
    }

    #[test]
    fn the_refusal_counts_the_roles() {
        let one = missing_role(1);
        assert!(one.is_user());
        assert_eq!(
            one.user_message(),
            Some("You don't have the role needed to use this.")
        );
        assert_eq!(
            missing_role(3).user_message(),
            Some("You don't have any of the roles that can use this.")
        );
    }
}

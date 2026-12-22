//! Who may use an invite: [`invite_users`] reads and changes the list.

use rda_base::rt::BoxFuture;
use rda_http::api::{BulkAddInviteTargetUsersRequest, BulkRemoveInviteTargetUsersRequest};
use rda_http::client::Http;
use rda_model::id::UserId;
use rda_model::invite::TargetUsersJobStatus;

use super::AsHttp;
use super::invites::invite_code;
use crate::error::{Error, Result};

// discord: developers/resources/invite.mdx, "Bulk-Add Target Users" and
// "Bulk-Delete Target Users": at most 1000 users per request.
const BATCH: usize = 1000;

/// The users who may see and accept `invite`, given as its code or link.
/// Make such an invite with
/// [`CreateInvite::only_users`](super::CreateInvite::only_users).
///
/// The bot must have made the invite or have the Manage Guild permission;
/// for [`fetch`](InviteUsers::fetch) and [`progress`](InviteUsers::progress)
/// View Audit Log is enough too.
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
/// use rda::ext::invite_users;
///
/// let guests = invite_users(&ctx, "https://discord.gg/abc123");
/// guests.add([ctx.user_id()]).await?;
/// println!("{} users can join", guests.fetch().await?.len());
/// # Ok(()) }
/// ```
// discord: developers/resources/invite.mdx, "Get Target Users" and the
// sections after it (the inviter, MANAGE_GUILD; VIEW_AUDIT_LOG to read).
pub fn invite_users(via: &impl AsHttp, invite: impl Into<String>) -> InviteUsers {
    InviteUsers {
        http: via.as_http().clone(),
        invite: invite.into(),
    }
}

/// The users who may see and accept an invite, from [`invite_users`].
///
/// Every method fails with a user error, before anything is sent, when the
/// invite is neither a code nor a link.
#[derive(Clone, Debug)]
pub struct InviteUsers {
    http: Http,
    invite: String,
}

impl InviteUsers {
    /// Everyone on the list.
    ///
    /// # Errors
    ///
    /// When Discord rejects the request or answers with something other
    /// than a list of user IDs.
    pub fn fetch(&self) -> BoxFuture<'static, Result<Vec<UserId>>> {
        let Self { http, invite } = self.clone();
        Box::pin(async move {
            let code = invite_code(&invite)?;
            let response = http.api().get_invite_target_users(code.as_str()).await?;
            parse(&String::from_utf8_lossy(response.bytes()))
        })
    }

    /// Adds users to the list, in requests of 1000.
    ///
    /// # Errors
    ///
    /// When Discord rejects a request; the ones before it stay done.
    pub fn add(&self, users: impl IntoIterator<Item = UserId>) -> BoxFuture<'static, Result> {
        let Self { http, invite } = self.clone();
        let users: Vec<_> = users.into_iter().collect();
        Box::pin(async move {
            let code = invite_code(&invite)?;
            for batch in users.chunks(BATCH) {
                let body = BulkAddInviteTargetUsersRequest::new(batch.iter().map(|id| id.cast()));
                http.api()
                    .bulk_add_invite_target_users(code.as_str(), body)
                    .await?;
            }
            Ok(())
        })
    }

    /// Takes users off the list, in requests of 1000.
    ///
    /// # Errors
    ///
    /// When Discord rejects a request; the ones before it stay done.
    pub fn remove(&self, users: impl IntoIterator<Item = UserId>) -> BoxFuture<'static, Result> {
        let Self { http, invite } = self.clone();
        let users: Vec<_> = users.into_iter().collect();
        Box::pin(async move {
            let code = invite_code(&invite)?;
            for batch in users.chunks(BATCH) {
                let body =
                    BulkRemoveInviteTargetUsersRequest::new(batch.iter().map(|id| id.cast()));
                http.api()
                    .bulk_remove_invite_target_users(code.as_str(), body)
                    .await?;
            }
            Ok(())
        })
    }

    /// Replaces the whole list. Discord works through it after answering;
    /// see [`progress`](Self::progress).
    ///
    /// # Errors
    ///
    /// A user error for an empty list; otherwise when Discord rejects it,
    /// for example for IDs that belong to no user.
    pub fn replace(&self, users: impl IntoIterator<Item = UserId>) -> BoxFuture<'static, Result> {
        let Self { http, invite } = self.clone();
        let users: Vec<_> = users.into_iter().collect();
        Box::pin(async move {
            let code = invite_code(&invite)?;
            if users.is_empty() {
                return Err(Error::user(
                    "Name at least one user, or delete the invite to keep everyone out.",
                ));
            }
            http.api()
                .update_invite_target_users(code.as_str(), users)
                .await?;
            Ok(())
        })
    }

    /// How far Discord is with the last [`replace`](Self::replace).
    ///
    /// # Errors
    ///
    /// When Discord rejects the request.
    pub fn progress(&self) -> BoxFuture<'static, Result<TargetUsersJobStatus>> {
        let Self { http, invite } = self.clone();
        Box::pin(async move {
            let code = invite_code(&invite)?;
            Ok(http
                .api()
                .get_invite_target_users_job_status(code.as_str())
                .await?)
        })
    }
}

/// Reads Discord's CSV: the header `user_id`, then one ID per line.
fn parse(csv: &str) -> Result<Vec<UserId>> {
    csv.lines()
        .map(|line| line.trim().trim_matches('"'))
        .filter(|line| !line.is_empty() && *line != "user_id")
        .map(|line| {
            line.parse().map_err(|_| {
                Error::internal("Discord's list of an invite's users holds something else than IDs")
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_csv_is_read_with_any_line_ends() {
        let ids = |csv: &str| -> Vec<u64> {
            let users = parse(csv).unwrap();
            users.into_iter().map(|id| id.get()).collect()
        };
        assert_eq!(ids("user_id\n1\n22\n"), [1, 22]);
        assert_eq!(ids("user_id\r\n\"1\"\r\n22"), [1, 22]);
        assert!(ids("user_id\n").is_empty());
        assert!(parse("user_id\nsam\n").is_err());
    }
}

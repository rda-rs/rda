//! Pushing users' values again on a schedule: a cluster task that
//! enqueues one job per user.

use std::future::Future;
use std::sync::Arc;

use rda_base::rt::BoxFuture;
use rda_http::error::HttpError;
use rda_model::id::UserId;

use super::{LinkedRoles, RoleMetadata};
use crate::error::Result;
use crate::jobs::{GiveUp, JobCtx, JobHandler, Jobs};
use crate::oauth::OAuthError;
use crate::tasks::{TaskCtx, TaskOptions, Tasks};

/// The name [`PushJob`] is saved under. A bot has one [`LinkedRoles`]
/// whose push job is registered.
pub const PUSH_JOB: &str = "rda.linked-roles.push";

/// The job that pushes one user's values again ([`LinkedRoles::push`]);
/// made by [`LinkedRoles::push_job`]. Its payload is the user's ID.
///
/// A user who has to verify again (their token is gone or Discord
/// refused it) or whose token lacks `role_connections.write` is given up
/// on at once instead of retried, since retrying cannot help; other
/// errors are retried as jobs are.
pub struct PushJob<T: RoleMetadata> {
    linked: LinkedRoles<T>,
}

impl<T: RoleMetadata + Send + Sync> JobHandler for PushJob<T> {
    type Payload = UserId;
    const NAME: &'static str = PUSH_JOB;

    fn run(&self, _ctx: JobCtx, user: UserId) -> BoxFuture<'static, Result> {
        let linked = self.linked.clone();
        Box::pin(async move {
            match linked.push(user).await {
                Ok(_) => Ok(()),
                Err(error) if is_final(&error) => Err(GiveUp::new(format!(
                    "cannot push the values of user {user}: {error}"
                ))
                .into()),
                Err(error) => Err(error),
            }
        })
    }
}

/// Whether a push failed in a way another attempt cannot fix.
pub(super) fn is_final(error: &crate::Error) -> bool {
    if let Some(
        OAuthError::Reauthorize { .. } | OAuthError::Decrypt { .. } | OAuthError::NoTokenStore,
    ) = error.downcast_ref::<OAuthError>()
    {
        return true;
    }
    matches!(
        error.downcast_ref::<HttpError>(),
        Some(
            HttpError::MissingScope { .. }
                | HttpError::Reauthorize { .. }
                | HttpError::InvalidBody { .. }
                | HttpError::InvalidRequest { .. }
        )
    )
}

impl<T: RoleMetadata + Send + Sync> LinkedRoles<T> {
    /// The job that pushes one user's values again. Register it on the
    /// bot's [`Jobs`] (`Jobs::new(store).register(linked.push_job())`) for
    /// [`refresh_task`](Self::refresh_task), or enqueue it yourself with
    /// [`Jobs::enqueue`] and the user's ID.
    pub fn push_job(&self) -> PushJob<T> {
        PushJob {
            linked: self.clone(),
        }
    }

    /// A task named `name` that pushes the values of every user `users`
    /// lists again, on the schedule of `options`: one [`PushJob`] per
    /// user, so the pushes are spread over the job workers of every
    /// process, retried on their own, and each user's token is refreshed
    /// once even when several processes push.
    ///
    /// Make it a [cluster task](crate::tasks#cluster-tasks)
    /// (`TaskOptions::every(hours(24)).scope(TaskScope::Cluster)`), so
    /// each run happens once across processes, and register both the
    /// task's occurrences and the push job on the bot's jobs. `users`
    /// gets the run's context (for [`TaskCtx::state`]) and returns the
    /// users to push, such as every user with a stored token. A user's
    /// push job that is still waiting is not enqueued twice.
    ///
    /// ```no_run
    /// use rda::jobs::Jobs;
    /// use rda::linked_roles::{LinkedRoles, RoleConnectionMetadata};
    /// use rda::prelude::*;
    /// use rda::tasks::{TaskOptions, TaskScope};
    ///
    /// #[derive(RoleConnectionMetadata)]
    /// struct Rank {
    ///     /// Reached at least this level
    ///     #[meta(integer_gte)]
    ///     level: i64,
    /// }
    ///
    /// # fn demo(linked: LinkedRoles<Rank>, store: rda::store::Store, linked_users: Vec<UserId>) {
    /// let tasks = linked.refresh_task(
    ///     "linked-roles",
    ///     TaskOptions::every(hours(24)).scope(TaskScope::Cluster),
    ///     move |_ctx| {
    ///         let users = linked_users.clone(); // read them from your database
    ///         async move { Ok(users) }
    ///     },
    /// );
    /// let jobs = Jobs::new(store)
    ///     .register(tasks.occurrences())
    ///     .register(linked.push_job());
    /// // client builder: .jobs(jobs).tasks(tasks)
    /// # let _ = jobs;
    /// # }
    /// ```
    ///
    /// Each run fails when the client has no [`Jobs`] (its error is
    /// logged and the task runs again at its next tick).
    ///
    /// # Panics
    ///
    /// Like [`Tasks::add`]: when `name` or `options` are invalid.
    pub fn refresh_task<F, Fut>(&self, name: &str, options: TaskOptions, users: F) -> Tasks
    where
        F: Fn(TaskCtx) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<Vec<UserId>>> + Send + 'static,
    {
        let users = Arc::new(users);
        Tasks::new().add(name, options, move |ctx: TaskCtx| {
            let users = Arc::clone(&users);
            async move {
                let jobs = ctx.state::<Jobs>()?.0;
                let list = users(ctx.clone()).await?;
                enqueue_pushes::<T>(&jobs, list).await
            }
        })
    }
}

/// Enqueues one push job per user, skipping users whose job still waits.
async fn enqueue_pushes<T: RoleMetadata + Send + Sync>(
    jobs: &Jobs,
    users: Vec<UserId>,
) -> Result<()> {
    let count = users.len();
    for user in users {
        jobs.enqueue_as::<PushJob<T>>(user)
            .unique(user.get().to_string())
            .await?;
    }
    tracing::debug!(users = count, "linked role pushes enqueued");
    Ok(())
}

//! Guild member upkeep from [`GuildIdExt`](super::GuildIdExt): pruning
//! inactive members (with a dry run that only counts) and searching
//! members by name.

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::PruneGuildRequest;
use rda_http::client::Http;
use rda_model::guild::GuildMember;
use rda_model::id::{GuildId, RoleId};
use rda_model::raw::RawValue;
use rda_model::str::Str;

use super::Gate;
use crate::error::{Error, Result};

// discord: developers/resources/guild.mdx, "Get Guild Prune Count" and
// "Begin Guild Prune": `days` is 1 to 30.
const PRUNE_DAYS: std::ops::RangeInclusive<u32> = 1..=30;
// discord: discord-api-spec openapi.json, `GET /guilds/{guild_id}/prune`:
// `include_roles` has at most 100 items.
const PRUNE_ROLES_MAX: usize = 100;
// discord: developers/resources/guild.mdx, "Search Guild Members": `limit`
// is 1 to 1000; discord-api-spec openapi.json: `query` is 1 to 100
// characters.
const SEARCH_LIMIT: std::ops::RangeInclusive<u16> = 1..=1000;
const SEARCH_QUERY_MAX: usize = 100;
/// The search limit when none is set. Discord's own default is one member,
/// which surprises; 25 fills an autocomplete list, the most common use.
const SEARCH_LIMIT_DEFAULT: u16 = 25;

/// A prune from [`GuildIdExt::prune`](super::GuildIdExt::prune): removes
/// the members who have been inactive for a number of days. Await it to
/// prune, or call [`dry_run`](Self::dry_run) to only count.
///
/// By default only members without roles are pruned; see
/// [`include_roles`](Self::include_roles).
#[must_use = "nobody is pruned until it is awaited"]
pub struct Prune {
    http: Http,
    gate: Gate,
    guild: GuildId,
    days: Option<u32>,
    roles: Vec<RoleId>,
    compute_prune_count: bool,
    reason: Option<String>,
    confirmed: bool,
}

impl Prune {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId) -> Self {
        Self {
            http,
            gate,
            guild,
            days: None,
            roles: Vec::new(),
            compute_prune_count: true,
            reason: None,
            confirmed: false,
        }
    }

    /// Confirms a mass prune. Without it, the prune first counts the
    /// members it would remove (a dry run) and fails with a user error,
    /// removing nobody, when that is more than 3 and more than 20% of the
    /// guild's approximate member count; so a bug or a mistyped number of
    /// days cannot empty the guild. The check costs two extra requests;
    /// a confirmed prune skips it. Call it once a moderator has confirmed,
    /// for example with a button.
    pub fn confirm(self) -> Self {
        self.confirm_if(true)
    }

    /// Confirms the prune like [`confirm`](Self::confirm) if `condition`
    /// is true and keeps the dry-run check if it is false. Use it with the
    /// moderator's answer, such as whether the confirm button was pressed.
    pub fn confirm_if(mut self, condition: bool) -> Self {
        self.confirmed = condition;
        self
    }

    /// Prunes members inactive for at least `days` days, 1 to 30. Without
    /// it Discord uses 7. A value out of range fails with a user error
    /// when the prune is awaited, so a number the user typed can be passed
    /// through.
    pub fn days(mut self, days: u32) -> Self {
        self.days = Some(days);
        self
    }

    /// Also prunes inactive members who have some of `roles`: a member is
    /// pruned when all of their roles are among `roles`; one more role
    /// keeps them. At most 100 roles; repeated roles are dropped.
    pub fn include_roles(mut self, roles: impl IntoIterator<Item = RoleId>) -> Self {
        for role in roles {
            if !self.roles.contains(&role) {
                self.roles.push(role);
            }
        }
        self
    }

    /// Whether Discord counts the pruned members for the answer (the
    /// default). Discord advises turning it off for large guilds, where
    /// counting is slow; the prune then returns `None`. A
    /// [`dry_run`](Self::dry_run) always counts.
    pub fn compute_prune_count(mut self, compute: bool) -> Self {
        self.compute_prune_count = compute;
        self
    }

    /// The reason shown in the guild's audit log, up to 512 characters.
    /// A dry run sends none.
    pub fn reason(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    /// Turns the prune into a dry run: awaiting it returns how many
    /// members this prune would remove, and removes nobody. The days and
    /// roles carry over; the reason and
    /// [`compute_prune_count`](Self::compute_prune_count) do not apply.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// let guild = ctx.guild_id()?;
    /// let would_go = guild.prune(&ctx).days(30).dry_run().await?;
    /// if would_go < 50 {
    ///     guild.prune(&ctx).days(30).reason("Inactive for a month").await?;
    /// }
    /// # Ok(()) }
    /// ```
    pub fn dry_run(self) -> PruneDryRun {
        PruneDryRun(self)
    }

    /// Checks the settings and the permissions before anything is sent.
    fn check(&self) -> Result {
        if let Some(days) = self.days
            && !PRUNE_DAYS.contains(&days)
        {
            return Err(Error::user(
                "Members can be pruned after 1 to 30 days of inactivity.",
            ));
        }
        if self.roles.len() > PRUNE_ROLES_MAX {
            return Err(Error::user("A prune can include at most 100 roles."));
        }
        self.gate.prune(self.guild)
    }
}

impl fmt::Debug for Prune {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Prune")
            .field("guild", &self.guild)
            .field("days", &self.days)
            .field("roles", &self.roles)
            .field("compute_prune_count", &self.compute_prune_count)
            .field("reason", &self.reason)
            .field("confirmed", &self.confirmed)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for Prune {
    type Output = Result<Option<u64>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Prunes, returning how many members were removed, or `None` with
    /// [`compute_prune_count(false)`](Prune::compute_prune_count). Discord
    /// sends a member remove event for each.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for days outside 1 to 30 or
    /// more than 100 roles; a user error, before anyone is pruned, for an
    /// unconfirmed mass prune (see [`Prune::confirm`]); a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// cannot prune; otherwise when Discord rejects the request.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.check()?;
            if !self.confirmed {
                let affected = count(&self).await?;
                super::guard_mass_action(&self.http, self.guild, affected, "prune").await?;
            }
            let mut body = PruneGuildRequest::new();
            if let Some(days) = self.days {
                body = body.days(i64::from(days));
            }
            if !self.roles.is_empty() {
                let roles = self
                    .roles
                    .iter()
                    .map(|role| RawValue::String(Str::from(role.get().to_string())))
                    .collect();
                body = body.include_roles(RawValue::Array(roles));
            }
            if !self.compute_prune_count {
                body = body.compute_prune_count(false);
            }
            let mut request = self.http.api().prune_guild(self.guild, body);
            if let Some(reason) = &self.reason {
                request = request.reason(reason);
            }
            let result = request.await?;
            Ok(result.pruned.and_then(|count| u64::try_from(count).ok()))
        })
    }
}

/// A dry run from [`Prune::dry_run`]; await it for the number of members
/// the prune would remove.
#[must_use = "nothing is counted until it is awaited"]
pub struct PruneDryRun(Prune);

impl fmt::Debug for PruneDryRun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PruneDryRun").field(&self.0).finish()
    }
}

impl IntoFuture for PruneDryRun {
    type Output = Result<u64>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Asks Discord how many members the prune would remove.
    ///
    /// # Errors
    ///
    /// The same as awaiting the [`Prune`]: a user error for days outside
    /// 1 to 30 or more than 100 roles, a `MissingPermissions` user error
    /// from the preflight (a dry run needs the same permissions as a
    /// prune), or Discord rejecting the request.
    fn into_future(self) -> Self::IntoFuture {
        let prune = self.0;
        Box::pin(async move {
            prune.check()?;
            count(&prune).await
        })
    }
}

/// How many members `prune` would remove, from Discord's prune count.
async fn count(prune: &Prune) -> Result<u64> {
    let mut request = prune.http.api().preview_prune_guild(prune.guild);
    if let Some(days) = prune.days {
        request = request.days(u64::from(days));
    }
    if !prune.roles.is_empty() {
        // discord: developers/resources/guild.mdx, "Get Guild Prune
        // Count": include_roles is a comma-delimited list here.
        let roles = prune
            .roles
            .iter()
            .map(|role| role.get().to_string())
            .collect::<Vec<_>>()
            .join(",");
        request = request.include_roles(&roles);
    }
    let result = request.await?;
    result
        .pruned
        .and_then(|count| u64::try_from(count).ok())
        .ok_or_else(|| Error::internal("Discord sent no prune count"))
}

/// A member search from
/// [`GuildIdExt::search_members`](super::GuildIdExt::search_members);
/// await it for the matching members.
#[must_use = "nothing is searched until it is awaited"]
pub struct SearchMembers {
    http: Http,
    guild: GuildId,
    query: String,
    limit: u16,
}

impl SearchMembers {
    pub(super) fn new(http: Http, guild: GuildId, query: String) -> Self {
        Self {
            http,
            guild,
            query,
            limit: SEARCH_LIMIT_DEFAULT,
        }
    }

    /// Returns at most `limit` members, 1 to 1000 (25 when not set, where
    /// Discord itself would return only one). A value out of range fails
    /// with a user error when the search is awaited.
    pub fn limit(mut self, limit: u16) -> Self {
        self.limit = limit;
        self
    }
}

impl fmt::Debug for SearchMembers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SearchMembers")
            .field("guild", &self.guild)
            .field("query", &self.query)
            .field("limit", &self.limit)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for SearchMembers {
    type Output = Result<Vec<GuildMember>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the search.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for an empty query, one
    /// longer than 100 characters, or a limit outside 1 to 1000;
    /// otherwise when Discord rejects the request.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let length = self.query.chars().count();
            if length == 0 || length > SEARCH_QUERY_MAX {
                return Err(Error::user(
                    "A member search needs a name of 1 to 100 characters.",
                ));
            }
            if !SEARCH_LIMIT.contains(&self.limit) {
                return Err(Error::user(
                    "A member search returns 1 to 1000 members; pick a limit in that range.",
                ));
            }
            Ok(self
                .http
                .api()
                .search_guild_members(self.guild, &self.query)
                .limit(u64::from(self.limit))
                .await?)
        })
    }
}

//! Guild templates from [`GuildIdExt`](super::GuildIdExt): creating,
//! changing, syncing and deleting them; and looking one up with
//! [`fetch_template`].

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::api::{CreateGuildTemplateRequest, UpdateGuildTemplateRequest};
use rda_http::client::Http;
use rda_model::guild::GuildTemplate;
use rda_model::id::GuildId;
use rda_model::limits;
use rda_model::permissions::Permissions;

use super::{AsHttp, Gate};
use crate::error::{Error, Result};

// discord: developers/resources/guild-template.mdx, "Create Guild
// Template" and "Modify Guild Template": the name has 1 to 100
// characters, the description 0 to 120; both, as well as listing,
// syncing and deleting, require MANAGE_GUILD.
const NAME_MAX: usize = limits::TEMPLATE_NAME;
const DESCRIPTION_MAX: usize = limits::TEMPLATE_DESCRIPTION;
const PERMISSION: Permissions = Permissions::MANAGE_GUILD;

fn check_name(name: &str) -> Result {
    if name.is_empty() || name.chars().count() > NAME_MAX {
        return Err(Error::user(
            "A template name has 1 to 100 characters; shorten it.",
        ));
    }
    Ok(())
}

fn check_description(description: &str) -> Result {
    if description.chars().count() > DESCRIPTION_MAX {
        return Err(Error::user(
            "A template description has at most 120 characters; shorten it.",
        ));
    }
    Ok(())
}

/// The code in `template`, which is a code or a link.
///
/// Fails with a user error when nothing is left that could be a code, so
/// that the request never goes to another endpoint.
// discord: discord-api-types rest/v10/index.ts, `RouteBases.template`
// (`https://discord.new`). The client also shows links of the form
// `https://discord.com/template/<code>`.
fn code(template: &str) -> Result<&str> {
    let code = template.trim();
    let code = code.split(['?', '#']).next().unwrap_or_default();
    let code = code.trim_end_matches('/');
    let code = match code.rsplit_once('/') {
        Some((link, code)) => {
            let link = link.strip_prefix("https://").unwrap_or(link);
            if !matches!(link, "discord.new" | "discord.com/template") {
                return Err(invalid());
            }
            code
        }
        None => code,
    };
    let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    if code.is_empty() || !code.chars().all(allowed) {
        return Err(invalid());
    }
    Ok(code)
}

fn invalid() -> Error {
    Error::user("That is not a server template; use its code or its https://discord.new link.")
}

/// Looks up the guild template `template`, given as its code
/// (`hgM48av5Q69A`) or link (`https://discord.new/hgM48av5Q69A`). It works
/// for the templates of every guild, also those the bot is not in, and
/// needs no permission.
///
/// Low-level equivalent: [`Api::get_guild_template`](rda_http::client::Api::get_guild_template).
///
/// # Errors
///
/// A user error, before anything is sent, when `template` is neither a
/// code nor a link; otherwise when Discord rejects the request, for
/// example because no template has the code.
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
/// use rda::ext::fetch_template;
///
/// let template = fetch_template(&ctx, "https://discord.new/hgM48av5Q69A").await?;
/// println!("{} was used {} times", template.name, template.usage_count);
/// # Ok(()) }
/// ```
// discord: developers/resources/guild-template.mdx, "Get Guild Template"
// (no permission listed).
pub fn fetch_template(
    via: &impl AsHttp,
    template: impl Into<String>,
) -> BoxFuture<'static, Result<GuildTemplate>> {
    let http = via.as_http().clone();
    let template = template.into();
    Box::pin(async move { Ok(http.api().get_guild_template(code(&template)?).await?) })
}

pub(super) fn list(
    http: Http,
    gate: Gate,
    guild: GuildId,
) -> BoxFuture<'static, Result<Vec<GuildTemplate>>> {
    Box::pin(async move {
        gate.guild(guild, PERMISSION)?;
        Ok(http.api().list_guild_templates(guild).await?)
    })
}

pub(super) fn sync(
    http: Http,
    gate: Gate,
    guild: GuildId,
    template: String,
) -> BoxFuture<'static, Result<GuildTemplate>> {
    Box::pin(async move {
        let code = code(&template)?;
        gate.guild(guild, PERMISSION)?;
        Ok(http.api().sync_guild_template(guild, code).await?)
    })
}

pub(super) fn delete(
    http: Http,
    gate: Gate,
    guild: GuildId,
    template: String,
) -> BoxFuture<'static, Result<GuildTemplate>> {
    Box::pin(async move {
        let code = code(&template)?;
        gate.guild(guild, PERMISSION)?;
        Ok(http.api().delete_guild_template(guild, code).await?)
    })
}

/// A new guild template, from
/// [`GuildIdExt::create_template`](super::GuildIdExt::create_template);
/// await it for the template (its link is `https://discord.new/` and its
/// [`code`](GuildTemplate::code)).
#[must_use = "no template is created until it is awaited"]
pub struct CreateTemplate {
    http: Http,
    gate: Gate,
    guild: GuildId,
    name: String,
    description: Option<String>,
}

impl CreateTemplate {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, name: String) -> Self {
        Self {
            http,
            gate,
            guild,
            name,
            description: None,
        }
    }

    /// What the template is for, at most 120 characters.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

impl fmt::Debug for CreateTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateTemplate")
            .field("guild", &self.guild)
            .field("name", &self.name)
            .field("description", &self.description)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for CreateTemplate {
    type Output = Result<GuildTemplate>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Creates the template.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, for a name outside 1 to 100
    /// characters or a description of more than 120; a
    /// `MissingPermissions` user error when the preflight knows the bot
    /// lacks Manage Guild; otherwise when Discord rejects it, for example
    /// because the guild already has a template.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            check_name(&self.name)?;
            let mut body = CreateGuildTemplateRequest::new(self.name);
            if let Some(description) = self.description {
                check_description(&description)?;
                body = body.description(description);
            }
            self.gate.guild(self.guild, PERMISSION)?;
            Ok(self
                .http
                .api()
                .create_guild_template(self.guild, body)
                .await?)
        })
    }
}

/// A change to the name or description of a guild template, from
/// [`GuildIdExt::edit_template`](super::GuildIdExt::edit_template); await
/// it for the template as it is afterwards. The roles and channels in it
/// change only with
/// [`sync_template`](super::GuildIdExt::sync_template).
#[must_use = "nothing changes until it is awaited"]
pub struct EditTemplate {
    http: Http,
    gate: Gate,
    guild: GuildId,
    template: String,
    name: Option<String>,
    description: Option<String>,
}

impl EditTemplate {
    pub(super) fn new(http: Http, gate: Gate, guild: GuildId, template: String) -> Self {
        Self {
            http,
            gate,
            guild,
            template,
            name: None,
            description: None,
        }
    }

    /// Changes the name (1 to 100 characters).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Changes the description (at most 120 characters); an empty one
    /// removes it.
    pub fn description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }
}

impl fmt::Debug for EditTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EditTemplate")
            .field("guild", &self.guild)
            .field("template", &self.template)
            .field("name", &self.name)
            .field("description", &self.description)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for EditTemplate {
    type Output = Result<GuildTemplate>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Sends the change.
    ///
    /// # Errors
    ///
    /// A user error, before anything is sent, when the template is neither
    /// a code nor a link, or for a name or description of the wrong
    /// length; a `MissingPermissions` user error when the preflight knows
    /// the bot lacks Manage Guild; otherwise when Discord rejects it.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let code = code(&self.template)?;
            let mut body = UpdateGuildTemplateRequest::new();
            if let Some(name) = self.name {
                check_name(&name)?;
                body = body.name(name);
            }
            if let Some(description) = self.description {
                check_description(&description)?;
                body = if description.is_empty() {
                    body.clear_description()
                } else {
                    body.description(description)
                };
            }
            self.gate.guild(self.guild, PERMISSION)?;
            Ok(self
                .http
                .api()
                .update_guild_template(self.guild, code, body)
                .idempotent()
                .await?)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_links_are_read() {
        for template in [
            "hgM48av5Q69A",
            " hgM48av5Q69A ",
            "https://discord.new/hgM48av5Q69A",
            "discord.new/hgM48av5Q69A/",
            "https://discord.com/template/hgM48av5Q69A?a=b",
        ] {
            assert_eq!(code(template).unwrap(), "hgM48av5Q69A", "{template}");
        }
        for template in [
            "",
            "..",
            "https://discord.new/",
            "https://example.com/hgM48av5Q69A",
            "https://discord.gg/hgM48av5Q69A",
            "two words",
        ] {
            assert!(code(template).unwrap_err().is_user(), "{template}");
        }
    }
}

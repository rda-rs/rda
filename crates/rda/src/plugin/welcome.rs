//! [`Welcome`]: greets new members, gives them roles and says goodbye.

use std::sync::Arc;

use rda_http::builders::{AllowedMentions, Reply};
use rda_model::command::{CommandOption, CommandSpec};
use rda_model::format::{escape_markdown, escape_mentions};
use rda_model::id::{ChannelId, GuildId, RoleId};
use rda_model::interaction::InteractionContextType;
use rda_model::permissions::Permissions;
use rda_model::user::User;

use super::settings::{Guilds, cut, saved};
use super::{App, Plugin};
use crate::config::ConfigSection;
use crate::error::{Error, Result};
use crate::event::{EventCtx, GuildMemberAdd, GuildMemberRemove};
use crate::ext::{ChannelIdExt as _, GuildIdExt as _};
use crate::interaction::builder::CommandBuilder;
use crate::interaction::ctx::Ctx;
use crate::interaction::resolved::TextChannel;

const DEFAULT_MESSAGE: &str = "Welcome to {server}, {member}!";
const REASON: &str = "Role for new members";
// discord: developers/resources/message.mdx, "Create Message": `content` is
// "up to 2000 characters".
const MESSAGE_CHARS: usize = 2000;

saved! {
    /// One guild's settings.
    struct Settings {
        channel: Option<ChannelId>,
        message: Option<String>,
        goodbye: Option<String>,
        roles: Vec<RoleId>,
    }
}

impl ConfigSection for Settings {
    const NAME: &'static str = "rda-welcome";
}

/// A plugin that greets new members in a channel, gives them roles, and can
/// say goodbye to those who leave.
///
/// Name each server's channel in code with [`channel`](Self::channel), let
/// the servers choose for themselves with [`command`](Self::command), or
/// both: what a server saved with the command wins.
///
/// ```
/// use rda::plugin::Welcome;
/// use rda::prelude::*;
/// use rda::store::Store;
///
/// let (guild, lobby) = (GuildId::new(1).unwrap(), ChannelId::new(2).unwrap());
/// let member = RoleId::new(3).unwrap();
/// let client = Client::builder(Token::new("token").unwrap())
///     .store(Store::in_memory())
///     .plugin(
///         Welcome::new()
///             .channel(guild, lobby)
///             .role(guild, member)
///             .message("Hello {member}, good to have you in {server}.")
///             .goodbye("{name} has left.")
///             .command(),
///     )
///     .build()
///     .expect("a valid setup");
/// # let _ = client;
/// ```
///
/// # Texts
///
/// In the texts, `{member}` is a mention of the member, `{name}` their
/// display name and `{server}` the server's name. Only the new member is
/// pinged, whatever the text or a name contains.
///
/// # What it needs
///
/// The privileged `GUILD_MEMBERS` intent, which the plugin asks for and which
/// must be turned on in the Developer Portal; Send Messages in the channel;
/// and Manage Roles for the roles, which must be below the bot's highest
/// role. Bots that join are greeted but get no roles.
///
/// Members who join while the bot is offline are not greeted.
#[derive(Clone, Debug, Default)]
#[must_use = "a plugin does nothing until it is added to a client"]
pub struct Welcome {
    guilds: Guilds<Settings>,
    message: Option<String>,
    goodbye: Option<String>,
}

impl Welcome {
    /// A plugin without channels or roles yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Greets the new members of `guild` in `channel`.
    pub fn channel(mut self, guild: GuildId, channel: ChannelId) -> Self {
        self.guilds.fixed(guild).channel = Some(channel);
        self
    }

    /// Gives the new members of `guild` the role `role`; call it again for
    /// more roles. It works without a channel too.
    pub fn role(mut self, guild: GuildId, role: RoleId) -> Self {
        self.guilds.fixed(guild).roles.push(role);
        self
    }

    /// The greeting, by default "Welcome to {server}, {member}!". See
    /// [Texts](Self#texts).
    pub fn message(mut self, text: impl Into<String>) -> Self {
        self.message = Some(text.into());
        self
    }

    /// Says `text` in the channel when a member leaves, is kicked or is
    /// banned. Without it nothing is said. See [Texts](Self#texts).
    pub fn goodbye(mut self, text: impl Into<String>) -> Self {
        self.goodbye = Some(text.into());
        self
    }

    /// Adds the command `/welcome`, with which members who may manage the
    /// server choose the channel, the texts and the role. It saves them in
    /// the client's store, which it needs.
    pub fn command(mut self) -> Self {
        self.guilds.command = true;
        self
    }
}

impl Plugin for Welcome {
    fn build(self, app: &mut App<'_>) -> Result {
        if self.guilds.is_empty() {
            return Err(Error::user(
                "`Welcome` has nothing to do; name a server's channel with `channel`, a role \
                 with `role`, or add the command with `command`.",
            ));
        }
        let command = self.guilds.command;
        let plugin = Arc::new(self);
        let joined = Arc::clone(&plugin);
        app.on(move |member: GuildMemberAdd, ctx: EventCtx| {
            let plugin = Arc::clone(&joined);
            async move { plugin.greet(&member, &ctx).await }
        });
        let left = Arc::clone(&plugin);
        app.on(move |member: GuildMemberRemove, ctx: EventCtx| {
            let plugin = Arc::clone(&left);
            async move { plugin.part(&member, &ctx).await }
        });
        if command {
            app.requires_store();
            let spec = CommandSpec::slash("welcome", "Greets new members of this server")
                .default_member_permissions(Permissions::MANAGE_GUILD)
                .contexts([InteractionContextType::Guild])
                .option(
                    <TextChannel as crate::interaction::command::SlashOption>::option(
                        "channel",
                        "Where to greet them",
                    )
                    .optional(),
                )
                .option(
                    CommandOption::string(
                        "message",
                        "The greeting; {member}, {name} and {server} are filled in",
                    )
                    .max_length(1000),
                )
                .option(
                    CommandOption::string("goodbye", "The text when a member leaves")
                        .max_length(1000),
                )
                .option(CommandOption::role("role", "A role new members get"))
                .option(CommandOption::boolean("off", "Turns all of it off"));
            app.commands(
                CommandBuilder::from_spec(spec)
                    .ephemeral()
                    .handler(move |ctx: Ctx| {
                        let plugin = Arc::clone(&plugin);
                        async move { plugin.set(&ctx).await }
                    }),
            );
        }
        Ok(())
    }
}

impl Welcome {
    async fn greet(&self, member: &GuildMemberAdd, ctx: &EventCtx) -> Result {
        let settings = self.guilds.get(ctx, member.guild_id).await?;
        if let Some(channel) = settings.channel {
            let text = settings.message.as_deref().or(self.message.as_deref());
            say(
                ctx,
                member.guild_id,
                channel,
                text.unwrap_or(DEFAULT_MESSAGE),
                &member.user,
            )
            .await?;
        }
        if !member.user.is_bot() {
            for role in settings.roles {
                member
                    .guild_id
                    .add_role(ctx, member.user.id, role)
                    .reason(REASON)
                    .await?;
            }
        }
        Ok(())
    }

    async fn part(&self, member: &GuildMemberRemove, ctx: &EventCtx) -> Result {
        let settings = self.guilds.get(ctx, member.guild_id).await?;
        let text = settings.goodbye.as_deref().or(self.goodbye.as_deref());
        if let (Some(channel), Some(text)) = (settings.channel, text) {
            say(ctx, member.guild_id, channel, text, &member.user).await?;
        }
        Ok(())
    }

    /// `/welcome`.
    async fn set(&self, ctx: &Ctx) -> Result {
        let channel: Option<TextChannel> = ctx.option("channel")?;
        let message: Option<String> = ctx.option("message")?;
        let goodbye: Option<String> = ctx.option("goodbye")?;
        let role: Option<RoleId> = ctx.option("role")?;
        let off: Option<bool> = ctx.option("off")?;
        let settings = self
            .guilds
            .change(ctx, |settings| {
                if off == Some(true) {
                    *settings = Settings::default();
                    return;
                }
                if let Some(channel) = &channel {
                    settings.channel = Some(channel.id);
                }
                if let Some(message) = &message {
                    settings.message = Some(message.clone());
                }
                if let Some(goodbye) = &goodbye {
                    settings.goodbye = Some(goodbye.clone());
                }
                if let Some(role) = role {
                    settings.roles = vec![role];
                }
            })
            .await?;
        let mut answer = match settings.channel {
            Some(channel) => format!("New members are greeted in {}.", channel.mention()),
            None => "New members are not greeted; choose a `channel` to turn it on.".to_owned(),
        };
        if !settings.roles.is_empty() {
            let roles: Vec<_> = settings
                .roles
                .iter()
                .map(|role| role.mention().to_string())
                .collect();
            answer.push_str("\nThey get ");
            answer.push_str(&roles.join(", "));
            answer.push('.');
        }
        ctx.reply(answer).await?;
        Ok(())
    }
}

/// Sends `text` about `user`, filled in, pinging at most them.
async fn say(
    ctx: &EventCtx,
    guild: GuildId,
    channel: ChannelId,
    text: &str,
    user: &User,
) -> Result {
    let server = server_name(ctx, guild).await;
    let text = fill(text, user, &server);
    let reply = Reply::new()
        .content(cut(&text, MESSAGE_CHARS))
        .mentions(AllowedMentions::none().users([user.id]));
    channel.send(ctx, reply).await?;
    Ok(())
}

/// The guild's name, from the cache or else from Discord.
async fn server_name(ctx: &EventCtx, guild: GuildId) -> String {
    #[cfg(feature = "cache")]
    if let Ok(cache) = crate::interaction::ctx::cache_from(ctx.states())
        && let Some(cached) = cache.guild(guild)
        && let Some(known) = cached.structure().guild()
    {
        return known.name.to_string();
    }
    match ctx.http().api().get_guild(guild).await {
        Ok(found) => found.name.to_string(),
        Err(error) => {
            tracing::debug!(%error, "the server's name is unknown for a welcome message");
            "the server".to_owned()
        }
    }
}

/// `text` with its placeholders filled in. A name that contains a
/// placeholder or markup is shown as it is.
fn fill(text: &str, user: &User, server: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let (value, length) = if rest.starts_with("{member}") {
            (user.id.mention().to_string(), "{member}".len())
        } else if rest.starts_with("{name}") {
            (plain(user.display_name()), "{name}".len())
        } else if rest.starts_with("{server}") {
            (plain(server), "{server}".len())
        } else {
            ("{".to_owned(), 1)
        };
        out.push_str(&value);
        rest = &rest[length..];
    }
    out.push_str(rest);
    out
}

/// A name without effect as markup or mention.
fn plain(name: &str) -> String {
    escape_mentions(&escape_markdown(name))
}

#[cfg(test)]
mod tests {
    use rda_model::json::FromJson as _;

    use super::*;

    #[test]
    fn placeholders_are_filled_once() {
        let mut json = br#"{"id": "7", "username": "sam", "global_name": "{server} *x*",
            "discriminator": "0"}"#
            .to_vec();
        let user = User::from_json(&mut json).unwrap();
        assert_eq!(
            fill("{member} {name} {server} {other} {", &user, "Lounge"),
            "<@7> {server} \\*x\\* Lounge {other} {"
        );
    }

    #[test]
    fn saved_settings_survive_new_and_missing_fields() {
        let settings = Settings {
            channel: ChannelId::new(5),
            roles: vec![RoleId::new(6).unwrap()],
            ..Settings::default()
        };
        let json = serde_json::to_string(&settings).unwrap();
        assert_eq!(serde_json::from_str::<Settings>(&json).unwrap(), settings);
        let old: Settings = serde_json::from_str(r#"{"channel": "5", "future": 1}"#).unwrap();
        assert_eq!(old.channel, ChannelId::new(5));
        assert!(serde_json::from_str::<Settings>(r#"{"roles": 1}"#).is_err());
    }
}

//! [`ServerLog`]: reports what happens in a server to one of its channels.

use std::collections::BTreeSet;
use std::sync::Arc;

use rda_http::builders::Embed;
use rda_model::audit_log::{AuditLogActionType, AuditLogObjectChange};
use rda_model::color::Color;
use rda_model::command::{CommandOption, CommandSpec};
use rda_model::format::escape_markdown;
use rda_model::id::{ChannelId, GenericId, GuildId};
use rda_model::interaction::InteractionContextType;
use rda_model::permissions::Permissions;
use rda_model::raw::RawValue;
use rda_model::timestamp::Timestamp;
use rda_model::user::User;

use super::settings::{Guilds, cut, saved};
use super::{App, Plugin};
use crate::config::ConfigSection;
use crate::error::{Error, Result};
use crate::event::{
    EventCtx, GuildAuditLogEntryCreate, GuildMemberAdd, GuildMemberRemove, MessageDelete,
    MessageDeleteBulk, MessageUpdate,
};
use crate::ext::ChannelIdExt as _;
use crate::interaction::builder::CommandBuilder;
use crate::interaction::command::SlashOption as _;
use crate::interaction::ctx::Ctx;
use crate::interaction::resolved::TextChannel;

/// How many changes of one audit log entry are shown.
const MAX_CHANGES: usize = 10;
/// How long a changed value, a name or a text is shown, in characters.
// discord: developers/resources/message.mdx, "Embed Limits": a field's value
// holds 1024 characters, an embed 6000 in all.
const VALUE_CHARS: usize = 150;
const FIELD_CHARS: usize = 1024;

/// What a [`ServerLog`] reports.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum LogKind {
    /// What moderators do to members: bans, kicks, timeouts, changed roles
    /// and nicknames, moves between voice channels, and bots added to the
    /// server. From the server's audit log, so each report says who did it
    /// and why. Needs the View Audit Log permission.
    Moderation,
    /// Everything else in the audit log: changed channels, roles, server
    /// settings, webhooks, emojis, invites and so on. Needs the View Audit
    /// Log permission.
    Server,
    /// Deleted and edited messages. Their text is only known when the cache
    /// keeps messages (`CachePolicy::messages`) and the bot has the
    /// privileged `MESSAGE_CONTENT` intent; edits are not reported without
    /// it.
    Messages,
    /// Members who join and leave. Needs the privileged `GUILD_MEMBERS`
    /// intent, so it is off unless you choose it.
    Members,
}

saved! {
    /// One guild's settings.
    struct Settings {
        channel: Option<ChannelId>,
    }
}

impl ConfigSection for Settings {
    const NAME: &'static str = "rda-server-log";
}

/// A plugin that reports what happens in a server to a channel of that
/// server: moderation, changed settings, deleted and edited messages, and if
/// you want members who join and leave.
///
/// Name each server's channel in code with [`channel`](Self::channel), let
/// the servers choose for themselves with [`command`](Self::command), or
/// both: what a server saved with the command wins. A server without a
/// channel gets no reports.
///
/// ```
/// use rda::cache::{CachePolicy, Lru};
/// use rda::plugin::{LogKind, ServerLog};
/// use rda::prelude::*;
/// use rda::store::Store;
///
/// let (guild, log) = (GuildId::new(1).unwrap(), ChannelId::new(2).unwrap());
/// let client = Client::builder(Token::new("token").unwrap())
///     .store(Store::in_memory())
///     // Remember the last 200 messages of each channel, for their text.
///     .cache(CachePolicy::default().messages(Lru(200)))
///     .plugin(
///         ServerLog::new()
///             .channel(guild, log)
///             .command()
///             .also(LogKind::Members),
///     )
///     .build()
///     .expect("a valid setup");
/// # let _ = client;
/// ```
///
/// Reports are embeds and ping nobody. Messages by bots are left out. The
/// plugin asks for the intents its [`LogKind`]s need. Keep the channel
/// private: the reports show deleted messages.
#[derive(Clone, Debug)]
#[must_use = "a plugin does nothing until it is added to a client"]
pub struct ServerLog {
    guilds: Guilds<Settings>,
    kinds: BTreeSet<LogKind>,
}

impl Default for ServerLog {
    fn default() -> Self {
        Self {
            guilds: Guilds::default(),
            kinds: [LogKind::Moderation, LogKind::Server, LogKind::Messages].into(),
        }
    }
}

impl ServerLog {
    /// A log of [`Moderation`](LogKind::Moderation),
    /// [`Server`](LogKind::Server) and [`Messages`](LogKind::Messages),
    /// without channels yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reports what happens in `guild` to `channel`, which should be a
    /// channel of that guild.
    pub fn channel(mut self, guild: GuildId, channel: ChannelId) -> Self {
        self.guilds.fixed(guild).channel = Some(channel);
        self
    }

    /// Reports `kind` too.
    pub fn also(mut self, kind: LogKind) -> Self {
        self.kinds.insert(kind);
        self
    }

    /// Reports only `kinds`.
    pub fn only(mut self, kinds: impl IntoIterator<Item = LogKind>) -> Self {
        self.kinds = kinds.into_iter().collect();
        self
    }

    /// Adds the command `/server-log`, with which members who may manage the
    /// server choose the channel or turn the log off. It saves the choice in
    /// the client's store, which it needs.
    pub fn command(mut self) -> Self {
        self.guilds.command = true;
        self
    }

    /// Sends `embed` to the log of `guild`, if it has one.
    async fn report(&self, ctx: &EventCtx, guild: GuildId, embed: Embed) -> Result {
        if let Some(channel) = self.guilds.get(ctx, guild).await?.channel {
            channel.send(ctx, embed).await?;
        }
        Ok(())
    }
}

impl Plugin for ServerLog {
    fn build(self, app: &mut App<'_>) -> Result {
        if self.guilds.is_empty() {
            return Err(Error::user(
                "`ServerLog` has no channel to report to; name a server's channel with \
                 `channel`, or add the command with `command`.",
            ));
        }
        let command = self.guilds.command;
        let log = Arc::new(self);
        let has = |kind| log.kinds.contains(&kind);
        if has(LogKind::Moderation) || has(LogKind::Server) {
            let log = Arc::clone(&log);
            app.on(move |entry: GuildAuditLogEntryCreate, ctx: EventCtx| {
                let log = Arc::clone(&log);
                async move {
                    if log.kinds.contains(&kind_of(entry.action_type)) {
                        log.report(&ctx, entry.guild_id, audit_embed(&entry))
                            .await?;
                    }
                    Ok(())
                }
            });
        }
        if has(LogKind::Messages) {
            messages(&log, app);
        }
        if has(LogKind::Members) {
            let joined = Arc::clone(&log);
            app.on(move |member: GuildMemberAdd, ctx: EventCtx| {
                let log = Arc::clone(&joined);
                async move {
                    let mut embed = about("Member joined", Color::GREEN, &member.user);
                    let created = member.user.id.created_at().as_unix_millis();
                    if let Some(created) = Timestamp::from_unix_millis(created) {
                        embed = embed.field("Account created", created.relative().to_string());
                    }
                    log.report(&ctx, member.guild_id, embed).await
                }
            });
            let left = Arc::clone(&log);
            app.on(move |member: GuildMemberRemove, ctx: EventCtx| {
                let log = Arc::clone(&left);
                async move {
                    let embed = about("Member left", Color::ORANGE, &member.user);
                    log.report(&ctx, member.guild_id, embed).await
                }
            });
        }
        if command {
            app.requires_store();
            add_command(&log, app);
        }
        Ok(())
    }
}

fn add_command(log: &Arc<ServerLog>, app: &mut App<'_>) {
    let spec = CommandSpec::slash("server-log", "Reports what happens in this server")
        .default_member_permissions(Permissions::MANAGE_GUILD)
        .contexts([InteractionContextType::Guild])
        .option(TextChannel::option("channel", "Where to report it").optional())
        .option(CommandOption::boolean("off", "Turns the log off"));
    let log = Arc::clone(log);
    app.commands(
        CommandBuilder::from_spec(spec)
            .ephemeral()
            .handler(move |ctx: Ctx| {
                let log = Arc::clone(&log);
                async move {
                    let channel: Option<TextChannel> = ctx.option("channel")?;
                    let off: Option<bool> = ctx.option("off")?;
                    let settings = log
                        .guilds
                        .change(&ctx, |settings| {
                            if off == Some(true) {
                                settings.channel = None;
                            } else if let Some(channel) = &channel {
                                settings.channel = Some(channel.id);
                            }
                        })
                        .await?;
                    ctx.reply(match settings.channel {
                        Some(channel) => {
                            format!("What happens here is reported in {}.", channel.mention())
                        }
                        None => "The log is off; choose a `channel` to turn it on.".to_owned(),
                    })
                    .await?;
                    Ok(())
                }
            }),
    );
}

/// Registers the reports of [`LogKind::Messages`].
fn messages(log: &Arc<ServerLog>, app: &mut App<'_>) {
    let deleted = Arc::clone(log);
    app.on(move |message: MessageDelete, ctx: EventCtx| {
        let log = Arc::clone(&deleted);
        async move {
            let (Some(guild), Some(embed)) = (message.guild_id, deleted_embed(&message)) else {
                return Ok(());
            };
            log.report(&ctx, guild, embed).await
        }
    });
    let bulk = Arc::clone(log);
    app.on(move |messages: MessageDeleteBulk, ctx: EventCtx| {
        let log = Arc::clone(&bulk);
        async move {
            let Some(guild) = messages.guild_id else {
                return Ok(());
            };
            let embed = Embed::new()
                .title("Messages deleted")
                .color(Color::RED)
                .description(format!(
                    "{} messages in {}",
                    messages.ids.len(),
                    messages.channel_id.mention()
                ));
            log.report(&ctx, guild, embed).await
        }
    });
    let edited = Arc::clone(log);
    app.on(move |message: MessageUpdate, ctx: EventCtx| {
        let log = Arc::clone(&edited);
        async move {
            let (Some(guild), Some(embed)) = (message.guild_id, edited_embed(&message)) else {
                return Ok(());
            };
            log.report(&ctx, guild, embed).await
        }
    });
}

/// An embed about `user`.
fn about(title: &str, color: Color, user: &User) -> Embed {
    Embed::new()
        .author(user)
        .title(title)
        .color(color)
        .description(format!("{} (`{}`)", user.id.mention(), user.id))
}

/// The report of a deleted message; `None` for a bot's message.
fn deleted_embed(message: &MessageDelete) -> Option<Embed> {
    let embed = Embed::new().title("Message deleted").color(Color::RED);
    let place = message.channel_id.mention();
    #[cfg(feature = "cache")]
    if let Some(old) = &message.old {
        let author = old.author();
        if author.is_bot() {
            return None;
        }
        let mut embed = embed
            .author(&*author)
            .description(format!("By {} in {place}", author.id.mention()));
        if !old.content.is_empty() {
            embed = embed.field("Text", cut(&old.content, FIELD_CHARS));
        }
        let files: Vec<_> = old
            .attachments()
            .iter()
            .map(|file| escape_markdown(&file.filename))
            .collect();
        if !files.is_empty() {
            embed = embed.field("Files", cut(&files.join("\n"), FIELD_CHARS));
        }
        return Some(embed);
    }
    Some(embed.description(format!(
        "In {place}. Its author and text are not known: the bot did not have it in its cache."
    )))
}

/// The report of an edited message; `None` when its text did not change (such
/// as a link preview that was added), is not known, or is a bot's.
fn edited_embed(message: &MessageUpdate) -> Option<Embed> {
    #[cfg(feature = "cache")]
    if let Some(old) = &message.old
        && !message.author.is_bot()
        && *old.content != *message.content
    {
        let link =
            rda_model::format::message_link(message.guild_id, message.channel_id, message.id);
        let shown = |text: &str| match text {
            "" => "*empty*".to_owned(),
            _ => cut(text, FIELD_CHARS),
        };
        return Some(
            Embed::new()
                .title("Message edited")
                .color(Color::YELLOW)
                .author(&message.author)
                .description(format!("By {} in {link}", message.author.id.mention()))
                .field("Before", shown(&old.content))
                .field("After", shown(&message.content)),
        );
    }
    #[cfg(not(feature = "cache"))]
    let _ = message;
    None
}

/// Which kind of report an audit log action is.
// discord: developers/resources/audit-log.mdx, "Audit Log Events".
fn kind_of(action: AuditLogActionType) -> LogKind {
    use AuditLogActionType as Action;
    match action {
        Action::MemberKick
        | Action::MemberPrune
        | Action::MemberBanAdd
        | Action::MemberBanRemove
        | Action::MemberUpdate
        | Action::MemberRoleUpdate
        | Action::MemberMove
        | Action::MemberDisconnect
        | Action::BotAdd
        | Action::AutoModerationBlockMessage
        | Action::AutoModerationFlagToChannel
        | Action::AutoModerationUserCommDisabled
        | Action::AutoModerationQuarantineUser => LogKind::Moderation,
        // The messages themselves are reported from their own events.
        Action::MessageDelete | Action::MessageBulkDelete => LogKind::Messages,
        _ => LogKind::Server,
    }
}

/// The action in words: `ChannelOverwriteCreate` is "Channel overwrite
/// created".
fn title(action: AuditLogActionType) -> String {
    use AuditLogActionType as Action;
    match action {
        Action::MemberBanAdd => return "Member banned".to_owned(),
        Action::MemberBanRemove => return "Member unbanned".to_owned(),
        Action::MemberKick => return "Member kicked".to_owned(),
        Action::MemberPrune => return "Inactive members removed".to_owned(),
        Action::MemberMove => return "Member moved to another voice channel".to_owned(),
        Action::MemberDisconnect => return "Member disconnected from voice".to_owned(),
        Action::MemberRoleUpdate => return "Member's roles changed".to_owned(),
        Action::GuildUpdate => return "Server changed".to_owned(),
        Action::BotAdd => return "Bot added".to_owned(),
        _ => {}
    }
    let mut words = String::new();
    for character in format!("{action:?}").chars() {
        if character.is_ascii_uppercase() && !words.is_empty() {
            words.push(' ');
            words.push(character.to_ascii_lowercase());
        } else {
            words.push(character);
        }
    }
    for (verb, past) in [
        (" create", " created"),
        (" update", " changed"),
        (" delete", " deleted"),
        (" pin", " pinned"),
        (" unpin", " unpinned"),
    ] {
        if let Some(object) = words.strip_suffix(verb) {
            return format!("{object}{past}");
        }
    }
    words
}

/// The entry's target as a mention where Discord has one for it.
fn target(action: AuditLogActionType, id: GenericId) -> String {
    let name = format!("{action:?}");
    let id = id.get();
    if name.starts_with("Member") || name == "BotAdd" {
        format!("<@{id}>")
    } else if name.starts_with("Channel") || name.starts_with("Thread") {
        format!("<#{id}> (`{id}`)")
    } else if name.starts_with("Role") {
        format!("<@&{id}> (`{id}`)")
    } else {
        format!("`{id}`")
    }
}

/// The report of an audit log entry.
fn audit_embed(entry: &GuildAuditLogEntryCreate) -> Embed {
    let mut lines = Vec::new();
    if let Some(id) = entry.target_id {
        lines.push(format!("**Target:** {}", target(entry.action_type, id)));
    }
    if let Some(user) = entry.user_id {
        lines.push(format!("**By:** {}", user.mention()));
    }
    let mut embed = Embed::new()
        .title(title(entry.action_type))
        .color(match kind_of(entry.action_type) {
            LogKind::Moderation => Color::ORANGE,
            _ => Color::BLURPLE,
        })
        .description(lines.join("\n"));
    if let Some(reason) = entry.reason.as_deref().filter(|reason| !reason.is_empty()) {
        embed = embed.field("Reason", cut(&escape_markdown(reason), FIELD_CHARS));
    }
    let changes: Vec<_> = entry.changes.iter().flatten().filter_map(change).collect();
    if !changes.is_empty() {
        let mut text = changes[..changes.len().min(MAX_CHANGES)].join("\n");
        if changes.len() > MAX_CHANGES {
            text.push_str(&format!("\nand {} more", changes.len() - MAX_CHANGES));
        }
        embed = embed.field("Changes", cut(&text, FIELD_CHARS));
    }
    embed
}

/// One change as a line.
// discord: developers/resources/audit-log.mdx, "Audit Log Change
// Exceptions": the keys `$add` and `$remove` have an array of roles.
fn change(change: &AuditLogObjectChange) -> Option<String> {
    let key = change.key.as_deref()?;
    let new = change.new_value.as_ref();
    let label = match key {
        "$add" => "Added",
        "$remove" => "Removed",
        _ => {
            let key = escape_markdown(&key.replace('_', " "));
            let (old, new) = (change.old_value.as_ref(), new);
            return Some(match (old, new) {
                (None, None) => return None,
                (Some(old), None) => format!("**{key}:** {} → none", value(old)),
                (None, Some(new)) => format!("**{key}:** {}", value(new)),
                (Some(old), Some(new)) => format!("**{key}:** {} → {}", value(old), value(new)),
            });
        }
    };
    let Some(RawValue::Array(roles)) = new else {
        return None;
    };
    let names: Vec<_> = roles
        .iter()
        .filter_map(|role| role.get("name")?.as_str())
        .map(escape_markdown)
        .collect();
    Some(format!(
        "**{label}:** {}",
        cut(&names.join(", "), VALUE_CHARS)
    ))
}

fn value(value: &RawValue) -> String {
    let text = match value {
        RawValue::Null => "none".to_owned(),
        RawValue::Bool(true) => "yes".to_owned(),
        RawValue::Bool(false) => "no".to_owned(),
        RawValue::Int(number) => number.to_string(),
        RawValue::UInt(number) => number.to_string(),
        RawValue::Float(number) => number.to_string(),
        RawValue::String(text) if text.is_empty() => "empty".to_owned(),
        RawValue::String(text) => escape_markdown(text),
        RawValue::Array(items) => format!("{} entries", items.len()),
        // Lists and objects (permission overwrites, automod rules) are too
        // long for a line.
        _ => "…".to_owned(),
    };
    cut(&text, VALUE_CHARS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_read_as_words() {
        use AuditLogActionType as Action;
        for (action, words) in [
            (Action::MemberBanAdd, "Member banned"),
            (Action::ChannelOverwriteCreate, "Channel overwrite created"),
            (Action::RoleUpdate, "Role changed"),
            (Action::MessageUnpin, "Message unpinned"),
        ] {
            assert_eq!(title(action), words);
        }
    }

    #[test]
    fn changes_are_short_and_escaped() {
        let read = |json: &str| {
            let json = format!(r#"{{"changes": [{json}]}}"#);
            let mut object: std::collections::BTreeMap<String, Vec<AuditLogObjectChange>> =
                serde_json::from_str(&json).unwrap();
            change(&object.remove("changes").unwrap()[0])
        };
        assert_eq!(
            read(r#"{"key": "name", "old_value": "a", "new_value": "*b*"}"#).as_deref(),
            Some("**name:** a → \\*b\\*")
        );
        assert_eq!(
            read(r#"{"key": "$add", "new_value": [{"id": "1", "name": "Mod"}]}"#).as_deref(),
            Some("**Added:** Mod")
        );
        assert_eq!(
            read(r#"{"key": "nick", "old_value": "x"}"#).as_deref(),
            Some("**nick:** x → none")
        );
        assert_eq!(read(r#"{"key": "nick"}"#), None);
    }
}

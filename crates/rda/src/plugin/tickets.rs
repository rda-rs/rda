//! [`Tickets`]: members open a private thread with the staff.

use rda_http::builders::component::{Button, Component};
use rda_http::builders::{AllowedMentions, Reply};
use rda_model::command::{CommandOption, CommandSpec};
use rda_model::id::{ChannelId, Id, RoleId, UserId};
use rda_model::interaction::InteractionContextType;
use rda_model::permissions::Permissions;

use super::{App, Plugin};
use crate::error::{Error, Result};
use crate::ext::{ChannelIdExt as _, GuildIdExt as _, transcript};
use crate::interaction::builder::{CommandBuilder, ComponentBuilder};
use crate::interaction::command::SlashOption as _;
use crate::interaction::component::ComponentCtx;
use crate::interaction::ctx::Ctx;
use crate::interaction::resolved::TextChannel;

const OPEN: &str = "rda-ticket-open:";
const CLOSE: &str = "rda-ticket-close:";
/// How many messages a transcript holds.
const TRANSCRIPT: usize = 2000;

/// A plugin for support tickets. A member who may manage the server posts a
/// panel with `/ticket-panel`; a click on its button opens a private thread
/// with the member and the staff. "Close" locks the thread, and if you named
/// a log channel, saves the conversation there as a file.
///
/// ```
/// use rda::plugin::Tickets;
/// use rda::prelude::*;
///
/// let client = Client::builder(Token::new("token").unwrap())
///     .plugin(Tickets::new().greeting("Describe your problem; we answer within a day."))
///     .build()
///     .expect("a valid setup");
/// # let _ = client;
/// ```
///
/// # How it works
///
/// Everything a ticket needs is in the custom IDs of its buttons, so the
/// plugin needs no store and old panels keep working after a restart. A
/// member has at most one open ticket per panel channel.
///
/// Tickets are private threads, which only text channels can have. They are
/// visible to their members and to everyone who may manage threads. The
/// role given as `staff` is mentioned in each new ticket, which adds its
/// members; that needs a role that everyone may mention, or the Mention
/// Everyone permission for the bot.
///
/// The bot needs Create Private Threads, Send Messages in Threads and Manage
/// Threads in the panel's channel, and Send Messages and Attach Files in the
/// log channel. Without the privileged `MESSAGE_CONTENT` intent the
/// transcripts have no text, only who wrote when.
// discord: developers/topics/threads.mdx, "Private Threads".
#[derive(Clone, Debug)]
#[must_use = "a plugin does nothing until it is added to a client"]
pub struct Tickets {
    texts: Texts,
}

#[derive(Clone, Debug)]
struct Texts {
    panel: String,
    open: String,
    close: String,
    greeting: String,
}

impl Default for Tickets {
    fn default() -> Self {
        Self {
            texts: Texts {
                panel: "Need help? Open a ticket and the team will answer you privately."
                    .to_owned(),
                open: "Open a ticket".to_owned(),
                close: "Close".to_owned(),
                greeting: "Tell us what you need; the team will be with you soon.".to_owned(),
            },
        }
    }
}

impl Tickets {
    /// The plugin with its default texts.
    pub fn new() -> Self {
        Self::default()
    }

    /// The text of a panel, unless the command is given another.
    pub fn panel(mut self, text: impl Into<String>) -> Self {
        self.texts.panel = text.into();
        self
    }

    /// The labels of the buttons that open and close a ticket, by default
    /// "Open a ticket" and "Close"; up to 80 characters each.
    pub fn buttons(mut self, open: impl Into<String>, close: impl Into<String>) -> Self {
        self.texts.open = open.into();
        self.texts.close = close.into();
        self
    }

    /// The first message in a new ticket.
    pub fn greeting(mut self, text: impl Into<String>) -> Self {
        self.texts.greeting = text.into();
        self
    }
}

impl Plugin for Tickets {
    fn build(self, app: &mut App<'_>) -> Result {
        let spec = CommandSpec::slash("ticket-panel", "Posts a button that opens tickets")
            .default_member_permissions(Permissions::MANAGE_GUILD)
            .contexts([InteractionContextType::Guild])
            .option(CommandOption::role("staff", "Who answers the tickets"))
            .option(TextChannel::option("log", "Where closed tickets are saved").optional())
            .option(CommandOption::string("text", "The text above the button").max_length(1000));
        let texts = std::sync::Arc::new(self.texts);
        let shared = std::sync::Arc::clone(&texts);
        app.commands(
            CommandBuilder::from_spec(spec)
                .ephemeral()
                .bot_permissions(
                    Permissions::CREATE_PRIVATE_THREADS
                        | Permissions::SEND_MESSAGES_IN_THREADS
                        | Permissions::MANAGE_THREADS,
                )
                .handler(move |ctx: Ctx| {
                    let texts = std::sync::Arc::clone(&shared);
                    async move { post_panel(&ctx, &texts).await }
                }),
        );
        app.components(
            ComponentBuilder::new(OPEN).handler(move |ctx: ComponentCtx| {
                let texts = std::sync::Arc::clone(&texts);
                async move { open(&ctx, &texts).await }
            }),
        );
        app.components(
            ComponentBuilder::new(CLOSE).handler(async |ctx: ComponentCtx| close(&ctx).await),
        );
        Ok(())
    }
}

/// Two IDs in a custom ID, `0` for one that is not set.
fn ids<A, B>(prefix: &str, first: Option<Id<A>>, second: Option<Id<B>>) -> String {
    let number = |id: Option<u64>| id.unwrap_or(0);
    format!(
        "{prefix}{}:{}",
        number(first.map(Id::get)),
        number(second.map(Id::get))
    )
}

type Ids<A, B> = (Option<Id<A>>, Option<Id<B>>);

fn parse_ids<A, B>(prefix: &str, custom_id: &str) -> Result<Ids<A, B>> {
    let read = || {
        let (first, second) = custom_id.strip_prefix(prefix)?.split_once(':')?;
        Some((first.parse::<u64>().ok()?, second.parse::<u64>().ok()?))
    };
    let (first, second) =
        read().ok_or_else(|| Error::internal("a ticket button with a damaged custom ID"))?;
    Ok((Id::new(first), Id::new(second)))
}

/// `/ticket-panel`.
async fn post_panel(ctx: &Ctx, texts: &Texts) -> Result {
    let staff: Option<RoleId> = ctx.option("staff")?;
    let log: Option<TextChannel> = ctx.option("log")?;
    let text: Option<String> = ctx.option("text")?;
    let button = Button::primary(texts.open.clone(), ids(OPEN, staff, log.map(|log| log.id)));
    let panel = Reply::new()
        .content(text.unwrap_or_else(|| texts.panel.clone()))
        .component(Component::row([button]));
    ctx.channel_id().send(ctx, panel).await?;
    ctx.reply("The panel is posted.").await?;
    Ok(())
}

/// A click on a panel's button.
async fn open(ctx: &ComponentCtx, texts: &Texts) -> Result {
    let (staff, log): (Option<RoleId>, Option<ChannelId>) = parse_ids(OPEN, ctx.custom_id())?;
    let (member, panel) = (ctx.user_id(), ctx.channel_id());
    ctx.defer_ephemeral().await?;
    let username = ctx
        .interaction()
        .user()
        .map_or_else(|| member.to_string(), |user| user.username.to_string());
    let name = format!("ticket-{username}");
    // Discord usernames are unique, so the name says whose ticket it is.
    let open = ctx.guild_id()?.active_threads(ctx).await?;
    if let Some(ticket) = open
        .threads
        .iter()
        .find(|thread| thread.parent_id == Some(panel) && *thread.name == *name)
    {
        return Err(Error::user(format!(
            "You already have an open ticket: {}",
            ticket.id.mention()
        )));
    }
    let thread = panel
        .create_thread(ctx, name)
        .private()
        // Only the staff can add more people.
        .invitable(false)
        .reason("Ticket opened")
        .await?;
    thread.id.add_thread_member(ctx, member).await?;
    let greeting = Reply::new()
        .content(format!(
            "{}{} {}",
            staff.map_or_else(String::new, |staff| format!("{} ", staff.mention())),
            member.mention(),
            texts.greeting
        ))
        .mentions(AllowedMentions::none().users([member]).roles(staff))
        .component(Component::row([Button::danger(
            texts.close.clone(),
            ids(CLOSE, Some(member), log),
        )]));
    thread.id.send(ctx, greeting).await?;
    ctx.reply(format!("Your ticket is open: {}", thread.id.mention()))
        .ephemeral()
        .await?;
    Ok(())
}

/// A click on "Close": by the member who opened the ticket, or the staff.
async fn close(ctx: &ComponentCtx) -> Result {
    let (opener, log): (Option<UserId>, Option<ChannelId>) = parse_ids(CLOSE, ctx.custom_id())?;
    let closer = ctx.user_id();
    let staff = ctx
        .member()
        .is_ok_and(|member| member.has_permission(Permissions::MANAGE_THREADS));
    if opener != Some(closer) && !staff {
        return Err(Error::user(
            "Only the member who opened this ticket or the staff can close it.",
        ));
    }
    let thread = ctx.channel_id();
    // The message is edited before archiving: an archived thread takes no
    // edits.
    ctx.update(format!("Ticket closed by {}.", closer.mention()))
        .clear_components()
        .await?;
    let saved = match log {
        Some(log) => save(ctx, thread, log, opener, closer).await,
        None => Ok(()),
    };
    thread
        .archive(ctx)
        // Only the staff can open it again.
        .locked(true)
        .reason("Ticket closed")
        .await?;
    // The ticket is closed even when its transcript could not be saved.
    saved
}

/// Sends the ticket's transcript to `log`.
async fn save(
    ctx: &ComponentCtx,
    thread: ChannelId,
    log: ChannelId,
    opener: Option<UserId>,
    closer: UserId,
) -> Result {
    let messages = transcript(thread, ctx).limit(TRANSCRIPT).await?;
    let mut text = format!("{} closed by {}", thread.mention(), closer.mention());
    if let Some(opener) = opener {
        text.push_str(&format!(", opened by {}", opener.mention()));
    }
    let reply = Reply::new()
        .content(text)
        .mentions(AllowedMentions::none())
        .file(messages.html_file(format!("ticket-{thread}.html")));
    log.send(ctx, reply).await?;
    Ok(())
}

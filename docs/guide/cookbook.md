# Cookbook

Short, complete bots for the things most servers ask for. Each recipe says
what it does, what the bot needs (gateway intents, permissions), the code,
and the edge cases worth knowing. Every recipe is also an example in
[`examples/examples`](../../examples/examples), compiled and linted with
the rest of the project, so the code below always builds. Run one with:

```sh
RDA_TOKEN=... cargo run -p rda-examples --example cookbook_welcome
```

Set `RDA_DEV_GUILD` to the ID of a test server while you try them, so new
commands show there at once (see [Getting started](getting-started.md#seeing-new-commands-at-once)).

Recipes:

- [Welcome message](#welcome-message)
- [Role menu](#role-menu)
- [Reaction roles](#reaction-roles)
- [Tickets](#tickets)
- [Moderation commands](#moderation-commands)
- [Reminders](#reminders)
- [Leaderboard](#leaderboard)
- [Autocomplete from a list](#autocomplete-from-a-list)
- [Cooldowns](#cooldowns)
- [Translated commands and replies](#translated-commands-and-replies)
- [A database](#a-database)

## Welcome message

Greets every member who joins with an embed. The message goes to the
channel in the `WELCOME_CHANNEL` environment variable when it is set, and
otherwise to the server's system channel (the one Discord posts its own
join messages in, set under Server Settings › Overview).

**Needs:** the **Server Members** intent. It is privileged: turn it on in
the Developer Portal (Bot › Privileged Gateway Intents), or the bot stops
at start-up with an error that says so. The handler asks for the intent by
itself. In the welcome channel the bot needs View Channel, Send Messages
and Embed Links.

<!-- file: examples/examples/cookbook_welcome.rs -->
```rust
//! Cookbook: greets every member who joins with an embed, in the channel
//! named by `WELCOME_CHANNEL` or else in the server's system channel.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_welcome
//! ```

use std::sync::Arc;

use rda::prelude::*;

/// The channel set in `WELCOME_CHANNEL`, if any; it wins over the system
/// channel of every server.
struct WelcomeChannel(Option<ChannelId>);

#[rda::main]
async fn main() -> Result {
    let configured = std::env::var("WELCOME_CHANNEL")
        .ok()
        .and_then(|id| id.parse().ok());
    Client::from_env()?
        .state(WelcomeChannel(configured))
        // A `GuildMemberAdd` handler adds the Server Members intent by
        // itself; it must also be turned on in the Developer Portal.
        .on(
            async |member: GuildMemberAdd,
                   cache: Arc<Cache>,
                   ctx: EventCtx,
                   State(welcome): State<WelcomeChannel>| {
                // The server's system channel, where Discord posts its own
                // join messages, comes from the cache.
                let system = || cache.guild(member.guild_id)?.structure().guild()?.system_channel_id;
                let Some(channel) = welcome.0.or_else(system) else {
                    return Ok(());
                };
                let embed = Embed::new()
                    // The member's display name and avatar at the top.
                    .author(&member.user)
                    .title("Welcome!")
                    .description(format!(
                        "Glad to have you here, {}. Say hello and have a look around.",
                        member.user.id.mention()
                    ))
                    .color(Color::GREEN);
                channel.send(&ctx, embed).await?;
                Ok(())
            },
        )
        .run()
        .await
}
```

Notes:

- A server without a system channel, and no `WELCOME_CHANNEL`, gets no
  message. To let each server pick its own channel, keep it in
  [per-guild settings](settings.md).
- The mention in the embed shows the member's name but pings nobody: RDA's
  messages ping no one unless you ask for it with `Reply::ping`.
- Members who join while the bot is offline get no welcome; Discord does
  not replay member events.

## Role menu

`/role-menu` posts a select menu with up to four roles. Members pick the
roles they want; the bot adds the picked roles they lack and removes the
offered roles they unpicked. The menu keeps working after the bot
restarts, without a database.

**Needs:** no intents. The bot needs **Manage Roles**, and every offered
role must be **below the bot's highest role**: Discord lets a bot give out
only roles under its own. `/role-menu` is shown by default to members with
Manage Roles (`default_permissions`); server admins can change that in
Server Settings › Integrations.

<!-- file: examples/examples/cookbook_role_menu.rs -->
```rust
//! Cookbook: a role menu. `/role-menu` posts a select menu of up to four
//! roles; members pick the roles they want, and the bot adds and removes
//! roles to match. The menu keeps working after a restart.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_role_menu
//! ```

use rda::interaction::component::IdSegment;
use rda::prelude::*;

/// The roles of one menu, carried in the menu's custom ID, so a click
/// needs no database and works after a restart.
struct MenuRoles(Vec<RoleId>);

impl IdSegment for MenuRoles {
    // Four IDs of up to 20 digits and three dots: the custom ID stays
    // within Discord's 100 characters.
    const MAX_LEN: usize = 4 * 20 + 3;

    fn write(&self, out: &mut String) {
        let ids: Vec<String> = self.0.iter().map(|id| id.to_string()).collect();
        out.push_str(&ids.join("."));
    }

    fn parse(text: &str) -> Option<Self> {
        let ids = text.split('.').map(|id| id.parse().ok());
        Some(Self(ids.collect::<Option<Vec<_>>>()?))
    }
}

/// Posts a menu where members pick their own roles
#[command(
    name = "role-menu",
    guild_only,
    default_permissions = MANAGE_ROLES,
    bot_permissions = MANAGE_ROLES,
)]
async fn role_menu(
    ctx: Ctx,
    #[option(desc = "A role to offer")] first: Role,
    #[option(desc = "A role to offer")] second: Option<Role>,
    #[option(desc = "A role to offer")] third: Option<Role>,
    #[option(desc = "A role to offer")] fourth: Option<Role>,
) -> Result {
    let roles: Vec<Role> = [Some(first), second, third, fourth]
        .into_iter()
        .flatten()
        .collect();
    let guild = ctx.guild_id()?;
    for role in &roles {
        // Roles of integrations and `@everyone` cannot be given to anyone.
        rda::ensure!(
            !role.managed && !role.is_everyone(guild),
            "{} cannot be handed out.",
            role.name
        );
    }
    let ids = MenuRoles(roles.iter().map(|role| role.id).collect());
    let menu = Select::string(pick_roles::id(ids))
        .options(
            roles
                .iter()
                .map(|role| SelectOption::new(role.name.to_string(), role.id.to_string())),
        )
        .placeholder("Pick your roles")
        // Picking none removes all of them.
        .min(0)
        .max(roles.len() as u8);
    ctx.reply("Choose the roles you want:")
        .component(Component::row([menu]))
        .await?;
    Ok(())
}

/// A member changed their choice in a role menu.
#[component("roles:{offered}")]
async fn pick_roles(
    ctx: ComponentCtx,
    offered: MenuRoles,
    Selected(picked): Selected<RoleId>,
) -> Result {
    let guild = ctx.guild_id()?;
    let user = ctx.user_id();
    let member = ctx
        .interaction()
        .member()
        .or_user("This menu only works in a server.")?;
    let (mut added, mut removed) = (0, 0);
    for role in offered.0 {
        let has = member.has_role(role);
        let wants = picked.contains(&role);
        if wants && !has {
            guild.add_role(&ctx, user, role).reason("Role menu").await?;
            added += 1;
        } else if has && !wants {
            guild
                .remove_role(&ctx, user, role)
                .reason("Role menu")
                .await?;
            removed += 1;
        }
    }
    ctx.reply(format!("Done: {added} added, {removed} removed."))
        .ephemeral()
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands(role_menu)
        .components(pick_roles)
        .run()
        .await
}
```

Notes:

- The handler is routed by the custom ID template `roles:{offered}`, and
  the menu's roles travel in the custom ID itself through a small
  `IdSegment` type. Nothing lives in memory, so a restart changes nothing.
  Discord's custom IDs hold up to 100 characters, which fits four role IDs;
  the macro checks the bound at compile time from `MAX_LEN`. For more
  roles, post several menus, or keep the list in a
  [store](settings.md#a-store) and put only its key in the custom ID.
- The member's current roles come with the click
  (`ctx.interaction().member()`), so no request is needed to compare.
  `GuildIdExt::add_role` and `remove_role` send one change each, with the
  reason in the audit log.
- A role at or above the bot's highest role makes Discord refuse the
  change; the user then sees RDA's "Something went wrong" message and the
  error is in your logs. Move the bot's role above the offered roles.
- If a role is deleted, its option stays in old menus and the change
  fails; post a new menu.

## Reaction roles

Members get a role by reacting to a message: 🎮 gives the role in
`GAMES_ROLE`, 📰 the role in `NEWS_ROLE`, on the message whose ID is in
`ROLES_MESSAGE`. Removing the reaction removes the role. Post the message
yourself (or with the bot), add the two reactions so members only have
to click them, and copy its ID (Developer Mode, then right-click › Copy
Message ID).

**Needs:** the **Guild Message Reactions** intent, which the plugin asks
for by itself (it is not privileged). The bot needs **Manage Roles**, and
both roles must be **below the bot's highest role**.

<!-- file: examples/examples/cookbook_reaction_roles.rs -->
```rust
//! Cookbook: reaction roles. Members react to the message `ROLES_MESSAGE`
//! with 🎮 or 📰 to get the role in `GAMES_ROLE` or `NEWS_ROLE`; removing
//! the reaction removes the role again.
//!
//! ```text
//! RDA_TOKEN=... ROLES_MESSAGE=... GAMES_ROLE=... NEWS_ROLE=... \
//!     cargo run -p rda-examples --example cookbook_reaction_roles
//! ```

use rda::plugin::ReactionRoles;
use rda::prelude::*;

/// The ID in the environment variable `name`.
fn id_from_env<T: std::str::FromStr>(name: &str) -> Result<T> {
    std::env::var(name)
        .ok()
        .and_then(|text| text.parse().ok())
        .or_user(format!("Set {name} to the ID to use."))
}

#[rda::main]
async fn main() -> Result {
    let message: MessageId = id_from_env("ROLES_MESSAGE")?;
    Client::from_env()?
        // The plugin asks for the reaction intent by itself.
        .plugin(
            ReactionRoles::new()
                .message(message)
                .bind("🎮", id_from_env("GAMES_ROLE")?)
                .bind("📰", id_from_env("NEWS_ROLE")?),
        )
        .run()
        .await
}
```

Notes:

- `ReactionRoles` is a [plugin](commands.md#plugins): chain
  more `.message(id)` calls with their own `.bind(..)`s for more
  messages. `.mode(ReactionRoleMode::Unique)` makes a message hand out
  one of its roles at a time (picking a color removes the old one), and
  `ReactionRoleMode::AddOnly` keeps the role when the reaction goes.
- Custom emojis are bound by ID: `.bind(EmojiId::new(..)?, role)`, or
  `.bind("name:id", role)`.
- The reaction events carry the message and emoji, so the plugin works
  without the message cache and in any channel. Reactions by bots,
  including the bot's own, are ignored.
- Discord does not replay reactions made while the bot is offline; those
  members get their role the next time they react. Compared to the
  [role menu](#role-menu), reactions are quicker to set up, while the menu
  shows the roles by name and needs no intent.

## Tickets

`/ticket-panel` posts an "Open a ticket" button. A click opens a private
thread in that channel with the member who clicked, and posts a "Close"
button in it. Only the member who opened the ticket, or staff, can close
it; closing archives and locks the thread.

**Needs:** no intents. In the panel's channel, which must be a normal text
channel (Discord allows private threads only there), the bot needs
**Create Private Threads**, **Send Messages in Threads** and **Manage
Threads** (to lock the thread). "Staff" means members with Manage Threads:
they see every private thread in the channel without being added.

<!-- file: examples/examples/cookbook_tickets.rs -->
```rust
//! Cookbook: a ticket system. `/ticket-panel` posts an "Open a ticket"
//! button; a click opens a private thread with the member, and a "Close"
//! button that only the member who opened it or staff can use archives
//! and locks it.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_tickets
//! ```

use rda::prelude::*;

/// Posts the button that opens tickets
#[command(
    name = "ticket-panel",
    guild_only,
    default_permissions = MANAGE_THREADS,
    bot_permissions = CREATE_PRIVATE_THREADS | SEND_MESSAGES_IN_THREADS | MANAGE_THREADS,
)]
async fn ticket_panel(ctx: Ctx) -> Result {
    ctx.reply("Need help? Open a ticket and the team will answer you privately.")
        .component(Component::row([Button::primary(
            "Open a ticket",
            open_ticket::id(),
        )]))
        .await?;
    Ok(())
}

/// A click on "Open a ticket": a private thread in the panel's channel.
#[component("ticket-open")]
async fn open_ticket(ctx: ComponentCtx) -> Result {
    let opener = ctx.user_id();
    let channel = ctx.channel_id();
    let name = format!(
        "ticket-{}",
        ctx.interaction()
            .user()
            .map_or("member", |user| &user.username)
    );
    let thread = channel
        .create_thread(&ctx, name)
        .private()
        // Only staff can add more people.
        .invitable(false)
        .reason("Ticket opened")
        .await?;
    // A private thread is visible to its members and to everyone with
    // Manage Threads: add the member, staff sees it already.
    thread.id.add_thread_member(&ctx, opener).await?;
    thread
        .id
        .send(
            &ctx,
            Reply::new()
                .content(format!(
                    "{} Tell us what you need; staff will be with you soon.",
                    opener.mention()
                ))
                .component(Component::row([Button::danger(
                    "Close",
                    close_ticket::id(opener),
                )])),
        )
        .await?;
    ctx.reply(format!("Your ticket is open: {}", thread.id.mention()))
        .ephemeral()
        .await?;
    Ok(())
}

/// A click on "Close". The custom ID carries who opened the ticket, so
/// the check works after a restart too.
#[component("ticket-close:{opener}")]
async fn close_ticket(ctx: ComponentCtx, opener: UserId) -> Result {
    let staff = ctx
        .member()
        .is_ok_and(|member| member.has_permission(Permissions::MANAGE_THREADS));
    rda::ensure!(
        ctx.user_id() == opener || staff,
        "Only the member who opened this ticket or staff can close it."
    );
    let thread = ctx.channel_id();
    // Edit the message before archiving: an archived thread takes no edits.
    ctx.update(format!("Ticket closed by {}.", ctx.user_id().mention()))
        .clear_components()
        .await?;
    thread
        .archive(&ctx)
        // Locked: only staff can reopen it.
        .locked(true)
        .reason("Ticket closed")
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands(ticket_panel)
        .components((open_ticket, close_ticket))
        .run()
        .await
}
```

Notes:

- Both buttons work after a restart: "Open a ticket" has a fixed custom ID,
  and "Close" carries the opener's user ID in its custom ID, so the check
  needs no stored state.
- The staff check reads the clicker's permissions in the thread from the
  click itself (`member.has_permission(..)`, which counts Administrator
  as every permission); Discord has already applied the channel's
  overwrites.
- The ticket is not counted or remembered. To allow one open ticket per
  member, keep the open threads in a [store](settings.md#a-store) and look
  there before creating a new one.
- A locked thread can only be reopened by members with Manage Threads.
  Threads are archived by Discord too after a period without messages;
  sending a message in an archived thread that is not locked reopens it.

## Moderation commands

`/ban`, `/kick` and `/timeout` ask the moderator to confirm with buttons,
write who did it and why into the audit log, are shown by default only to
members with the matching permission, and refuse members the moderator
does not outrank.

**Needs:** no intents. The bot needs **Ban Members**, **Kick Members** and
**Moderate Members** (for timeouts), and its highest role must be above the
target's highest role.

<!-- file: examples/examples/cookbook_moderation.rs -->
```rust
//! Cookbook: `/ban`, `/kick` and `/timeout`, each confirmed with buttons
//! first, with the reason in the audit log, visible by default only to
//! members with the matching permission, and refused for members the
//! moderator or the bot does not outrank.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_moderation
//! ```

use std::sync::Arc;

use rda::prelude::*;

/// Fails with a message for the moderator unless both they and the bot
/// may do `action` to `target`: nobody acts on themselves or on the
/// owner, and only on members below their own highest role. Discord
/// checks the bot's rank itself, but not the moderator's.
fn check_target(ctx: &Ctx, cache: &Cache, target: &Member, action: ModerationAction) -> Result {
    let name = target.display_name();
    if let Some(block) = target.moderation_block_by(ctx, cache, ctx.member()?, action)? {
        rda::bail!(
            "{}",
            match block {
                ModerationBlock::TargetIsSelf => "You cannot do that to yourself.".to_owned(),
                ModerationBlock::TargetIsOwner =>
                    "Nobody can do that to the server owner.".to_owned(),
                ModerationBlock::RoleHierarchy { .. } =>
                    format!("{name} has a role as high as or higher than yours."),
                other => format!("You cannot do that to {name}: {other}."),
            }
        );
    }
    if let Some(block) = target.moderation_block(ctx, cache, action)? {
        rda::bail!("I cannot do that to {name}: {block}.");
    }
    Ok(())
}

/// The audit log reason: who did it, and why. Discord keeps up to 512
/// characters.
fn audit_reason(ctx: &Ctx, reason: Option<&str>) -> String {
    let reason = reason.unwrap_or("No reason given");
    format!("{} ({}): {reason}", ctx.user().username, ctx.user_id())
        .chars()
        .take(512)
        .collect()
}

/// Bans a member
#[command(guild_only, permissions = BAN_MEMBERS)]
async fn ban(
    ctx: Ctx,
    cache: Arc<Cache>,
    #[option(desc = "Who to ban")] member: Member,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
    #[option(desc = "Delete their messages of the last days", min = 0, max = 7)]
    delete_days: Option<i64>,
) -> Result {
    check_target(&ctx, &cache, &member, ModerationAction::Ban)?;
    let question = format!("Ban {}?", member.display_name());
    if !ctx.confirm(question).yes("Ban").danger().await? {
        ctx.followup("Nobody was banned.").ephemeral().await?;
        return Ok(());
    }
    let delete = days(delete_days.unwrap_or(0).unsigned_abs());
    ctx.guild_id()?
        .ban(&ctx, member.id())
        .delete_messages(delete)
        .reason(audit_reason(&ctx, reason.as_deref()))
        .await?;
    ctx.followup(format!("Banned {}.", member.display_name()))
        .await?;
    Ok(())
}

/// Kicks a member
#[command(guild_only, permissions = KICK_MEMBERS)]
async fn kick(
    ctx: Ctx,
    cache: Arc<Cache>,
    #[option(desc = "Who to kick")] member: Member,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
) -> Result {
    check_target(&ctx, &cache, &member, ModerationAction::Kick)?;
    let question = format!("Kick {}?", member.display_name());
    if !ctx.confirm(question).yes("Kick").danger().await? {
        ctx.followup("Nobody was kicked.").ephemeral().await?;
        return Ok(());
    }
    ctx.guild_id()?
        .kick(&ctx, member.id())
        .reason(audit_reason(&ctx, reason.as_deref()))
        .await?;
    ctx.followup(format!("Kicked {}.", member.display_name()))
        .await?;
    Ok(())
}

/// Times a member out
#[command(guild_only, permissions = MODERATE_MEMBERS)]
async fn timeout(
    ctx: Ctx,
    cache: Arc<Cache>,
    #[option(desc = "Who to time out")] member: Member,
    #[option(desc = "For how long, such as 10m, 2h or 1d")] duration: Duration,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
) -> Result {
    // Discord allows timeouts of up to 28 days.
    rda::ensure!(
        !duration.is_zero() && duration <= days(28),
        "A timeout lasts from one second up to 28 days."
    );
    check_target(&ctx, &cache, &member, ModerationAction::Timeout)?;
    // Shown as "in 2 hours", in each reader's language and kept current.
    let ends = (ctx.now() + duration).relative();
    let question = format!("Time out {}? It ends {ends}.", member.display_name());
    if !ctx.confirm(question).yes("Time out").danger().await? {
        ctx.followup("Nobody was timed out.").ephemeral().await?;
        return Ok(());
    }
    ctx.guild_id()?
        .timeout(&ctx, member.id(), duration)
        .reason(audit_reason(&ctx, reason.as_deref()))
        .await?;
    ctx.followup(format!(
        "Timed out {}; it ends {ends}.",
        member.display_name()
    ))
    .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands((ban, kick, timeout))
        .run()
        .await
}
```

Notes:

- `permissions = BAN_MEMBERS` sets three things at once. As
  `default_permissions` it only hides a command; server admins can show
  it to anyone. As `user_permissions` it is the real check: it runs on
  every use, from the permissions Discord sends with the interaction. As
  `bot_permissions` it checks the bot's own permissions in the channel.
  See [Required permissions](commands.md#required-permissions).
- Discord enforces the role hierarchy for the **bot** only: it cannot ban,
  kick or time out members whose highest role is at or above its own. For
  the **moderator**, Discord checks nothing (the bot does the work), so
  `check_target` asks both: `moderation_block_by` for the moderator and
  `moderation_block` for the bot (`ModerationExt`, in the prelude). Each
  returns the first rule in the way as a `ModerationBlock` (the target is
  the actor or the owner, a missing permission, an Administrator who
  cannot be timed out, or the role hierarchy), ordering roles as Discord
  does (by position, then the lower ID first among equal positions) and
  letting the owner outrank everyone. See
  [Who may act on whom](commands.md#who-may-act-on-whom). The
  permission preflight (on by default) checks the bot's side again from
  the cache before each request.
- Nobody can time out a member with the Administrator permission or the
  server owner; Discord refuses. A timeout lasts at most 28 days.
- `ctx.confirm` answers "no" when nobody clicks within a minute. Its
  question is ephemeral; the result is posted with `ctx.followup`, which
  everyone in the channel sees.
- Audit log reasons are cut to Discord's 512 characters. A ban can delete
  up to 7 days of the member's messages.
- `Member` options only accept members of the server. To ban someone who
  already left, take a `UserId` option and skip the role check.

## Reminders

`/remind` sends the user a reminder in the same channel after a time
such as `10m`, `2h` or `1d` (a `Duration` option). The reminder is a background job saved in a store on disk, so it
is sent even if the bot restarts in between.

**Needs:** no intents. In the channel, the bot needs Send Messages. The
store is one file (`data/reminders.redb`), opened by one process at a
time; it needs the `local-store` feature of `rda`, and `serde` for the
job's payload:

```toml
[dependencies]
rda = { version = "0.1", features = ["local-store"] }
serde = { version = "1", features = ["derive"] }
```

<!-- file: examples/examples/cookbook_reminders.rs -->
```rust
//! Cookbook: `/remind` sends a reminder later, as a background job saved
//! in a store on disk, so a reminder is not lost when the bot restarts
//! before it is due.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_reminders
//! ```

use rda::jobs::Jobs;
use rda::prelude::*;

/// What a reminder job needs. It is saved in the store, so keep its form
/// compatible: give fields added later `#[serde(default)]`.
#[derive(serde::Serialize, serde::Deserialize)]
struct Reminder {
    channel: ChannelId,
    user: UserId,
    text: String,
}

/// Sends a reminder. Retried with a growing wait if Discord fails.
#[job(max_attempts = 5, timeout = secs(30))]
async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
    let user = reminder.user.mention();
    reminder
        .channel
        .send(
            &ctx,
            // Messages ping nobody by default; this one may ping the user.
            Reply::new()
                .content(format!(
                    "{user}, you asked me to remind you: {}",
                    reminder.text
                ))
                .ping(user),
        )
        .await?;
    Ok(())
}

/// Reminds you of something later
#[command(name = "remind")]
async fn remind_me(
    ctx: Ctx,
    State(jobs): State<Jobs>,
    #[option(desc = "When, such as 10m, 2h or 1d")] after: Duration,
    #[option(desc = "What to remind you of", max_length = 500)] text: String,
) -> Result {
    rda::ensure!(
        after >= mins(1) && after <= days(7),
        "Pick a time from one minute up to a week."
    );
    let channel = ctx.channel_id();
    let reminder = Reminder {
        channel,
        user: ctx.user_id(),
        text,
    };
    jobs.enqueue(remind, reminder).after(after).await?;
    // Shown as "in 2 hours", in the user's language and kept current.
    let due = (ctx.now() + after).relative();
    ctx.reply(format!("I'll remind you {due}."))
        .ephemeral()
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        // The store: one file on disk, opened by one process at a time.
        .store(Store::local("data/reminders.redb")?)
        // The client runs the jobs in the store, including those saved
        // before a restart.
        .jobs(remind)
        .commands(remind_me)
        .run()
        .await
}
```

Notes:

- Jobs run at least once: a bot that stops while sending can send a
  reminder twice after the restart. For reminders that is fine; see
  [Background jobs](jobs.md#failures-and-retries) for work that must not
  repeat.
- A reminder that came due while the bot was offline is sent when it
  starts again. Its payload is read back by newer builds of the bot, so
  give fields added later `#[serde(default)]`.
- The reminder pings the user on purpose (`Reply::ping`); without it the
  mention would only show the name.
- If the channel is deleted or the bot loses access, sending fails and the
  job is retried up to `max_attempts` times before it moves to the dead
  jobs.
- For a bot of several processes, use a shared store such as
  `Store::redis(..)` instead of a file.

## Leaderboard

Counts the messages each member sends and shows the most active members
of the server with `/leaderboard`, ten per page, with buttons to turn the
pages.

**Needs:** the **Server Messages** intent (`GUILD_MESSAGES`), which the
`MessageCreate` handler asks for by itself. It is not privileged, and
counting needs no message text, so the privileged Message Content intent
is not needed. The bot needs View Channel in the channels it should count.

<!-- file: examples/examples/cookbook_leaderboard.rs -->
```rust
//! Cookbook: counts the messages each member sends and shows the most
//! active members with `/leaderboard`, ten per page, with buttons to turn
//! the pages.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_leaderboard
//! ```

use std::collections::HashMap;
use std::sync::Mutex;

use rda::prelude::*;

/// Messages per member of every server. In memory, so the counts start
/// over when the bot restarts; a real bot would keep them in a database.
#[derive(Default)]
struct Activity(Mutex<HashMap<(GuildId, UserId), u64>>);

/// Shows the most active members of this server
#[command(guild_only)]
async fn leaderboard(ctx: Ctx, State(activity): State<Activity>) -> Result {
    let guild = ctx.guild_id()?;
    let mut ranking: Vec<(UserId, u64)> = activity
        .0
        .lock()
        .expect("activity lock")
        .iter()
        .filter(|((server, _), _)| *server == guild)
        .map(|((_, user), count)| (*user, *count))
        .collect();
    rda::ensure!(!ranking.is_empty(), "Nobody has written anything yet.");
    ranking.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
    let pages: Vec<Embed> = ranking
        .chunks(10)
        .enumerate()
        .map(|(page, members)| {
            let lines: Vec<String> = members
                .iter()
                .enumerate()
                .map(|(row, (user, count))| {
                    format!(
                        "**{}.** {} · {count} messages",
                        page * 10 + row + 1,
                        user.mention()
                    )
                })
                .collect();
            Embed::new()
                .title("Most active members")
                .description(lines.join("\n"))
                .color(Color::BLURPLE)
        })
        .collect();
    // One page is sent without buttons; more get first, previous, next
    // and last buttons until nobody clicked for five minutes.
    ctx.paginate(pages).await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands(leaderboard)
        .state(Activity::default())
        // Counting needs no message text, so no privileged intent.
        .on(async |message: MessageCreate, State(activity): State<Activity>| {
            if let Some(guild) = message.guild_id
                && !message.author.is_bot()
            {
                let mut counts = activity.0.lock().expect("activity lock");
                *counts.entry((guild, message.author.id)).or_default() += 1;
            }
            Ok(())
        })
        .run()
        .await
}
```

Notes:

- The counts live in memory (`State`) and start over at every restart.
  Keep them in a database for a real leaderboard; the command stays the
  same.
- `ctx.paginate(pages)` shows the first page with first, previous, next
  and last buttons. Only the user who ran the command can turn the pages,
  and the buttons are removed after five minutes without clicks. With many
  pages, `Paginator::lazy` makes each page only when it is shown. See
  [Confirmations and pages](components-and-modals.md#confirmations-and-pages).
- Members who left the server still show, by their mention. Messages of
  other bots are not counted; the bot's own messages never reach its
  handlers.

## Autocomplete from a list

`/timezone` suggests time zones while the user types, names that start
with the typed text first, then names that contain it.

**Needs:** no intents and no permissions.

<!-- file: examples/examples/cookbook_autocomplete.rs -->
```rust
//! Cookbook: `/timezone` suggests time zones from a fixed list while the
//! user types, best matches first.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_autocomplete
//! ```

use rda::interaction::autocomplete::filter_by;
use rda::prelude::*;

/// The list to suggest from: (what the user sees, the value sent back).
const ZONES: &[(&str, &str)] = &[
    ("Amsterdam (Europe)", "Europe/Amsterdam"),
    ("Berlin (Europe)", "Europe/Berlin"),
    ("Chicago (America)", "America/Chicago"),
    ("Lagos (Africa)", "Africa/Lagos"),
    ("London (Europe)", "Europe/London"),
    ("Los Angeles (America)", "America/Los_Angeles"),
    ("New York (America)", "America/New_York"),
    ("Paris (Europe)", "Europe/Paris"),
    ("São Paulo (America)", "America/Sao_Paulo"),
    ("Seoul (Asia)", "Asia/Seoul"),
    ("Singapore (Asia)", "Asia/Singapore"),
    ("Sydney (Australia)", "Australia/Sydney"),
    ("Tokyo (Asia)", "Asia/Tokyo"),
    ("Vienna (Europe)", "Europe/Vienna"),
    ("Zurich (Europe)", "Europe/Zurich"),
];

/// Names that start with what was typed first, then names that contain
/// it; at most 25, Discord's limit.
async fn complete_zone(_ctx: AutocompleteCtx, typed: String) -> Vec<(&'static str, String)> {
    filter_by(ZONES.iter().copied(), &typed, |(name, _)| name)
        .into_iter()
        .map(|(name, value)| (name, value.to_owned()))
        .collect()
}

/// Sets your time zone
#[command]
async fn timezone(
    ctx: Ctx,
    #[option(desc = "Start typing a city", autocomplete = complete_zone)] zone: String,
) -> Result {
    // Discord lets the user send any text; accept only values of the list.
    let (name, _) = ZONES
        .iter()
        .find(|(_, value)| *value == zone)
        .or_user("Pick one of the suggested time zones.")?;
    ctx.reply(format!("Your time zone is now {name}."))
        .ephemeral()
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?.commands(timezone).run().await
}
```

Notes:

- A suggestion has a name the user sees and a value the command gets;
  here the value is the IANA time zone name.
- Discord shows at most 25 suggestions, and the completer must answer
  within about 2.5 seconds, so keep it to in-memory lookups.
- The user can ignore the suggestions and send any text, so the command
  checks the value against the list again.
- For a fixed list of up to 25 values, a `#[derive(Choice)]` enum is
  simpler and needs no completer. See
  [Autocomplete](commands.md#autocomplete) for reading other options from
  the completer and for who gets suggestions.

## Cooldowns

`/daily` works once a day per user, `/fortune` three times a minute per
channel, and `/suggest` has a cooldown that only counts uses that went
through.

**Needs:** no intents and no permissions.

<!-- file: examples/examples/cookbook_cooldowns.rs -->
```rust
//! Cookbook: cooldowns. `/daily` once a day per user, `/fortune` three
//! times a minute per channel, and `/suggest`, whose cooldown only counts
//! uses that went through.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_cooldowns
//! ```

use rda::interaction::cooldown::Cooldown;
use rda::prelude::*;

/// Collects your daily reward
#[command(cooldown = per_user(hours(24)))]
async fn daily(ctx: Ctx) -> Result {
    ctx.reply("You collected 100 coins. Come back tomorrow!")
        .await?;
    Ok(())
}

/// Tells your fortune
#[command(cooldown = per_channel(mins(1)).uses(3))]
async fn fortune(ctx: Ctx) -> Result {
    const FORTUNES: &[&str] = &[
        "A pleasant surprise is waiting for you.",
        "Today is a good day to finish what you started.",
        "Someone will ask you for advice soon.",
    ];
    // Not random, but different for every use.
    let index = ctx.id().get() % FORTUNES.len() as u64;
    ctx.reply(FORTUNES[index as usize]).await?;
    Ok(())
}

/// The cooldowns a handler checks itself, kept in the bot's state so
/// their counts last between uses.
struct Cooldowns {
    suggest: Cooldown,
}

/// Sends a suggestion to the team
#[command(guild_only)]
async fn suggest(
    ctx: Ctx,
    State(cooldowns): State<Cooldowns>,
    #[option(desc = "Your idea", max_length = 1000)] idea: String,
) -> Result {
    // A suggestion that is rejected does not use up the cooldown, because
    // the check comes after the validation.
    rda::ensure!(
        idea.split_whitespace().count() >= 3,
        "Please describe your idea in a few words."
    );
    ctx.check_cooldown(&cooldowns.suggest).await?;
    ctx.reply("Thanks, the team will read your suggestion.")
        .ephemeral()
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands((daily, fortune, suggest))
        .state(Cooldowns {
            suggest: Cooldown::per_member(mins(10)),
        })
        .run()
        .await
}
```

Notes:

- A user on cooldown is told how long to wait, and the command does not
  run. The scopes are `per_user`, `per_member` (per user per server),
  `per_channel`, `per_guild` and `global`; `.uses(n)` allows `n` uses per
  period.
- `ctx.check_cooldown(..)` counts a use where the handler calls it, so
  input that is rejected before it costs nothing. The `Cooldown` must live
  as long as the bot (here in `State`), or its counts are lost.
- Cooldowns are counted in the process's memory and start over at a
  restart: a daily reward that matters needs `.shared()`, which counts in
  the client's store (shared by every process, and kept across restarts
  with a store on disk or Redis). See [Checks and cooldowns](commands.md#checks-and-cooldowns).

## Translated commands and replies

`/greet` replies in the user's language, or in the server's language when
everyone should read it. In German the command is shown as `/hallo`.

**Needs:** no intents and no permissions. The `i18n` feature of `rda`:

```toml
[dependencies]
rda = { version = "0.1", features = ["i18n"] }
```

The texts are [Fluent](https://projectfluent.org) files, one folder per
Discord locale. English, the default locale, holds the replies; the
command's English name and description are in the code:

<!-- file: examples/locales/cookbook/en-US/cookbook.ftl -->
```ftl
# Replies of the cookbook_i18n example. The command's English name and
# description are in the code; translations add the other languages.
greeting = Hello, { $user }! Nice to see you.
greeting-public = Everyone, say hello to { $user }!
```

The German folder translates the command, its option and the replies:

<!-- file: examples/locales/cookbook/de/cookbook.ftl -->
```ftl
# The command, translated: Discord shows these names and descriptions to
# users whose client is set to German.
cmd-greet-name = hallo
cmd-greet-desc = Begrüßt dich
cmd-greet-opt-public-name = öffentlich
cmd-greet-opt-public-desc = Für alle im Kanal sichtbar

# The replies.
greeting = Hallo, { $user }! Schön, dich zu sehen.
greeting-public = Alle zusammen, sagt { $user } Hallo!
```

<!-- file: examples/examples/cookbook_i18n.rs -->
```rust
//! Cookbook: a command and its replies in English and German, from the
//! Fluent files in `examples/locales/cookbook`. Discord shows the command
//! as `/hallo` to users whose client is set to German.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_i18n
//! ```

use rda::prelude::*;

// Reads `locales/cookbook/<locale>/*.ftl` at compile time and makes a
// struct per message: `greeting` becomes `msg::Greeting`.
rda::i18n!("locales/cookbook");

/// Greets you
#[command]
async fn greet(
    ctx: Ctx,
    #[option(desc = "Visible to everyone in the channel")] public: Option<bool>,
) -> Result {
    let user = ctx.user_id().mention().to_string();
    if public.unwrap_or(false) {
        // Everyone reads it: in the server's language, not the user's.
        ctx.reply(ctx.t_guild(msg::GreetingPublic { user: &user }))
            .await?;
    } else {
        // In the user's own language, falling back to English.
        ctx.reply(ctx.t(msg::Greeting { user: &user }))
            .ephemeral()
            .await?;
    }
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        .commands(greet)
        .locales(msg::locales()?)
        .run()
        .await
}
```

Notes:

- `ctx.t(..)` picks the user's language (`ctx.locale()`) and
  `ctx.t_guild(..)` the server's (`ctx.guild_locale()`), for messages
  everyone reads; both fall back to the default locale.
  `Locales::translate` (take `State<Locales>`) translates into any
  locale.
- A misspelled message or a missing `$variable` does not compile: the
  `msg` structs come from the default locale's files. `rda i18n check`
  also checks the other languages, for CI.
- Command texts follow their keys: `cmd-<command>-name`, `-desc`, and
  `cmd-<command>-opt-<option>-name` and `-desc`. Translated names must
  still be lowercase; the client refuses to build otherwise.
- RDA's own texts (cooldowns, missing permissions, "Something went wrong")
  can be translated too. See [Translations](commands.md#translations).

## A database

Keeps points per member in PostgreSQL. The connection pool is shared
state: the client gets it once with `.state(pool)`, and every handler
that needs the database takes it as a `State<PgPool>` parameter, the
same way as any other shared value (see
[Shared state](commands.md#shared-state)).

This recipe uses [sqlx](https://crates.io/crates/sqlx), a crate of its
own that RDA does not depend on, so unlike the other recipes it is not
compiled with the project; check sqlx's documentation for the version
you use. Any database client with a cloneable pool (sqlx with SQLite or
MySQL, `deadpool-postgres`, `diesel-async`, ...) fits the same pattern.

**Needs:** no intents. A PostgreSQL database whose URL is in
`DATABASE_URL`, with this table:

```sql
CREATE TABLE points (
    guild_id BIGINT NOT NULL,
    user_id  BIGINT NOT NULL,
    points   BIGINT NOT NULL DEFAULT 0,
    PRIMARY KEY (guild_id, user_id)
);
```

```toml
[dependencies]
rda = "0.1"
sqlx = { version = "0.8", features = ["runtime-tokio", "postgres"] }
```

```rust,ignore
use rda::prelude::*;
use sqlx::PgPool;

/// PostgreSQL has no unsigned 64-bit type. Discord IDs fit in an `i64`,
/// so they are stored as `BIGINT` with the same bits.
fn db_id(id: u64) -> i64 {
    id.cast_signed()
}

/// Shows how many points you have
#[command(guild_only)]
async fn points(ctx: Ctx, State(db): State<PgPool>) -> Result {
    let guild = ctx.guild_id()?;
    let points: Option<i64> =
        sqlx::query_scalar("SELECT points FROM points WHERE guild_id = $1 AND user_id = $2")
            .bind(db_id(guild.get()))
            .bind(db_id(ctx.user_id().get()))
            .fetch_optional(&*db)
            .await?;
    ctx.reply(format!("You have {} points.", points.unwrap_or(0)))
        .ephemeral()
        .await?;
    Ok(())
}

/// Gives a member points
#[command(guild_only, permissions = MANAGE_GUILD)]
async fn give(
    ctx: Ctx,
    State(db): State<PgPool>,
    #[option(desc = "Who gets the points")] member: UserId,
    #[option(desc = "How many (default 1)", min = 1, max = 1000, default = 1)] amount: i64,
) -> Result {
    let guild = ctx.guild_id()?;
    let total: i64 = sqlx::query_scalar(
        "INSERT INTO points (guild_id, user_id, points) VALUES ($1, $2, $3)
         ON CONFLICT (guild_id, user_id) DO UPDATE SET points = points.points + $3
         RETURNING points",
    )
    .bind(db_id(guild.get()))
    .bind(db_id(member.get()))
    .bind(amount)
    .fetch_one(&*db)
    .await?;
    ctx.reply(format!("{} now has {total} points.", member.mention()))
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    let url = std::env::var("DATABASE_URL")
        .context("set DATABASE_URL to the PostgreSQL connection URL")?;
    // Connects before the bot logs in, so a wrong URL stops the start.
    let pool = PgPool::connect(&url)
        .await
        .context("cannot connect to the database")?;
    Client::from_env()?
        .state(pool)
        .commands((points, give))
        .run()
        .await
}
```

Notes:

- `State(db): State<PgPool>` gives an `Arc<PgPool>`; pass `&*db` where
  sqlx asks for an executor. The pool hands out connections and is safe
  to use from many handlers at once; there is one pool for the whole
  bot, never one per command.
- A database error passes through `?` like any other: the user sees
  "Something went wrong" with a reference, and the error with the same
  reference goes to the log. Turn expected failures into user errors
  with `.or_user("..")` or `bail!` instead.
- A command that has not answered after 2.5 seconds is deferred
  automatically, so a slow query does not lose the interaction. An
  autocomplete completer cannot be deferred, so keep its queries fast
  or answer from memory.
- Keep the pool in `State<T>` rather than in a global: tests can give
  each test bot its own database, and two bots in one process do not
  share one by accident.
- For data RDA keeps for itself (jobs, persistent View states, sessions),
  use RDA's `Store` (`Store::redis`, `Store::postgres`, `Store::local`);
  your own tables stay yours.

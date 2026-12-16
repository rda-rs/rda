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
- [Tickets](#tickets)
- [Moderation commands](#moderation-commands)
- [Reminders](#reminders)
- [Leaderboard](#leaderboard)
- [Autocomplete from a list](#autocomplete-from-a-list)
- [Cooldowns](#cooldowns)
- [Translated commands and replies](#translated-commands-and-replies)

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
                   http: Http,
                   State(welcome): State<WelcomeChannel>| {
                // The server's system channel, where Discord posts its own
                // join messages, comes from the cache.
                let system = || cache.guild(member.guild_id)?.structure().guild()?.system_channel_id;
                let Some(channel) = welcome.0.or_else(system) else {
                    return Ok(());
                };
                let embed = Embed::new()
                    .title("Welcome!")
                    .description(format!(
                        "Glad to have you here, {}. Say hello and have a look around.",
                        member.user.id.mention()
                    ))
                    .color(Color::GREEN);
                channel.send(&http, embed).await?;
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
use rda::model::guild::GuildRole;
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
    #[option(desc = "A role to offer")] first: GuildRole,
    #[option(desc = "A role to offer")] second: Option<GuildRole>,
    #[option(desc = "A role to offer")] third: Option<GuildRole>,
    #[option(desc = "A role to offer")] fourth: Option<GuildRole>,
) -> Result {
    let roles: Vec<GuildRole> = [Some(first), second, third, fourth]
        .into_iter()
        .flatten()
        .collect();
    let everyone = ctx.guild_id()?.get();
    for role in &roles {
        // Roles of integrations and `@everyone` cannot be given to anyone.
        rda::ensure!(
            !role.managed && role.id.get() != everyone,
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
    let api = ctx.http().api();
    let (mut added, mut removed) = (0, 0);
    for role in offered.0 {
        let has = member.member.roles.contains(&role);
        let wants = picked.contains(&role);
        if wants && !has {
            api.add_guild_member_role(guild, user, role)
                .reason("Role menu")
                .await?;
            added += 1;
        } else if has && !wants {
            api.delete_guild_member_role(guild, user, role)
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
- A role at or above the bot's highest role makes Discord refuse the
  change; the user then sees RDA's "Something went wrong" message and the
  error is in your logs. Move the bot's role above the offered roles.
- If a role is deleted, its option stays in old menus and the change
  fails; post a new menu.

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

use rda::http::api::{CreateTextThreadWithoutMessageRequest, UpdateThreadRequestPartial};
use rda::model::channel::ChannelType;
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
    let channel = ctx
        .channel_id()
        .or_user("Tickets only work in a channel.")?;
    let api = ctx.http().api();
    let name = format!(
        "ticket-{}",
        ctx.interaction()
            .user()
            .map_or("member", |user| &user.username)
    );
    let thread = api
        .create_thread(
            channel,
            CreateTextThreadWithoutMessageRequest::new(name)
                .kind(ChannelType::PrivateThread)
                // Only staff can add more people.
                .invitable(false)
                .into(),
        )
        .reason("Ticket opened")
        .await?;
    // A private thread is visible to its members and to everyone with
    // Manage Threads: add the member, staff sees it already.
    api.add_thread_member(thread.id, opener).await?;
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
        .interaction()
        .member()
        .and_then(|member| member.permissions)
        .is_some_and(|granted| granted.contains(Permissions::MANAGE_THREADS));
    rda::ensure!(
        ctx.user_id() == opener || staff,
        "Only the member who opened this ticket or staff can close it."
    );
    let thread = ctx
        .channel_id()
        .or_user("This button only works in a ticket.")?;
    // Edit the message before archiving: an archived thread takes no edits.
    ctx.update(format!("Ticket closed by {}.", ctx.user_id().mention()))
        .clear_components()
        .await?;
    ctx.http()
        .api()
        .update_channel(
            thread,
            UpdateThreadRequestPartial::new()
                .archived(true)
                // Locked: only staff can reopen it.
                .locked(true)
                .into(),
        )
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
  click itself (`member.permissions`); Discord has already applied the
  channel's overwrites.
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
//! moderator does not outrank.
//!
//! ```text
//! RDA_TOKEN=... cargo run -p rda-examples --example cookbook_moderation
//! ```

use std::sync::Arc;

use rda::cache::GuildStructure;
use rda::prelude::*;

/// The position of a member's highest role; 0 (`@everyone`) without
/// roles.
fn top_role(guild: &GuildStructure, roles: &[RoleId]) -> i64 {
    roles
        .iter()
        .filter_map(|id| guild.role(*id))
        .map(|role| role.position)
        .max()
        .unwrap_or(0)
}

/// Fails with a message for the moderator unless they may act on
/// `target`: not themselves, not the owner, and only below their own
/// highest role (the owner outranks everyone). Whether the *bot* outranks
/// the target is checked by the preflight (see `main`).
fn check_target(ctx: &Ctx, cache: &Cache, target: &Member) -> Result {
    rda::ensure!(
        target.id() != ctx.user_id(),
        "You cannot do that to yourself."
    );
    let guild = cache
        .guild(ctx.guild_id()?)
        .or_user("The server is not loaded yet; try again in a moment.")?
        .structure();
    let owner = guild.owner_id();
    rda::ensure!(
        Some(target.id()) != owner,
        "Nobody can do that to the server owner."
    );
    let moderator = ctx.member().or_user("This only works in a server.")?;
    rda::ensure!(
        Some(ctx.user_id()) == owner
            || top_role(&guild, &moderator.member.roles) > top_role(&guild, &target.member.roles),
        "{} has a role as high as or higher than yours.",
        target.display_name()
    );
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
#[command(
    guild_only,
    default_permissions = BAN_MEMBERS,
    user_permissions = BAN_MEMBERS,
    bot_permissions = BAN_MEMBERS,
)]
async fn ban(
    ctx: Ctx,
    cache: Arc<Cache>,
    #[option(desc = "Who to ban")] member: Member,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
    #[option(desc = "Delete their messages of the last days", min = 0, max = 7)]
    delete_days: Option<i64>,
) -> Result {
    check_target(&ctx, &cache, &member)?;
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
#[command(
    guild_only,
    default_permissions = KICK_MEMBERS,
    user_permissions = KICK_MEMBERS,
    bot_permissions = KICK_MEMBERS,
)]
async fn kick(
    ctx: Ctx,
    cache: Arc<Cache>,
    #[option(desc = "Who to kick")] member: Member,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
) -> Result {
    check_target(&ctx, &cache, &member)?;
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
#[command(
    guild_only,
    default_permissions = MODERATE_MEMBERS,
    user_permissions = MODERATE_MEMBERS,
    bot_permissions = MODERATE_MEMBERS,
)]
async fn timeout(
    ctx: Ctx,
    cache: Arc<Cache>,
    #[option(desc = "Who to time out")] member: Member,
    // Discord allows up to 28 days (40320 minutes).
    #[option(desc = "For how many minutes", min = 1, max = 40320)] minutes: i64,
    #[option(desc = "Why (shown in the audit log)", max_length = 400)] reason: Option<String>,
) -> Result {
    check_target(&ctx, &cache, &member)?;
    let question = format!("Time out {} for {minutes} minutes?", member.display_name());
    if !ctx.confirm(question).yes("Time out").danger().await? {
        ctx.followup("Nobody was timed out.").ephemeral().await?;
        return Ok(());
    }
    ctx.guild_id()?
        .timeout(&ctx, member.id(), mins(minutes.unsigned_abs()))
        .reason(audit_reason(&ctx, reason.as_deref()))
        .await?;
    ctx.followup(format!(
        "Timed out {} for {minutes} minutes.",
        member.display_name()
    ))
    .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    Client::from_env()?
        // The bot cannot act on members whose highest role is at or above
        // its own; the preflight catches that from the cache and answers
        // with a clear message instead of sending a request that fails.
        .preflight()
        .commands((ban, kick, timeout))
        .run()
        .await
}
```

Notes:

- `default_permissions` only hides a command; server admins can show it to
  anyone. `user_permissions` is the real check: it runs on every use, from
  the permissions Discord sends with the interaction. `bot_permissions`
  checks the bot's own permissions in the channel. See
  [Required permissions](commands.md#required-permissions).
- Discord enforces the role hierarchy for the **bot** only: it cannot ban,
  kick or time out members whose highest role is at or above its own.
  With `.preflight()` the helpers check that from the cache first and
  answer with a message that names the roles instead of sending a request
  that fails. For the **moderator**, Discord checks nothing (the bot does
  the work), so `check_target` compares the moderator's highest role with
  the target's. Roles of the same position count as equal here.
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

`/remind` sends the user a reminder in the same channel after a number of
minutes. The reminder is a background job saved in a store on disk, so it
is sent even if the bot restarts in between.

**Needs:** no intents. In the channel, the bot needs Send Messages. The
store is one file (`data/reminders.redb`), opened by one process at a
time; it needs the `rda-store` crate with its `local` feature and
`rda-rt`, and `serde` for the job's payload:

```toml
[dependencies]
rda = "0.1"
rda-rt = "0.1"
rda-store = { version = "0.1", features = ["local"] }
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

use std::sync::Arc;

use rda::jobs::Jobs;
use rda::prelude::*;
use rda::store::Store;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_store::LocalStore;

/// What a reminder job needs. It is saved in the store, so keep its form
/// compatible: give fields added later `#[serde(default)]`.
#[derive(serde::Serialize, serde::Deserialize)]
struct Reminder {
    channel: ChannelId,
    user: UserId,
    text: String,
}

/// Sends a reminder. Retried with a growing wait if Discord fails.
#[rda::job(max_attempts = 5, timeout = secs(30))]
async fn remind(ctx: JobCtx, Job(reminder): Job<Reminder>) -> Result {
    let user = reminder.user.mention();
    reminder
        .channel
        .send(
            ctx.http()?,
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
    #[option(desc = "In how many minutes", min = 1, max = 10080)] minutes: i64,
    #[option(desc = "What to remind you of", max_length = 500)] text: String,
) -> Result {
    let channel = ctx.channel_id().or_user("Use this in a channel.")?;
    let reminder = Reminder {
        channel,
        user: ctx.user_id(),
        text,
    };
    jobs.enqueue(remind, reminder)
        .after(mins(minutes.unsigned_abs()))
        .await?;
    ctx.reply(format!("I'll remind you in {minutes} minutes."))
        .ephemeral()
        .await?;
    Ok(())
}

#[rda::main]
async fn main() -> Result {
    // The store: one file on disk, opened by one process at a time.
    let clock = Arc::new(RealClock::new());
    let runtime = Arc::new(TokioRuntime::new(TaskTracker::new()));
    let backend = LocalStore::open("data/reminders.redb", clock.clone(), runtime)?;
    Client::from_env()?
        .store(Store::new(backend, clock))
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
                && message.author.bot != Some(true)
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
    let typed = typed.to_lowercase();
    let (mut starts, contains): (Vec<_>, Vec<_>) = ZONES
        .iter()
        .filter(|(name, _)| name.to_lowercase().contains(&typed))
        .partition(|(name, _)| name.to_lowercase().starts_with(&typed));
    starts.extend(contains);
    starts
        .into_iter()
        .take(25)
        .map(|&(name, value)| (name, value.to_owned()))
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

use rda::i18n::Locales;
use rda::model::user::Locale;
use rda::prelude::*;

// Reads `locales/cookbook/<locale>/*.ftl` at compile time and makes a
// struct per message: `greeting` becomes `msg::Greeting`.
rda::i18n!("locales/cookbook");

/// Greets you
#[command]
async fn greet(
    ctx: Ctx,
    State(locales): State<Locales>,
    #[option(desc = "Visible to everyone in the channel")] public: Option<bool>,
) -> Result {
    let user = ctx.user_id().mention().to_string();
    if public.unwrap_or(false) {
        // Everyone reads it: in the server's language, not the user's.
        let server = ctx.guild_locale().map(Locale::value);
        ctx.reply(locales.translate(server, &msg::GreetingPublic { user: &user }))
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

- `ctx.t(..)` picks the user's language (`ctx.locale()`), falling back to
  the default locale; `Locales::translate` takes any locale, here the
  server's (`ctx.guild_locale()`), for messages everyone reads.
- A misspelled message or a missing `$variable` does not compile: the
  `msg` structs come from the default locale's files. `rda i18n check`
  also checks the other languages, for CI.
- Command texts follow their keys: `cmd-<command>-name`, `-desc`, and
  `cmd-<command>-opt-<option>-name` and `-desc`. Translated names must
  still be lowercase; the client refuses to build otherwise.
- RDA's own texts (cooldowns, missing permissions, "Something went wrong")
  can be translated too. See [Translations](commands.md#translations).

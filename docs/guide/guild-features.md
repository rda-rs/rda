# Guild features

Beyond messages, a guild has features a bot can set up and run:
scheduled events, auto moderation rules, live stages, the soundboard,
onboarding, the welcome screen and its members. This chapter shows the
helpers for each. They follow the same pattern as the rest of the
extension traits: a method on `GuildId` or `ChannelId` returns a small
builder, you set what you need, and `.await` sends it.

All examples below assume `use rda::prelude::*;`. The builder inputs
(`EventLocation`, `AutoModTrigger`, `AutoModAction`, `PromptDraft`, ...)
live in `rda::ext`.

Every helper checks Discord's documented limits (name lengths, list
sizes, value ranges) before sending and fails with a user error that
says what to fix; nothing reaches Discord then. With the
[permission preflight](messages.md#permissions) on, the helpers that need
a clear permission check it against the cache first.

## Scheduled events

An event happens in a stage channel, a voice channel or somewhere
outside Discord. `EventLocation` says which:

```rust
use rda::ext::EventLocation;

/// Plans tonight's movie night
#[command(guild_only)]
async fn movie_night(ctx: Ctx, channel: ChannelId) -> Result {
    let start = ctx.now() + hours(3);
    ctx.guild_id()?
        .create_scheduled_event(&ctx, "Movie night", start, EventLocation::Voice(channel))
        .description("Popcorn optional")
        .await?;
    ctx.reply("Movie night is planned.").await?;
    Ok(())
}
```

An external event needs a place and an end time:

```rust
# use rda::ext::EventLocation;
# let (ctx, guild, start, end): (Ctx, GuildId, Timestamp, Timestamp) = any();
guild
    .create_scheduled_event(&ctx, "Meetup", start, EventLocation::external("Town hall"))
    .end(end)
    .image(std::fs::read("assets/meetup.png")?)
    .await?;
```

| Builder | Methods |
|---|---|
| `create_scheduled_event(name, start, location)` | `end`, `description`, `image` (PNG, JPEG, GIF, WebP or AVIF bytes), `recurrence`, `reason` |
| `edit_scheduled_event(event)` | `name`, `description`, `clear_description`, `start_time`, `end_time`, `location`, `image`, `recurrence`, `clear_recurrence`, `start`, `complete`, `cancel`, `reason` |

The status only moves forward: a scheduled event can be **started** or
**canceled**, an active one **completed**, and a completed or canceled
event never changes again. Discord also moves it by itself: an external
event starts and ends at its planned times, a channel event ends a few
minutes after the last person left, and an event that never started is
canceled a few hours after its start time.

```rust
# let (ctx, guild, event_id): (Ctx, GuildId, rda::model::id::ScheduledEventId) = any();
guild.edit_scheduled_event(&ctx, event_id).start().await?;
```

Moving an event to an external place needs an end time in the same edit;
RDA sends the fields Discord requires for the new place (an empty
channel, the location) by itself.

A repeating event takes a `RecurrenceRule` (`rda::http::api`). Discord
accepts only a few shapes of rule from bots, and RDA checks them before
sending: every day on one of the sets Monday to Friday, Tuesday to
Saturday, Sunday to Thursday, Friday and Saturday, Saturday and Sunday,
or Sunday and Monday; every week (or every other week, `interval(2)`) on
one weekday; every month on one weekday of one week; every year on one
date. `count`, `end` and `by_year_day` cannot be set by bots.

```rust
use rda::http::api::RecurrenceRule;
use rda::model::scheduled_event::{RecurrenceRuleFrequency, RecurrenceRuleWeekday};
# use rda::ext::EventLocation;
# let (ctx, guild, lounge, start): (Ctx, GuildId, ChannelId, Timestamp) = any();

guild
    .create_scheduled_event(&ctx, "Game night", start, EventLocation::Voice(lounge))
    .recurrence(
        RecurrenceRule::new(RecurrenceRuleFrequency::Weekly, start)
            .by_weekday([RecurrenceRuleWeekday::Friday]),
    )
    .await?;
```

`fetch_scheduled_events` and `fetch_scheduled_event` read events (add
`.with_user_count()` for the number of subscribers), and
`delete_scheduled_event` removes one. `scheduled_event_users(event)` is a
lazy pager over the subscribers, like the member and ban lists:

```rust
# let (ctx, guild, event_id): (Ctx, GuildId, rda::model::id::ScheduledEventId) = any();
let mut users = guild.scheduled_event_users(&ctx, event_id).with_member();
while let Some(subscriber) = users.next().await {
    let subscriber = subscriber?;
    // remind them, give them a role, ...
}
```

A guild has at most 100 events that are scheduled or active. Creating an
event needs Create Events, plus Manage Channels, Mute Members and Move
Members for a stage channel, or View Channel and Connect for a voice
channel.
Changing or deleting an event needs Manage Events, or Create Events for
an event the bot created, plus the same channel permissions. The
preflight checks this for events in the cache; it takes Create Events as
enough unless the cached event shows that someone else created it.

## Auto moderation

Auto moderation rules run inside Discord, before a message is posted, so
they work even while the bot is offline. A rule has a trigger and one to
five actions:

```rust
use rda::ext::{AutoModAction, AutoModTrigger};
# let (ctx, guild, mod_log, moderators): (Ctx, GuildId, ChannelId, RoleId) = any();

guild
    .create_automod_rule(
        &ctx,
        "No invite links",
        AutoModTrigger::keywords(["discord.gg/*", "*discord.com/invite*"])
            .allow(["discord.gg/our-server"]),
    )
    .action(AutoModAction::block_with("Invite links are not allowed here."))
    .action(AutoModAction::alert(mod_log))
    .exempt_roles([moderators])
    .enabled(true)
    .await?;
```

Discord creates rules **disabled** unless `.enabled(true)` is set.

| Trigger | What it catches | Settings |
|---|---|---|
| `AutoModTrigger::keywords([..])` | Words and phrases (up to 1000, 60 characters each); `*` at either end matches part of a word | `.regex([..])` (10 patterns of up to 260 characters, Rust regex syntax), `.allow([..])` (100 words) |
| `AutoModTrigger::spam()` | Messages Discord considers spam | none |
| `AutoModTrigger::presets([..])` | Discord's word lists: profanity, sexual content, slurs | `.allow([..])` (1000 words) |
| `AutoModTrigger::mention_spam(limit)` | More than `limit` (up to 50) distinct mentions | `.raid_protection(true)` |
| `AutoModTrigger::member_profile([..])` | Member profiles (names and the like) with those words, checked when a member joins or edits their profile | `.regex([..])`, `.allow([..])` (100 words) |

A guild can have up to six keyword rules and one rule of each other
kind.

| Action | Effect |
|---|---|
| `AutoModAction::block()`, `block_with(text)` | Blocks the message, optionally telling the author why (150 characters) |
| `AutoModAction::alert(channel)` | Posts the flagged content to a channel |
| `AutoModAction::timeout(duration)` | Times the author out, up to 28 days; only on keyword and mention spam rules, and the bot needs Moderate Members |
| `AutoModAction::block_interactions()` | Keeps the member from using text, voice and other interactions; the usual action of a member profile rule |

`edit_automod_rule(rule)` changes the name, the trigger's settings (the
kind of trigger cannot change), the actions, the exempt roles and
channels, or turns the rule on and off. `fetch_automod_rules`,
`fetch_automod_rule` and `delete_automod_rule` complete the set. Every
auto moderation call needs Manage Guild.

## Stages

A stage channel is live while it has a stage instance. The helpers are on
the channel:

```rust
# let (ctx, stage): (Ctx, ChannelId) = any();
stage.create_stage_instance(&ctx, "Weekly Q&A").notify_everyone().await?;
stage.edit_stage_instance(&ctx).topic("Open questions").await?;
stage.delete_stage_instance(&ctx).await?;
```

The topic has 1 to 120 characters. `.scheduled_event(event)` links the
stage to a scheduled event, and `.notify_everyone()` pings `@everyone`
when the bot also has Mention Everyone. The bot must be a stage
moderator: Manage Channels, Mute Members and Move Members in the
channel. Discord ends a stage by itself a few minutes after its last
speaker left.

## Soundboard

A guild's own sounds are MP3 or Ogg files of up to 512 KiB and 5.2
seconds. Pass the file's bytes; RDA reads the type from the file itself:

```rust
# let (ctx, guild): (Ctx, GuildId) = any();
let sound = guild
    .create_soundboard_sound(&ctx, "fanfare", std::fs::read("assets/fanfare.mp3")?)
    .volume(0.8)
    .emoji("🎺")
    .await?;
```

`edit_soundboard_sound(sound)` renames a sound, changes its volume or
emoji (`clear_emoji` removes it), and `delete_soundboard_sound` removes
it. Uploading needs Create Expressions; changing or deleting another
member's sound needs Manage Expressions. The preflight tells the two
apart when the cache keeps soundboard sounds
(`CachePolicy::soundboard_sounds`); otherwise either permission passes.

To play a sound, the bot must be connected to the voice channel (see
[Voice without Lavalink](voice.md)), not muted, deafened or suppressed,
and have Speak and Use Soundboard:

```rust
# let (ctx, voice_channel, sound): (Ctx, ChannelId, rda::model::guild::SoundboardSound) = any();
voice_channel.send_soundboard_sound(&ctx, sound.sound_id).await?;
```

`rda::ext::default_soundboard_sounds(&ctx)` lists the sounds every guild
can play. For a sound of another guild, add `.from_guild(guild)`; that
needs Use External Sounds as well.

## Onboarding

Onboarding is what new members of a Community guild go through: default
channels and questions ("prompts") whose answers add channels and roles.
Discord replaces the prompt list as a whole, so fetch the current
prompts and pass the ones to keep through `PromptDraft::from`:

```rust
use rda::ext::{PromptDraft, PromptOptionDraft};
# let (ctx, guild, dev_chat, gamer_role): (Ctx, GuildId, ChannelId, RoleId) = any();

let current = guild.fetch_onboarding(&ctx).await?;
let mut prompts: Vec<PromptDraft> = current.prompts.iter().map(PromptDraft::from).collect();
prompts.push(
    PromptDraft::new("What brings you here?")
        .single_select(false)
        .option(PromptOptionDraft::new("Bot development").emoji("🤖").channels([dev_chat]))
        .option(PromptOptionDraft::new("Gaming").emoji("🎮").roles([gamer_role])),
);
guild.edit_onboarding(&ctx).prompts(prompts).await?;
```

Onboarding takes at most 15 prompts with 1 to 50 options each. To turn
it on (`.enabled(true)`), Discord requires at least seven default
channels (`.default_channels([..])`), five of which `@everyone` can
send messages in; `.mode(..)` decides whether the prompts' channels
count too. Editing needs Manage Guild and Manage Roles.

## Welcome screen

The welcome screen greets new members of a Community guild with a short
description and up to five channels:

```rust
use rda::ext::WelcomeChannel;
# let (ctx, guild, rules, help): (Ctx, GuildId, ChannelId, ChannelId) = any();

guild
    .edit_welcome_screen(&ctx)
    .enabled(true)
    .description("A place for Rust bot developers")
    .channels([
        WelcomeChannel::new(rules, "Read the rules first").emoji("📜"),
        WelcomeChannel::new(help, "Ask anything").emoji("❓"),
    ])
    .await?;
```

The description has up to 140 characters, each channel's up to 50.
`fetch_welcome_screen` reads it; editing needs Manage Guild.

## Members

`edit_member` changes a member's nickname, roles, voice state and
timeout in one request and returns the updated member:

```rust
# let (ctx, guild, user, afk_channel): (Ctx, GuildId, UserId, ChannelId) = any();
guild
    .edit_member(&ctx, user)
    .nick("Sleepy")
    .mute(true)
    .move_to(afk_channel)
    .timeout(mins(10))
    .reason("Away from keyboard")
    .await?;
```

Each change needs its own permission (Manage Nicknames, Manage Roles,
Mute, Deafen or Move Members, Moderate Members), and the preflight
checks each one, with the role hierarchy for the nickname, the roles
that change and the timeout. Voice changes only work while the member is
in a voice channel. For one change, the shortcuts read better:

```rust
# let (ctx, guild, user, stage): (Ctx, GuildId, UserId, ChannelId) = any();
# let (member_role, verified): (RoleId, RoleId) = any();
guild.move_member(&ctx, user, stage).await?;
guild.disconnect_member(&ctx, user).await?;
guild.server_mute(&ctx, user, true).await?;
guild.set_roles(&ctx, user, [member_role]).await?;            // replaces all roles
guild.add_roles(&ctx, user, [verified, member_role]).await?;  // keeps the others
```

`add_roles` sends one request when the cache keeps the member (it
computes the new list from the cached roles), otherwise one request per
role.

To look someone or something up: `ctx.resolve().user(id)` answers from
the cache when it can, `id.fetch(&ctx)` always asks Discord, and
`rda::ext::fetch_invite(&ctx, "https://discord.gg/abc").with_counts()`
says where an invite leads and how many members the guild has.

## Next

- [Messages](messages.md): everything around messages, and the
  permission checks used above.
- [Voice without Lavalink](voice.md): joining the voice channel a
  soundboard sound plays in.
- The rustdoc of `rda::ext` lists every builder method.

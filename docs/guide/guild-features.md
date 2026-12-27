# Stages, sounds and members

Live stages, the soundboard, onboarding, the welcome screen and members.
The helpers follow one pattern: a method on `GuildId` or `ChannelId` returns a small
builder, you set what you need, and `.await` sends it.

All examples below assume `use rda::prelude::*;`. The builder inputs
(`EventLocation`, `AutoModTrigger`, `AutoModAction`, `PromptDraft`, ...)
live in `rda::ext`.

Every helper checks Discord's documented limits (name lengths, list
sizes, value ranges) before sending and fails with a user error that
says what to fix; nothing reaches Discord then. With the
[permission preflight](permission-checks.md) on, the helpers that need
a clear permission check it against the cache first.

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
stage to a [scheduled event](scheduled-events.md), and `.notify_everyone()` pings `@everyone`
when the bot also has Mention Everyone. The bot must be a stage
moderator: Manage Channels, Mute Members and Move Members in the
channel. Discord ends a stage by itself a few minutes after its last
speaker left.

Whoever joins a stage listens first, the bot included.
`guild.set_stage_speaker(&ctx, user, true)` lets a member speak and
`false` sends them back; `set_my_stage_speaker` does it for the bot. Both
need Mute Members. Without it, `request_to_speak` raises the bot's hand.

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
count too. Editing needs Manage Server and Manage Roles.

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
`fetch_welcome_screen` reads it; editing needs Manage Server.

## Members

`edit_member` changes a member's nickname, roles, voice state and
timeout in one request and returns the updated member:

```rust
# let (ctx, guild, user, afk_channel): (Ctx, GuildId, UserId, ChannelId) = any();
guild
    .edit_member(&ctx, user)
    .nickname("Sleepy")
    .mute(true)
    .move_to(afk_channel)
    .timeout(mins(10))
    .reason("Away from keyboard")
    .await?;
```

Each change needs its own permission (Manage Nicknames, Manage Roles,
Mute, Deafen or Move Members, Timeout Members), and the preflight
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

To move everybody in a channel, take them from the cache (which must keep
[voice states](cache.md)):

```rust
# let (ctx, lobby, stage): (Ctx, ChannelId, ChannelId) = any();
let guild = ctx.guild_id()?;
let people = ctx.cache()?.guild(guild).map(|guild| guild.voice_channel_states(lobby));
let users = people.unwrap_or_default().into_iter().map(|state| state.user_id);
guild.move_members(&ctx, users, stage).await?;
```

`voice_members(lobby)` gives the members themselves, with their names and roles.

`add_roles` sends one request when the cache keeps the member and the bot has
the `GUILD_MEMBERS` intent (it computes the new list from the cached roles),
otherwise one request per role. Without the intent nobody tells the bot which
roles a member has lost.

To look someone or something up: `ctx.resolve().user(id)` answers from
the cache when it can, `id.fetch(&ctx)` always asks Discord, and
`rda::ext::fetch_invite(&ctx, "https://discord.gg/abc").with_counts()`
says where an invite leads and how many members the guild has.

## Server templates

A template is a copy of a server's settings, roles and channels that
others create a server from. The bot needs Manage Server:

```rust
# let (ctx, guild): (Ctx, GuildId) = any();
let template = guild
    .create_template(&ctx, "Study group")
    .description("Channels and roles for a course")
    .await?;
ctx.reply(format!("https://discord.new/{}", template.code)).await?;

// Later, after the server changed:
guild.sync_template(&ctx, template.code.as_str()).await?;
```

`fetch_templates`, `edit_template` and `delete_template` do the rest, and
`rda::ext::fetch_template(&ctx, link)` looks up the template of any
server.

## Server settings and the bot's profile

```rust
# let (ctx, guild, welcome): (Ctx, GuildId, ChannelId) = any();
guild
    .edit(&ctx)
    .name("Crab Club")
    .icon(std::fs::read("icon.png")?)
    .system_channel(welcome)
    .reason("New season")
    .await?;

// How the bot looks in this server only.
guild.edit_my_profile(&ctx).nickname("Helper").bio("Use /help to start").await?;

// The bot's name, avatar and banner everywhere.
rda::ext::edit_profile(&ctx).avatar(std::fs::read("winter.png")?).await?;
```

Editing the server needs Manage Server. Discord allows only a few changes
of the bot's own profile per hour, so do not make them at every start.

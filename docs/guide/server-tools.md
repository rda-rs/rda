# Invites, raids and channel copies

Smaller helpers for running a server. All of them start on a `GuildId` or
`ChannelId`, and `.await` sends the request.

## Invites for certain people

An invite can be limited to the users you name, and can give a role to
everyone who joins with it:

```rust
use rda::ext::invite_users;
# let (ctx, lobby, guest, vip): (Ctx, ChannelId, UserId, RoleId) = any();

let invite = lobby.create_invite(&ctx).only_users([guest]).role(vip).await?;

// Change the list later.
let guests = invite_users(&ctx, invite.code.as_str());
guests.add([ctx.user_id()]).await?;
println!("{} people can join", guests.fetch().await?.len());
```

## Requests to join

In servers people must apply to, a bot can decide about the requests:

```rust
# let (ctx, guild): (Ctx, GuildId) = any();
let page = guild.fetch_join_requests(&ctx).limit(50).await?;
for request in page.guild_join_requests.unwrap_or_default() {
    if request.form_responses.is_some() {
        guild.approve_join_request(&ctx, request.id).await?;
    } else {
        guild.reject_join_request(&ctx, request.id).because("Please fill in the form").await?;
    }
}
```

## During a raid

Discord can keep new members out and turn off direct messages between
members, for up to 24 hours. It needs Manage Server:

```rust
# let (ctx, guild): (Ctx, GuildId) = any();
guild.edit_incident_actions(&ctx).pause_invites(hours(2)).pause_dms(hours(2)).await?;

// When it is over:
guild.edit_incident_actions(&ctx).resume_invites().resume_dms().await?;
```

A `Guild`, fetched or from the cache, tells what is going on:
`guild.invites_paused(now)`, `guild.dms_paused(now)` and
`guild.raid_detected_at()`.

## Permissions of the category

`sync_overwrites` replaces a channel's permissions with those of its
category, like "Sync Now" in the Discord app:

```rust
# let (ctx, channel): (Ctx, ChannelId) = any();
channel.sync_overwrites(&ctx).reason("Back to the defaults").await?;
```

`delete_overwrite` removes the exception of one role or member.

## Announcements and voice status

```rust
# let (ctx, news, updates, voice): (Ctx, ChannelId, ChannelId, ChannelId) = any();
// What is published in `news` also appears in `updates`.
news.follow(&ctx, updates).await?;
// The line under a voice channel's name.
voice.set_voice_status(&ctx, "Playing Ode to Joy").await?;
```

The gateway tells what the voice channels of a server show now (their
status, and since when someone is in them):
`client.request_channel_info(guild)` asks for it.

## Copies of a channel

`clone_channel` makes a channel with the same settings, permissions and
tags, but without the messages. To empty a channel, copy it and delete the
original:

```rust
# let (ctx, old): (Ctx, ChannelId) = any();
let fresh = old.clone_channel(&ctx).reason("Monthly reset").await?;
old.delete(&ctx).await?;
fresh.id.send(&ctx, "A clean start!").await?;
```

## Members per role, widget and integrations

```rust
# let (ctx, guild, role): (Ctx, GuildId, RoleId) = any();
let counts = guild.fetch_role_member_counts(&ctx).await?;
println!("{} members have the role", counts.get(&role).copied().unwrap_or(0));

guild.edit_widget(&ctx).enabled(true).await?;
let vanity = guild.fetch_vanity_url(&ctx).await?;
println!("The vanity invite was used {} times", vanity.uses);
```

`fetch_role_member_counts` needs no permission and no intent. The others
need Manage Server, as do `fetch_integrations` and `delete_integration`.

## What a server can have

The boost level (`premium_tier`) of a guild tells its limits:

```rust
# let guild: rda::model::guild::Guild = any();
let used = guild.emojis.iter().filter(|emoji| !emoji.animated).count();
println!("{used} of {} emojis", guild.premium_tier.max_emojis());
println!("Voice channels go up to {} bit/s", guild.max_bitrate());
```

`max_stickers` and `max_upload_bytes` work the same way. A few servers have
more than their level gives.

`guild.fetch_voice_regions(&ctx)` lists the regions for voice channels,
`guild.fetch_preview(&ctx)` shows a public server the bot is not in, and
`rda::ext::fetch_sticker_packs(&ctx)` lists Discord's own stickers.

## Lobbies

Games that use the Discord Social SDK group their players in lobbies.
`rda::ext::create_lobby` makes one, and `LobbyIdExt` has the methods to
change it, manage its members and delete it:

```rust
# let (ctx, sam, kim): (Ctx, UserId, UserId) = any();
use rda::ext::{LobbyIdExt, create_lobby};

let lobby = create_lobby(&ctx).member(sam).metadata("map", "desert").await?;
lobby.id.remove_lobby_member(&ctx, sam).await?;
lobby.id.delete_lobby(&ctx).await?;
```

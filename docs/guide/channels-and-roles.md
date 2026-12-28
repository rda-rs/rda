# Create channels and roles

Ticket channels, private rooms, a mute role, a server set up by one command:
all of them create channels and roles, and say who may see what.

You need: a bot with the permissions **Manage Channels** and **Manage Roles**
([how to give them](how-do-i.md#give-the-bot-a-permission)).

## A private channel

```rust
# let (ctx, cache, guild, member): (Ctx, std::sync::Arc<Cache>, GuildId, UserId) = any();
let bot = cache.current_user_id().or_user("Try again in a moment.")?;
let see_and_write = Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES;

let area = guild.create_channel(&ctx, "Tickets").category().await?;
let room = guild
    .create_channel(&ctx, "ticket-1234") // a text channel; also `.voice()`, `.forum()`, ...
    .parent(area.id)
    .topic("Only you and the staff see this")
    .overwrite(guild.everyone_role(), |p| p.deny(Permissions::VIEW_CHANNEL))
    .overwrite(member, |p| p.allow(see_and_write))
    .overwrite(bot, |p| p.allow(see_and_write))
    .reason("Ticket opened")
    .await?;
room.id.send(&ctx, "How can we help?").await?;
```

An **overwrite** is an exception for one role or member in one channel.
`allow` gives a permission there, `deny` takes it away. Three things to know:

- `@everyone` is a role, `guild.everyone_role()`. What it may not see, nobody
  sees who has no exception of their own.
- That includes the bot, so give it an overwrite too.
- The bot can only allow or deny what it has itself.

Threads have no overwrites. For tickets, a private thread is often simpler: see
the [ticket recipe](recipe-tickets.md).

## Change or delete a channel

`edit_overwrite` changes the permissions you name and keeps the others.
`inherit` removes an exception again:

```rust
# let (ctx, channel, muted): (Ctx, ChannelId, RoleId) = any();
channel.edit_overwrite(&ctx, muted, |p| p.deny(Permissions::SEND_MESSAGES)).await?;
channel.edit_overwrite(&ctx, muted, |p| p.inherit(Permissions::SEND_MESSAGES)).await?;

channel.edit(&ctx).name("closed-1234").slowmode(secs(30)).await?;
channel.delete(&ctx).reason("Ticket closed").await?;
```

`delete_overwrite` removes the whole exception of a role or member. To copy a
channel, see [Copies of a channel](server-tools.md#copies-of-a-channel).

## Permissions of the category

`sync_overwrites` replaces a channel's permissions with those of its
category, like "Sync Now" in the Discord app:

```rust
# let (ctx, channel): (Ctx, ChannelId) = any();
channel.sync_overwrites(&ctx).reason("Back to the defaults").await?;
```

## Roles

```rust
# let (ctx, guild, member, moderator): (Ctx, GuildId, UserId, RoleId) = any();
use rda::helpers::positions::Placement;

let helper = guild
    .create_role(&ctx, "Helper")
    .color(Color::GREEN)
    .hoist(true) // listed on its own in the member list
    .await?;
guild.set_role_position(&ctx, helper.id, Placement::Below(moderator)).await?;
guild.add_role(&ctx, member, helper.id).await?;
// Several changes in one step: gives the first roles, takes the second.
guild.change_roles(&ctx, member, [moderator], [helper.id]).await?;

guild.edit_role(&ctx, helper.id).mentionable(true).await?;
guild.delete_role(&ctx, helper.id).reason("No longer used").await?;
```

A new role starts at the bottom of the list. The bot can only change, move and
give roles **below its own highest role**, and only grant permissions it has.

When somebody types which role the bot hands out, check that person too:
[A role that someone chose](permission-checks.md).

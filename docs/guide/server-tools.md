# Invites, join requests and channel copies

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
# let request: rda::model::id::Id<rda::model::id::marker::GenericMarker> = any();
let waiting = guild.fetch_join_requests(&ctx).limit(50).await?;
guild.approve_join_request(&ctx, request).await?;
guild.reject_join_request(&ctx, request).because("Please fill in the form").await?;
```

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

## Lobbies

Games that use the Discord Social SDK group their players in lobbies.
`rda::ext::create_lobby` makes one, and `LobbyIdExt` has the methods to
change it, manage its members and delete it.

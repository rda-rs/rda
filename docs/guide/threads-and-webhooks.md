# Reactions, threads and webhooks

## Reactions

```rust
# let (ctx, message): (Ctx, Message) = any();
message.react(&ctx, "👍").await?;                 // a Unicode emoji
message.react(&ctx, "party:123456789012345678").await?; // a custom emoji
message.unreact(&ctx, "👍").await?;               // the bot's own reaction
message.clear_reaction(&ctx, "👍").await?;        // everyone's 👍
message.clear_reactions(&ctx).await?;             // every reaction

let mut voters = message.reaction_users(&ctx, "👍");
while let Some(user) = voters.next().await {
    let user = user?;
    // ..
}
```

`react`, `unreact`, `clear_reaction` and `reaction_users` take a Unicode
emoji, a custom one as `"name:id"` or `"<:name:id>"`, a guild `Emoji`, an
`EmojiId` with its name as `(id, "name")`, or the emoji of a received
reaction. Reacting needs Add
Reactions and Read Message History; clearing others' reactions needs
Manage Messages. The same calls work on a received `MessageCreate`:
take an `EventCtx` in the handler and pass it, as in
`message.react(&ctx, "👋")`.

To react to reactions, handle `ReactionAdd` and `ReactionRemove` (see
[Events](events.md)), wait for one with `handle.wait_for_reaction(..)` on
a command's reply, or gather them with `collect` (see
[Collecting events](waiting.md#collecting-events)). Reaction events need
the Guild Message Reactions intent, which RDA adds when you register a
handler for them.

## Threads and forum posts

```rust
# let (ctx, channel, message): (Ctx, ChannelId, Message) = any();
use rda::model::channel::ThreadAutoArchiveDuration;

// A thread from a message.
let thread = message.start_thread(&ctx, "Discussion").await?;

// A thread without a starter message, here a private one.
let ticket = channel
    .create_thread(&ctx, "ticket-1234")
    .private()
    .invitable(false)
    .auto_archive(ThreadAutoArchiveDuration::OneDay)
    .reason("Ticket opened")
    .await?;
ticket.id.add_thread_member(&ctx, ctx.user_id()).await?;
ticket.id.send(&ctx, "A moderator will be with you shortly.").await?;

// Closing it.
ticket.id.archive(&ctx).locked(true).reason("Ticket closed").await?;
```

`message.create_thread(&ctx, "Discussion")` is `start_thread` with options:
`auto_archive`, `slowmode` and `reason`. The other way round,
`thread.id.starter_message(&ctx)` finds the message a thread began with.

A thread is a channel, so `send`, `messages` and the other channel
helpers work on its ID. `edit_thread(&ctx)` changes the name, slowmode,
auto-archive time and a forum post's tags; `archive`, `lock` and
`unarchive` are shortcuts for the common changes. Thread names are 1 to
100 characters.

The bot joins and leaves threads with `join_thread` and `leave_thread`,
and `guild.active_threads(&ctx)` lists a guild's active threads with the
bot's memberships in them:

```rust
# let (ctx, guild): (Ctx, GuildId) = any();
let active = guild.active_threads(&ctx).await?;
for thread in &active.threads {
    thread.id.join_thread(&ctx).await?;
}
```

Forum and media channels hold **posts**: threads that start with a
message. `create_post` creates one, with the first message and the
forum's tags:

```rust
# use rda::model::channel::ThreadAutoArchiveDuration;
use rda::model::guild::GuildChannel;
# let (ctx, forum): (Ctx, GuildChannel) = any();

// `forum` is the channel itself, from `ForumChannel` in a command, the cache
// or `fetch`: it knows its tags.
let question = forum.tag_named("Question").or_user("There is no such tag.")?.id;
let post = forum
    .id
    .create_post(&ctx, "Bot does not answer")
    .content("Since the update the bot ignores slash commands.")
    .tag(question)
    .auto_archive(ThreadAutoArchiveDuration::SevenDay)
    .await?;
ctx.reply(format!("Posted: {}", post.id.mention())).ephemeral().await?;
```

The first message is required; set it with `content`, `embed`, `file`
(the images of a media channel post go here), or a whole `Reply` with
`message(..)` for components and allowed mentions. A post takes up to 5
tags, and a forum that requires a tag refuses a post without one.

`edit_thread` changes a post later, and leaves its other tags alone:

```rust
# let (ctx, post, open, solved): (Ctx, ChannelId, rda::model::id::TagId, rda::model::id::TagId) = any();
post.edit_thread(&ctx).remove_tag(open).add_tag(solved).pinned(false).await?;
```

## Webhooks

A webhook posts in one channel with its own name and avatar, and needs
no bot token: its URL holds an ID and a token, and the token alone is
enough to send, edit and delete its messages. That makes webhooks the
simplest way to post from a script or a CI job. `WebhookHttp` (in the
prelude) is the client:

```rust
let webhook = WebhookHttp::new(&std::env::var("WEBHOOK_URL")?)?;

// Fire and forget: Discord answers before the message is saved.
webhook.send("Build #42 passed").username("CI").await?;

// Wait for the message to keep its ID, then edit it.
let message = webhook.send("Deploying...").wait().await?;
webhook.edit(message.id, "Deployed.").await?;
webhook.delete(message.id).await?;
```

- `username` and `avatar_url` change the name and avatar for one
  message. `thread(id)` posts in a thread of the webhook's channel;
  in a forum or media channel `thread_name(..)` with `applied_tags(..)`
  starts a new post instead.
- A bot with the Manage Webhooks permission creates webhooks with
  `channel.create_webhook(&ctx, "Alerts")`, changes one with
  `webhook_id.edit(&ctx).name("News").channel(other)` and removes it with
  `webhook_id.delete(&ctx)`.
- A bot can post through a webhook it made or fetched, as shown below. It
  shares the bot's connection pool and rate limiter; the bot token is not
  sent with webhook requests.
- What a webhook posts arrives as a `MessageCreate` event, also at the bot
  that posted it. A bot that copies messages from one channel to another
  must skip messages with a `webhook_id`, or it copies its own for ever.
- The token is a permanent secret: anyone who has it can post in the
  channel. It never appears in `Debug` output, logs or errors.
- The token also reaches the webhook itself: `webhook.fetch_webhook()` tells
  where it posts, `webhook.edit_webhook(..)` changes its name or avatar and
  `webhook.delete_webhook()` removes it.
- Once Discord answers that the webhook was deleted or its token is
  invalid, every further request fails with `HttpError::WebhookGone`
  without being sent (`webhook.is_gone()` tells), since repeated tries
  get the IP restricted.

A relay that posts under the name of the author:

```rust
use rda::http::webhook::WebhookCredentials;

# let (ctx, channel, text): (Ctx, ChannelId, String) = any();
let created = channel.create_webhook(&ctx, "Relay").await?;
// Save the credentials: a channel can have 15 webhooks, so make one once.
let credentials = WebhookCredentials::try_from(&created)?;
let relay = WebhookHttp::with_http(ctx.http(), credentials);
relay.send(text).username("ada").await?;
```

The conversion fails when Discord sent no token with the webhook, as for one
that follows an announcement channel.

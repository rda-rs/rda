# Read, edit and search messages

`MessageExt` (in the prelude) works on every message: a `Message` that
`send` returned or a handler received, a cached one, or a `MessageRef`
built from two IDs when you only stored the IDs.

```rust
# let (ctx, channel, message_id): (Ctx, ChannelId, MessageId) = any();
use rda::ext::MessageRef;

let sent = channel.send(&ctx, "Counting votes...").await?;
sent.edit(&ctx, "The vote has ended.").await?;   // only what you set changes
sent.edit(&ctx, Reply::new().clear_components()).await?;
sent.delete(&ctx).await?;

// A message whose IDs you stored, for example in a database.
let stored = MessageRef::new(channel, message_id);
stored.edit(&ctx, "Updated from a task.").await?;
```

- An edit changes only what the `Reply` sets; the rest stays. Clear what
  you want gone with `.clear_embeds()`, `.clear_components()` or
  `.clear_files()`. `.replace_message()` makes the edit replace the text,
  the embeds and the components together, which suits one message that
  shows different pages; the files stay without `.clear_files()`.
- New files in an edit replace the message's files. To keep one of them,
  name it: `.keep_file(attachment.id)` for each file that stays.
- The bot can edit only its own messages. Deleting another user's
  message needs the Manage Messages permission;
  `.delete(&ctx).reason("Spam")` puts a reason into the audit log.
- `pin` and `unpin` need the Pin Messages permission; `crosspost`
  publishes a message in an announcement channel to the channels that
  follow it; `forward(&ctx, to)` forwards it to another channel the way
  Discord's "Forward" does; `suppress_embeds(&ctx, true)` hides its link
  previews.

`reply_to` answers any of these messages. In a handler of a new message,
`message.reply("..")` is shorter and does the same:

```rust
# let (ctx, stored): (Ctx, rda::ext::MessageRef) = any();
stored.reply_to(&ctx, "Here is your reminder!").ping_reply().await?;
```

`.ping_reply()` notifies the author of the message; without it nobody is
pinged. If the message was deleted, the text is sent without the reply.

Reading messages:

```rust
# let (ctx, channel, message_id): (Ctx, ChannelId, MessageId) = any();
let message = channel.message(&ctx, message_id).await?;     // one message
let last_50 = channel.messages(&ctx).limit(50).collect().await?;
let pins = channel.pinned_messages(&ctx).collect().await?;
```

The text of a forwarded message is not in `message.content`. A word filter
goes through `message.parts()`, which has it too:

```rust
# let message: Message = any();
let found = message.parts().any(|part| part.content.contains("discord.gg/"));
```

The message a message refers to (a reply's original, a crosspost's
source, a forwarded message) comes from `fetch_reference`. Discord often
sends a reply's original along, and then no request is made; `None`
means no reference, or the original was deleted:

```rust
# let (ctx, message): (Ctx, Message) = any();
if let Some(original) = message.fetch_reference(&ctx).await? {
    ctx.reply(format!("That replies to {}.", original.author.display_name())).await?;
}
```

`messages` is a lazy pager, newest first, that fetches up to 100 messages
per request while you read it; bound it with `limit`, `before` and
`after`, or walk it with `oldest_first`. Reading history needs the View
Channel and Read Message History permissions.

In a message handler, `ctx.is_mentioned(&message)` tells whether the
message names the bot, which works without the Message Content intent
(Discord sends the text of such messages anyway).

Some messages are notices of Discord itself, such as "Nelly pinned a
message.", and arrive without a text. `message.system_text()` says in
English what they mean, for logs and exports; it is `None` for messages
somebody wrote. `message.is_system()` tells the two apart.

Deleting many messages:

```rust
# let (ctx, channel): (Ctx, ChannelId) = any();
# let (first, second, third): (MessageId, MessageId, MessageId) = any();
let deleted = channel.purge(&ctx, 50).reason("Spam wave").await?; // the last 50
channel.bulk_delete(&ctx, [first, second, third]).await?;         // chosen ones
```

Discord's bulk delete skips messages older than two weeks. `purge` stops
at the first message that old and returns how many it deleted;
`bulk_delete` deletes such messages one request at a time.
`.newer_than(hours(1))` leaves everything older alone, and `.preview()` only
returns what would be deleted, to ask first.

With `only`, `purge` deletes the messages you choose and leaves the ones
between them. It looks at the last 1000 messages for them; `scan` changes
that. `messages()` returns what was deleted, for a log:

```rust
# let (ctx, channel, user): (Ctx, ChannelId, UserId) = any();
let deleted = channel
    .purge(&ctx, 20)
    .only(move |message| message.author.id == user)
    .messages()
    .await?;
for message in &deleted {
    println!("{}: {}", message.author.username, message.content);
}
```

## Searching messages

`search_messages` finds messages in a whole server, by text, author,
channel or content type:

```rust
# let ctx: Ctx = any();
use rda::model::message::SearchHasOption;

ctx.defer().await?; // the first search in a server can take a while
let found = ctx
    .guild_id()?
    .search_messages(&ctx)
    .content("release")
    .has([SearchHasOption::Link])
    .limit(5)
    .await?;
ctx.reply(format!("{} messages match", found.total)).await?;
```

It returns up to 25 messages at a time; `.offset(25)` reads the next page.
The bot needs Read Message History, and the Message Content intent to
search text.

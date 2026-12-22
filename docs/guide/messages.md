# Messages

Most of what a bot shows people is a message: a command's answer, a
welcome text, a log line in a moderators' channel. This chapter covers
everything around them: sending, editing and deleting, embeds and files,
stickers and voice messages, reactions, formatting, who a message
pings, webhooks, threads and forum posts, and checking permissions
before you try.

All examples below assume `use rda::prelude::*;`.

## One builder for every message

Every message RDA sends is described by a `Reply`. The same value works
as a command's answer, a followup, an edit, a channel message, a direct
message and a webhook message, so code that builds a message does not
need to know where it goes:

```rust
# let log_text: Vec<u8> = any();
let message = Reply::new()
    .content("Deploy finished.")
    .embed(Embed::new().title("Build 42").inline_field("Duration", "3m 12s"))
    .file(Upload::bytes("build.log", log_text));
```

A `&str`, a `String` and an `Embed` convert into a `Reply` by themselves,
so the short forms `ctx.reply("Saved.")` and `ctx.reply(embed)` work
everywhere a `Reply` is taken.

| On a `Reply` | What it does |
|---|---|
| `.content(..)` | The text, up to 2000 characters. |
| `.embed(..)`, `.embeds(..)` | Adds embeds, up to 10 per message. |
| `.file(..)` | Attaches an `Upload`. |
| `.component(..)` | Adds buttons and menus; see [Components and modals](components-and-modals.md). |
| `.poll(..)` | Attaches a `Poll` to a new message; see [Polls](commands.md#polls). |
| `.sticker(..)`, `.stickers(..)` | Adds up to 3 stickers (`StickerId`s); see [Stickers and voice messages](#stickers-and-voice-messages). |
| `.voice_message(..)` | Makes the message a voice message; see [Stickers and voice messages](#stickers-and-voice-messages). |
| `.ephemeral()`, `.ephemeral_if(..)` | Only the user of an interaction sees it. Ignored for channel messages. |
| `.flags(..)` | Message flags such as `MessageFlags::SUPPRESS_EMBEDS` or `SUPPRESS_NOTIFICATIONS`. |
| `.ping(..)`, `.mentions(..)` | Who may be pinged; see [Mentions and pings](#mentions-and-pings). |
| `.tts()` | Sends the message as text-to-speech. |
| `.clear_embeds()`, `.clear_components()` | An edit removes the message's embeds or components. |
| `.replace_message()` | An edit replaces the whole message instead of only the parts it sets. |

A `Reply` is checked against Discord's limits before it is sent: text
length, the number of embeds and their texts, files, poll rules and
component rules. A broken rule fails with an `InvalidMessage` error and
nothing is sent. Call `reply.validate()` to check one yourself.

## Answering a command

A command answers with `ctx.reply(..)` and adds messages with
`ctx.followup(..)`. Both are covered in
[Commands](commands.md#answering), with the `ReplyHandle` they return for
editing or deleting the answer later.

## Sending to a channel or a user

Outside an interaction, send with the extension traits of the prelude.
Their first argument is anything that can reach Discord: a handler
context (`ctx`) or the `Http` client.

```rust
# let (ctx, channel, user): (Ctx, ChannelId, UserId) = any();
// A message in a channel; awaiting gives the sent `Message`.
let sent = channel.send(&ctx, "The server restarts in 5 minutes.").await?;

// A direct message; the DM channel is opened first.
user.send(&ctx, Reply::new().content("Your report was received.")).await?;
```

Direct messages often fail: the user may not share a server with the bot
or may have closed their DMs. Handle Discord's error 50007 instead of
relying on them:

```rust
use rda::http::error::codes;
# async fn handler(ctx: Ctx) -> Result {

if let Err(error) = ctx.user_id().send(&ctx, "Here is your invite code.").await {
    if error.discord_code() != Some(codes::CANNOT_SEND_TO_USER) {
        return Err(error);
    }
    ctx.reply("Your DMs are closed; open them and try again.").ephemeral().await?;
}
# Ok(())
# }
```

To answer a message the bot received, reply to it. The reply is linked
to the original and, unless you add `.ping_reply()`, does not ping its
author:

```rust
# Client::from_env()?
.on(async |message: MessageCreate| {
    if message.content == "!rules" {
        message.reply("Please read the pinned message.").await?;
    }
    Ok(())
})
```

`channel.typing(&ctx)` shows "the bot is typing" for ten seconds or until
the bot sends a message, for a reply that takes a few seconds to compute.

### The context or the bare client

**Pass the context (`&ctx`), not `ctx.http()`, whenever you have one.**
The two reach the same Discord endpoint, but only the context brings
the client's settings along:

| Sent through | Outgoing middleware | Client `allowed_mentions` default | Permission preflight |
|---|---|---|---|
| `&ctx` (any handler, task or job context) | yes | yes | yes, when on |
| `ctx.http()`, an `Http` value | no | no: pings nobody unless the message allows it | no |
| `ctx.http().api()...` (the raw endpoints) | no | no | no |

`Http` is the transport layer and works without a client, so it knows
nothing of the client's middleware, mention policy or cache. That makes
it the right tool for code that must run exactly as written (a script,
a test, an endpoint RDA has no helper for) and the wrong one for
everyday messages. A `Reply` with no `.mentions(..)` or `.ping(..)`
pings nobody wherever it is sent, bare client included. A request body
you build yourself for `ctx.http().api()` is sent exactly as written:
leave out its `allowed_mentions` and Discord's own default applies,
which in a channel message pings everyone written in the text.

## Reading, editing and deleting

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

- An edit changes only what the `Reply` sets; embeds, components and
  attachments stay unless you clear or replace them. Files in an edit
  replace the message's attachments. `.replace_message()` makes the edit
  replace everything, which suits one message that shows different pages.
- The bot can edit only its own messages. Deleting another user's
  message needs the Manage Messages permission.
- `pin` and `unpin` need the Pin Messages permission; `crosspost`
  publishes a message in an announcement channel to the channels that
  follow it; `forward(&ctx, to)` forwards it to another channel the way
  Discord's "Forward" does; `suppress_embeds(&ctx, true)` hides its link
  previews.

Reading messages:

```rust
# let (ctx, channel, message_id): (Ctx, ChannelId, MessageId) = any();
let message = channel.message(&ctx, message_id).await?;     // one message
let last_50 = channel.messages(&ctx).limit(50).collect().await?;
let pins = channel.pinned_messages(&ctx).collect().await?;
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

### Searching messages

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

## Embeds

An `Embed` is the box with a colored stripe, a title, fields, a footer
and images. Build it part by part:

```rust
# let (ctx, other): (Ctx, Embed) = any();
use rda::builders::embed::{EmbedAuthor, EmbedFooter};

let embed = Embed::new()
    .title("Server status")
    .url("https://status.example.com")
    .description("All systems are running.")
    .color(Color::GREEN)
    .inline_field("Players", "42")       // up to three side by side
    .inline_field("Uptime", "6 days")
    .field("Next maintenance", "Sunday") // on a line of its own
    .author(EmbedAuthor::new("Status bot").url("https://example.com"))
    .footer(EmbedFooter::new("Checked every minute"))
    .timestamp(ctx.now());

ctx.reply(embed).await?;                         // an embed alone
ctx.reply("Here it is:").embed(other).await?;   // text and an embed
```

- Footers, authors and images take plain text or a URL, or their own
  types (`EmbedFooter`, `EmbedAuthor`, `EmbedImage`) for icons, links and
  alt text.
- `Color` has Discord's brand colors (`Color::BLURPLE`, `Color::RED`,
  ...), `Color::from_hex("#5865F2")` and `Color::new(0x5865F2)`.
- `ctx.now()` is the current time from the client's clock, so a test with
  a test clock sees the time it set. It is a `Timestamp`: add or subtract
  a `Duration` (`ctx.now() + hours(2)`; `checked_add` and
  `saturating_add` for durations from user input) and show it with
  `.relative()` ("in 2 hours") or another style shortcut.
- Discord's limits (256 characters in a title, 25 fields, 6000
  characters in all the embeds of a message, ...) are checked before
  sending. The constants are in `rda::builders::embed`.
- Mentions in an embed show the name but never ping.

The [`embeds` example](../../examples/examples/embeds.rs) shows a few
complete embeds.

## Files

An `Upload` is a file to send. Make one from bytes in memory or from a
file on disk, and refer to it from an embed as `attachment://<name>`:

```rust
# let (ctx, channel, text): (Ctx, ChannelId, String) = any();
let chart = Upload::path("chart.png")?.description("Sign-ups per week");
let embed = Embed::new()
    .title("Sign-ups")
    .image(format!("attachment://{}", chart.name()));
ctx.reply(Reply::new().embed(embed).file(chart)).await?;

let log = Upload::bytes("error log.txt", text).spoiler();
channel.send(&ctx, Reply::new().content("The log:").file(log)).await?;
```

- File names are cleaned to the characters Discord keeps (`error
  log.txt` becomes `error_log.txt`); use `upload.name()` for the
  `attachment://` reference so it matches.
- `description` is the alt text screen readers read.
- A message holds up to 10 files and 25 MiB in all; a larger message is
  refused before sending. In an interaction, `ctx.details()` says the
  largest file the reply may attach (`attachment_size_limit`).
- Files a user sends to a command arrive as an `Attachment` option; see
  [Options](commands.md#options).

Files that arrive, as an `Attachment` option or in a message's
`attachments`, can be downloaded with `AttachmentExt` (in the prelude):

```rust
# let (ctx, file): (Ctx, Attachment) = any();
let bytes = file.bytes(&ctx).max_size(5 * 1024 * 1024).await?;
file.save(&ctx, "uploads/report.pdf").await?;              // not on wasm32
```

The download goes to Discord's CDN without the bot token. It accepts at
most the attachment's declared size unless `max_size` says otherwise, and
a larger file is a user error. Attachment links expire, so download soon
after receiving the file, or fetch the message again for a fresh link.

## Stickers and voice messages

A message can carry up to three stickers, alone or next to text. Only
new channel messages and forum posts take them; interaction responses
and webhook messages leave them out, and an edit cannot add them.

```rust
# let (ctx, channel, wave): (Ctx, ChannelId, rda::model::id::StickerId) = any();
channel.send(&ctx, Reply::new().content("Welcome!").sticker(wave)).await?;
```

To add a sticker to a server, upload a PNG, APNG or GIF:

```rust
# let (ctx, png): (Ctx, Vec<u8>) = any();
let sticker = ctx.guild_id()?.create_sticker(&ctx, "hello", "wave", png).await?;
```

A voice message is a recording Discord shows as a playable clip with a
waveform. Build a `VoiceMessage` from the audio file's bytes, its length
and its waveform, and send it with `Reply::voice_message`:

```rust
# let (ctx, channel, ogg_bytes, samples): (Ctx, ChannelId, Vec<u8>, Vec<u8>) = any();
use rda::builders::voice::VoiceMessage;

// `samples`: one byte (0 to 255) per point of the waveform preview.
let voice = VoiceMessage::new(ogg_bytes, secs(12), samples);
channel.send(&ctx, Reply::new().voice_message(voice)).await?;
```

- RDA does not decode audio: the duration and the waveform come from
  you, as your recorder or audio library reports them. Discord's own
  clients sample the waveform at most every 100 ms, with at most 256
  samples; up to 300 are accepted.
- The file is sent as `audio/ogg` (Opus in OGG, what Discord's clients
  record); `.content_type("audio/mpeg")` changes that. It must start
  with `audio/`.
- A voice message holds the recording and nothing else: no text,
  embeds, components, poll, stickers or other files. It cannot be
  edited. These rules are checked before sending.
- Voice messages work as channel messages and as a command's first
  answer (`ctx.reply(Reply::new().voice_message(voice))`), not as
  followups or webhook messages. In a server they need the Send Voice
  Messages permission, which the preflight checks.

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

`react`, `unreact`, `clear_reaction` and `reaction_users` take a Unicode emoji, a custom one as `"name:id"` or
`"<:name:id>"`, a guild `Emoji`, an `EmojiId` with its name as
`(id, "name")`, or the emoji of a received reaction. Reacting needs Add
Reactions and Read Message History; clearing others' reactions needs
Manage Messages. The same calls work on a received `MessageCreate`:
take an `EventCtx` in the handler and pass it, as in
`message.react(&ctx, "👋")`.

To react to reactions, handle `ReactionAdd` and `ReactionRemove` (see
[Events](events.md)), wait for one with `handle.wait_for_reaction(..)` on
a command's reply, or gather them with `collect` (see
[Collecting events](events.md#collecting-events)). Reaction events need
the Guild Message Reactions intent, which RDA adds when you register a
handler for them.

## Formatting

`rda::model::format` writes Discord's message markup. Mentions come from
the IDs themselves, timestamps from `Timestamp::format` or its shortcuts
(`.relative()`, `.short_time()`, `.long_date()`, ...), and the markdown
helpers are plain functions returning a `String`:

```rust
# let (ctx, user_input, next_round, config_text): (Ctx, String, Timestamp, String) = any();
use rda::model::format::{bold, code_block, escape_markdown};

let name = escape_markdown(&user_input);   // shown exactly as typed
let text = format!(
    "{} gave {} a point. Next round {}.\n{}",
    ctx.user_id().mention(),               // <@id>
    bold(&name),                           // **name**
    next_round.relative(),                 // "in 5 minutes"
    code_block("toml", &config_text),
);
```

| Helper | Writes |
|---|---|
| `user.mention()`, `role.mention()`, `channel.mention()` | `<@id>`, `<@&id>`, `<#id>` |
| `ctx.mention_command(cmd)` | A clickable command mention; see [Mentioning commands](commands.md#mentioning-commands) |
| `timestamp.format(style)`, `timestamp.relative()`, `.short_time()`, `.medium_time()`, `.short_date()`, `.long_date()`, `.long_date_short_time()`, `.full_date_short_time()`, `.short_date_short_time()`, `.short_date_medium_time()` | `<t:..>`: a date and time every reader sees in their own time zone and language |
| `bold`, `italic`, `underline`, `strikethrough`, `spoiler` | `**..**`, `*..*`, `__..__`, `~~..~~`, `\|\|..\|\|` |
| `code`, `code_block` | Inline code and a code block, safe for text that contains backticks |
| `quote`, `heading`, `subtext`, `hyperlink` | `> ..`, `# ..`, `-# ..`, `[text](<url>)` |
| `custom_emoji`, `message_link`, `channel_link` | `<:name:id>` and links that open a message or channel |
| `escape_markdown` | User text shown as typed, without formatting |
| `escape_mentions` | Mentions broken so they can never ping, whatever the message allows |
| `isolate` | A user name kept from reordering the text around it when it is written right to left |
| `split_message(text, limit)` | Long text cut into messages, keeping code blocks intact in every part |

Put user-provided text through `escape_markdown` before you format it, so
a name like `*star*` shows as typed instead of in italics.

For text built from many pieces, `MessageBuilder` appends them in order.
`push_safe` escapes markdown and breaks mentions, for user text; the
other methods put their text in as given. It does not check Discord's
2000-character limit; cut long results with `split_message`:

```rust
# let (ctx, channel, winner, team_name, scores): (Ctx, ChannelId, UserId, String, String) = any();
use rda::model::format::{MessageBuilder, escape_markdown, split_message};

let text = MessageBuilder::new()
    .push("Winner: ")
    .mention(winner)                       // an ID, user, member, role or channel
    .push(" with ")
    .push_bold(escape_markdown(&team_name))
    .push_codeblock("txt", &scores)        // on its own lines
    .quote("Thanks for playing!")
    .build();
for part in split_message(&text, 2000) {
    channel.send(&ctx, part).await?;
}
```

Going the other way, `Mention::parse("<@!80351110224678912>")` reads a
user, role or channel mention (`UserId::from_mention` and its siblings
read one kind), `InviteCode::parse` (in `rda::model::utils::args`)
takes an invite code or a `discord.gg` / `discord.com/invite` link, and
`strip_markdown` removes the markdown markers from text while keeping
the text, for logs and other places where markdown does not render.

### Repeating user text safely

`content_safe` writes mentions the way the client shows them, so text a
user typed can be echoed, logged or quoted without pinging anyone:
`<@id>` becomes `@name`, `<@&id>` `@name`, `<#id>` `#name`, and
`@everyone` and `@here` are broken. `rda::helpers::content_safe` takes
the names from the cache; `ContentSafe` switches the parts on and off.
In a command, a `CleanContent` parameter does it for you:

```rust
use rda::interaction::CleanContent;

/// Repeats what you say
#[command(prefix)]
async fn say(ctx: Ctx, #[option(rest)] text: CleanContent) -> Result {
    ctx.reply(text.into_string()).await?;
    Ok(())
}
```

Messages RDA sends ping nobody by default anyway (see below); cleaned
text also reads right where mentions do not render, and stays harmless
if the allowed mentions are widened later.

## Mentions and pings

A mention in a message's text shows the name, but **RDA's messages ping
nobody by default**: no user, no role, no `@everyone`, and not the author
of a message being replied to. Allow pings per message:

```rust
# let (ctx, channel, winner_id, text): (Ctx, ChannelId, UserId, String) = any();
// Ping one user written in the text.
let winner = winner_id.mention();
ctx.reply(format!("{winner} won the raffle!")).ping(winner).await?;

// Ping every user mention in the text, never roles or @everyone.
channel
    .send(&ctx, Reply::new().content(text).mentions(AllowedMentions::none().all_users()))
    .await?;
```

`AllowedMentions` has `none()` and `all()`, `all_users()` and
`users([..])`, `all_roles()` and `roles([..])`, `everyone()` and
`replied_user()`. Only mentions that are in the text *and* allowed
notify anyone; Discord takes at most 100 IDs of each kind.

To change the default for the whole bot, set it on the client. A message
that chose its own (`ping` or `mentions`) keeps its choice:

```rust
Client::from_env()?
    .allowed_mentions(AllowedMentions::none().all_users())
```

The client default applies to messages sent through a context, which
pass the outgoing middleware; calls on the bare `Http` client keep the
per-message default of nobody (see
[The context or the bare client](#the-context-or-the-bare-client)).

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
- A bot that creates webhooks itself (`http.api().create_webhook(..)`,
  which needs the Manage Webhooks permission) can share its connection
  pool and rate limiter with `WebhookHttp::with_http(&http, credentials)`,
  where `WebhookCredentials::new(webhook.id, token)` holds the ID and the
  token Discord returned. The bot token is still not sent with webhook
  requests.
- The token is a permanent secret: anyone who has it can post in the
  channel. It never appears in `Debug` output, logs or errors.
- Once Discord answers that the webhook was deleted or its token is
  invalid, every further request fails with `HttpError::WebhookGone`
  without being sent (`webhook.is_gone()` tells), since repeated tries
  get the IP restricted.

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

A thread is a channel, so `send`, `messages` and the other channel
helpers work on its ID. `edit_thread(&ctx)` changes the name, slowmode,
auto-archive time and a forum post's tags; `archive`, `lock` and
`unarchive` are shortcuts for the common changes. Thread names are 1 to
100 characters.

The bot joins and leaves threads with `join_thread` and `leave_thread`
(the thread must not be archived), and `guild.active_threads(&ctx)` lists
a guild's active threads with the bot's memberships in them:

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
# let (ctx, forum, question_tag): (Ctx, ChannelId, rda::model::id::TagId) = any();
let post = forum
    .create_post(&ctx, "Bot does not answer")
    .content("Since the update the bot ignores slash commands.")
    .tag(question_tag)                 // a TagId from the channel's available tags
    .auto_archive(ThreadAutoArchiveDuration::SevenDay)
    .await?;
ctx.reply(format!("Posted: {}", post.id.mention())).ephemeral().await?;
```

The first message is required; set it with `content`, `embed`, `file`
(the images of a media channel post go here), or a whole `Reply` with
`message(..)` for components and allowed mentions. A post takes up to 5
tags, and a forum that requires a tag refuses a post without one.

## Permissions

Discord refuses a request the bot has no permission for, and too many
refused requests count against the bot's limit on invalid requests. RDA
gives you three ways to check first.

**The command's own requirements.** `bot_permissions` and
`user_permissions` on `#[command]` are checked from the interaction
before the handler runs; see
[Required permissions](commands.md#required-permissions).
`ctx.app_permissions()` and `ctx.user_permissions()` read the same
values from the interaction for the channel it was used in.

**Anyone's permissions in any channel.** `Resolver::permissions_in`
computes a member's permissions in a channel, with roles, channel
overwrites, timeouts and a thread's parent taken into account. The
pieces come from the cache when it has them, else from Discord:

```rust
/// Tells whether a member can read a channel
#[command(guild_only)]
async fn can_read(ctx: Ctx, member: UserId, channel: ChannelId) -> Result {
    let permissions = ctx.permissions_in(member, channel).await?; // this guild
    let can = permissions.contains(Permissions::VIEW_CHANNEL);
    ctx.reply(format!("{}: {can}", member.mention())).ephemeral().await?;
    Ok(())
}

// Elsewhere, with the guild given:
# let (ctx, guild, user, channel): (Ctx, GuildId, UserId, ChannelId) = any();
let permissions = ctx.resolve().permissions_in(guild, user, channel).await?;
```

**The permission preflight.** The helpers of this chapter (sending,
deleting, pinning, reacting, creating threads and posts, moderation, ...)
check against the cache before each request when they are called through
a handler context. It is on by default; turn it off on the client
builder to send every request and let Discord decide:

```rust
Client::from_env()?
    .preflight(false)
```

- When the bot is known to lack a permission, nothing is sent and the
  helper fails with a `MissingPermissions` user error that says what is
  missing, such as `Pin Messages missing in <#123>`. A command's error
  handler shows it to the user like any user error.
- When the cache cannot tell (the data is missing, the channel is hidden
  from the bot), the request is sent and Discord decides.
- The preflight never grants anything and only checks the bot. Never use
  it to decide what a *user* may do; that is what `user_permissions`
  and `permissions_in` are for.
- It needs the cache, and calls made with the bare `Http` client skip
  it. `rda::helpers::preflight::Preflighter` runs the same checks from
  code of your own.

## Next

- [Components and modals](components-and-modals.md): buttons, select
  menus and forms on these messages.
- [Events](events.md): messages, reactions and threads as they happen.

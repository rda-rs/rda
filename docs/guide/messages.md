# Send messages

Most of what a bot shows people is a message: a command's answer, a
welcome text, a log line in a moderators' channel. All of them are built
the same way.

All examples below assume `use rda::prelude::*;`. For
messages that exist, see [Read, edit and search messages](reading-messages.md).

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
| `.poll(..)` | Attaches a `Poll` to a new message; see [Polls](polls.md). |
| `.sticker(..)`, `.stickers(..)` | Adds up to 3 stickers (`StickerId`s); see [Stickers and voice messages](embeds-and-files.md#stickers-and-voice-messages). |
| `.voice_message(..)` | Makes the message a voice message; see [Stickers and voice messages](embeds-and-files.md#stickers-and-voice-messages). |
| `.ephemeral()`, `.ephemeral_if(..)` | Only the user of an interaction sees it. Ignored for channel messages. |
| `.flags(..)` | Message flags such as `MessageFlags::SUPPRESS_EMBEDS` or `SUPPRESS_NOTIFICATIONS`. |
| `.ping(..)`, `.mentions(..)` | Who may be pinged; see [Mentions and pings](formatting.md#mentions-and-pings). |
| `.tts()` | Sends the message as text-to-speech. |
| `.clear_embeds()`, `.clear_components()` | An edit removes the message's embeds or components. |
| `.replace_message()` | An edit replaces the text, the embeds and the components, also the ones the reply does not set. Files stay. |
| `.clear_files()`, `.keep_file(id)` | An edit removes the message's files, or all but the ones you keep. |
| `.nonce("raffle-17")` | Discord posts the message once, even when your code sends it again within a few minutes. |

A `Reply` is checked against Discord's limits before it is sent: text
length, the number of embeds and their texts, files, poll rules and
component rules. A broken rule fails with an `InvalidMessage` error and
nothing is sent. Call `reply.validate()` to check one yourself.

## Answering a command

A command answers with `ctx.reply(..)` and adds messages with
`ctx.followup(..)`. Both are covered in
[Answering](replying.md), with the `ReplyHandle` they return for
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
or may have closed their DMs. Handle that error instead of relying on
them:

```rust
# async fn handler(ctx: Ctx) -> Result {
if let Err(error) = ctx.user_id().send(&ctx, "Here is your invite code.").await {
    if !error.is_dm_closed() {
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
.intents(Intents::MESSAGE_CONTENT) // to read `content`; see Intents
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
it the right tool for code that must run exactly as written
([a script](rest-only.md), a test, an endpoint RDA has no helper for)
and the wrong one for everyday messages. A `Reply` with no `.mentions(..)` or `.ping(..)`
pings nobody wherever it is sent, bare client included. A request body
you build yourself for `ctx.http().api()` is sent exactly as written:
leave out its `allowed_mentions` and Discord's own default applies,
which in a channel message pings everyone written in the text.

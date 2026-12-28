# Embeds, files and stickers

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

To change an embed that was sent, turn the received one back into an
`Embed`:

```rust
# let (ctx, report): (Ctx, Message) = any();
use rda::builders::embed::EmbedField;

if let Some(received) = report.embeds.first() {
    let mut embed = Embed::from(received).color(Color::GREEN);
    if let Some(place) = embed.field_index("Status") {
        embed = embed.replace_field(place, EmbedField::new("Status", "Closed"));
    }
    report.edit(&ctx, embed).await?;
}
```

`insert_field`, `remove_field` and `clear_fields` change the other fields.

An `Embed` can be a field of your settings or of what you store: it is
read and written in Discord's own JSON shape, which embed editors on the
web make too.

(Run `cargo add serde --features derive` first.)

```rust
#[derive(serde::Deserialize)]
struct Welcome {
    channel: ChannelId,
    embed: Embed,
}
```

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
  `attachment://` reference so it matches. Debug builds log a warning when
  a new message refers to a file it does not have.
- To send a file from another website, download it with a
  [`Fetcher`](web-requests.md) and give the bytes to `Upload::bytes`.
- `description` is the alt text screen readers read.
- A message holds up to 10 files and 25 MiB in all; a larger message is
  refused before sending. In an interaction, `ctx.details()` says the
  largest file the reply may attach (`attachment_size_limit`).
- Uploads get two minutes instead of the usual 15 seconds. For a slow
  connection, build the REST client with `HttpBuilder::upload_timeout`, or
  set `.timeout(..)` on a single request of `ctx.http().api()`.
- Files a user sends to a command arrive as an `Attachment` option; see
  [Options](options.md).

Files that arrive, as an `Attachment` option or in a message's
`attachments`, can be downloaded with `AttachmentExt` (in the prelude):

```rust
# let (ctx, file): (Ctx, Attachment) = any();
let bytes = file.bytes(&ctx).max_size(5 * 1024 * 1024).await?;
file.save(&ctx, "uploads/report.pdf").await?;              // not on wasm32
```

The download goes to Discord's CDN without the bot token. It accepts files
up to 20 MiB unless `max_size` says otherwise, and a larger file is a user
error. Attachment links expire, so download soon
after receiving the file, or fetch the message again for a fresh link.

To send a file on, `to_upload` downloads it and keeps its name, alt text and
spoiler mark:

```rust
# let (ctx, file, log): (Ctx, Attachment, ChannelId) = any();
let copy = file.to_upload(&ctx).await?;
log.send(&ctx, Reply::new().content("Somebody deleted this:").file(copy)).await?;
```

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

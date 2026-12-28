# Command options

Every parameter after the context is an option. Its Rust type decides
what a user can enter, and `Option<T>` makes it optional:

| Rust type | Discord option |
|---|---|
| `String` | Text |
| `i64`, `i32`, `u8`, ... | Integer (narrow types are limited to their range) |
| `f64` | Number |
| `bool` | True/false |
| `User` | A user picker, read as the user |
| `Member` | A user picker, read as the user and their server membership |
| `Role` | A role picker, read as the role |
| `UserOrMember` | A user picker, read as the user and, when they are in the server, the member |
| `ResolvedChannel` | A channel picker, read as the channel |
| `TextChannel`, `VoiceChannel`, `Thread`, `ForumChannel`, `CategoryChannel` | A channel picker offering only that kind |
| `Mentionable` | A user or role picker, read as a member, user or role |
| `Attachment` | A file upload, read as the file's name, size, type and URL |
| `UserId`, `ChannelId`, `RoleId` | A user, channel or role picker, read as the ID |
| `rda::model::id::GenericId` | A user or role (mentionable), read as the ID |
| `rda::model::id::AttachmentId` | A file upload, read as the ID |
| `Duration` | Text such as `10m`, `2h` or `1h30m`, read as a `std::time::Duration` |
| `Timestamp` | Text with a time, such as `<t:1766700000>` or `2027-01-31T18:00:00Z` |
| `Color` | Text with a color, such as `#5865F2` or `blue` |
| `EmojiId` | Text with a custom emoji, read as its ID |
| `InviteCode` (`rda::model::utils::args`) | Text with an invite link or code, read as the code |
| `MessageLink` (`rda::model::utils::args`) | Text holding a message link ("Copy Message Link"), read as the server, channel and message IDs |
| a `#[derive(Choice)]` enum | A fixed list of choices |

`Member` (also in the prelude) and the channel types live in
`rda::interaction::resolved`,
`User` in `rda::model::user`, `Role` (also in the prelude; the short name of `GuildRole`) in `rda::model::guild` and
`Attachment` in `rda::model::message`. Discord sends the users, members,
roles, channels and files an option names together with the command, so
reading them makes no request and needs no cache.

A `Member` exists only in a server. Used outside one, a required `Member`
answers the user "This only works in a server." and the handler does not
run; an `Option<Member>` is `None`, so the command can fall back to a
`User`. A user who is not a member of the server is treated the same way
(with its own message). When a command takes both, as a ban does, use
`UserOrMember`: it has the `user` and an optional `member`.

```rust
/// Announces a member in a channel
#[command(guild_only)]
async fn welcome(
    ctx: Ctx,
    #[option(desc = "Who to welcome")] member: Member,
    #[option(desc = "Where to post")] channel: TextChannel,
) -> Result {
    ctx.reply(format!("Welcome {} in #{}!", member.display_name(), channel.name))
        .await?;
    Ok(())
}
```

Describe and limit an option with `#[option(..)]`:

(`rand` makes random numbers: `cargo add rand`.)

```rust
/// Rolls dice
#[command]
async fn roll(
    ctx: Ctx,
    #[option(desc = "How many sides (default 6)", min = 2, max = 100, default = 6)] sides: i64,
    #[option(desc = "How many dice (default 1)", min = 1, max = 10, default = 1)] count: u8,
) -> Result {
    let rolls: Vec<_> = (0..count).map(|_| rand::random_range(1..=sides)).collect();
    ctx.reply(format!("You rolled {rolls:?}.")).await?;
    Ok(())
}
```

Keys: `name`, `desc`, `min`, `max` (numbers), `min_length`, `max_length`
(text), `channel_types` (channels), `types` (files), `default`, and
[`autocomplete`](autocomplete.md). Discord enforces the limits in its client, so
the handler only sees valid values. Required options must come before
optional ones; the macro tells you if they do not.

`default = <expr>` makes an option optional while the parameter keeps its
plain type: when the user leaves the option out, the handler gets the
expression's value instead of `None`. Write the type itself (`sides: i64`,
not `Option<i64>`); a string literal works for `String`
(`default = "en"`), and any other expression of the parameter's type is
fine too (`default = Unit::Celsius`, `default = MAX_SIDES`). The
expression is evaluated each time the option is missing. Discord never
sees the default, so mention it in the description if users should know
it. Defaults work the same in `#[derive(Args)]` fields and for prefix
commands, where a missing word takes the default.

`channel_types = [text, announcement]` limits the channels a
`ResolvedChannel` or `ChannelId` option offers. The names are Discord's
channel types in lowercase without `GUILD_`: `text`, `dm`, `voice`,
`group_dm`, `category`, `announcement`, `announcement_thread`,
`public_thread`, `private_thread`, `stage_voice` (or `stage`),
`directory`, `forum`, `media`. `TextChannel` (text and announcement),
`VoiceChannel` (voice and stage), `Thread` (all threads), `ForumChannel`
(forum and media) and `CategoryChannel` set it for you. `Thread` is the only
one you import: `use rda::interaction::resolved::Thread;`.

`types = ["image", ".zip"]` limits the files an `Attachment` option
accepts: the groups `image`, `video` and `audio`, or extensions starting
with a dot, at most 10. Discord filters the file picker, but only by file
name and only in clients that support it, so RDA checks the file again
and answers the user "`file` must be an image or a .zip file." when it
does not match. Still check the file's contents before trusting them.

```rust
use rda::model::message::Attachment;

/// Sets the server banner
#[command(guild_only)]
async fn banner(
    ctx: Ctx,
    #[option(desc = "The new banner", types = ["image"])] image: Attachment,
) -> Result {
    ctx.reply(format!("Got {} ({} bytes).", image.filename, image.size))
        .await?;
    Ok(())
}
```

## Time zones

A `TimeZone` parameter (feature `cron`) takes a name such as `Europe/Berlin`
and suggests names while the user types. `zone.next(7, 30, ctx.now())` is the
next 7:30 there, `zone.parse(..)` reads a time a user wrote.

## Durations

Discord has no duration option, so a `Duration` parameter is a text
option that RDA parses: whole numbers, each followed by a unit (`s`, `m`,
`h`, `d`, `w`, or the words `seconds`, `minutes`, `hours`, `days`,
`weeks`), such as `30s`, `10m`, `1h30m`, `1 day` or `2w`. A bare number is
refused, since `10` could mean seconds or minutes. Text that does not
parse answers the user "`length` is not a duration such as `10m`, `2h` or
`1h30m`." (in German for German users; the key `rda-invalid-duration`
translates it) and the handler does not run. A prefix command reads the
same syntax.

```rust
/// Starts a slow mode
#[command(guild_only)]
async fn slowmode(
    ctx: Ctx,
    // Discord allows up to 6 hours.
    #[option(desc = "Time between messages, such as 30s or 5m", max = hours(6))]
    interval: Duration,
) -> Result {
    ctx.reply(format!("Slow mode: {} seconds.", interval.as_secs()))
        .await?;
    Ok(())
}
```

`0s` is a valid duration; `min` and `max` say what the command allows, and
a user who writes something else is told the limit.

For a fixed list of values, see [Choices and option groups](option-choices.md).

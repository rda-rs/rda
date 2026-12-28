# Formatting and mentions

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
| `ctx.mention_command(cmd)` | A clickable command mention; see [Mentioning commands](command-groups.md#mentioning-commands) |
| `timestamp.format(style)`, `timestamp.relative()`, `.short_time()`, `.medium_time()`, `.short_date()`, `.long_date()`, `.long_date_short_time()`, `.full_date_short_time()`, `.short_date_short_time()`, `.short_date_medium_time()` | `<t:..>`: a date and time every reader sees in their own time zone and language |
| `bold`, `italic`, `underline`, `strikethrough`, `spoiler` | `**..**`, `*..*`, `__..__`, `~~..~~`, `\|\|..\|\|` |
| `code`, `code_block` | Inline code and a code block, safe for text that contains backticks |
| `quote`, `heading`, `subtext`, `hyperlink` | `> ..`, `# ..`, `-# ..`, `[text](<url>)` |
| `custom_emoji`, `message_link`, `channel_link` | `<:name:id>` and links that open a message or channel |
| `scheduled_event_link`, `GuildNavigation` | A link that shows an event, and links to pages of the server such as "Channels & Roles" |
| `escape_markdown` | User text shown as typed, without formatting; links and emojis in it still work |
| `escape_mentions` | Mentions broken so they can never ping, whatever the message allows |
| `safe` | `escape_markdown` and `escape_mentions` at once, for a name or a reason in your own text |
| `isolate` | A user name kept from reordering the text around it when it is written right to left |
| `truncate(text, limit)` | Text cut to a limit, with `…` at the end |
| `join_fitting(items, separator, limit, more)` | As many items of a list as fit, then for example "and 12 more" |
| `duration(length)` | A length such as `1d12h`, which a `Duration` option reads |
| `split_message(text, limit)` | Long text cut into messages, keeping code blocks intact in every part |

Put user-provided text through `escape_markdown` before you format it, so
a name like `*star*` shows as typed instead of in italics. Cut first and
escape afterwards: `safe(&truncate(&reason, 200))`.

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
    .push_code_block("txt", &scores)       // on its own lines
    .push_quote("Thanks for playing!")
    .build();
for part in split_message(&text, 2000) {
    channel.send(&ctx, part).await?;
}
```

Going the other way, `Mention::parse("<@!80351110224678912>")` reads a
user, role or channel mention (`UserId::from_mention` and its siblings
read one kind), `InviteCode::parse` (in `rda::model::utils::args`)
takes an invite code or a `discord.gg` / `discord.com/invite` link,
`Mention::find_all(text)`, `CustomEmoji::find_all(text)` and
`InviteCode::find_all(text)` go through all mentions, custom emojis or
invite links of a text, and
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

## Emojis

A normal emoji is just text: `"👍"`. An emoji of your own can belong to the
**bot** (an *application emoji*). It then works in every server and needs no permission. Upload it on
the **Emojis** page of the Developer Portal, or once in code:

```rust
# let http: Http = any();
use rda::model::format::custom_emoji;

let app = http.api().get_my_application().await?.id;
let found = app.fetch_emojis(&http).await?.into_iter().find(|emoji| &*emoji.name == "check");
let check = match found {
    Some(emoji) => emoji,
    None => app.create_emoji(&http, "check", std::fs::read("assets/check.png")?).await?,
};

let text = format!("{} Done", custom_emoji(&check.name, check.id, check.animated));
let button = Button::success("Done", "done").emoji(&check);
```

`guild.create_emoji(&ctx, "party", image)` adds an emoji to a server instead,
for its members to use. It needs the Create Expressions permission.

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
[The context or the bare client](messages.md#the-context-or-the-bare-client)).

# Options from text

How the words after a prefix command become typed options.

The options of a hybrid command are read from the message text, in order,
with RDA's argument reader (`rda::model::utils::args`):

- Words are separated by spaces; quotes group them: `!tag "release notes"`.
- `Option<T>` options may be left out; when the next word does not parse
  as `T`, it is left for the next option. So is a quote that is never
  closed, as in `'tis the season`. In a `prefix_only` command they may stand
  before required ones.
- `#[option(rest)]` on the last option takes the rest of the text as typed:

  ```rust
  /// Repeats a text
  #[command(prefix)]
  async fn echo(ctx: Ctx, times: u8, #[option(rest)] text: String) -> Result {
      ctx.reply(text.repeat(usize::from(times))).await?;
      Ok(())
  }
  ```

- `#[option(greedy)]` on a `Vec<T>` takes as many arguments as parse as
  `T` (at least one), and leaves the first one that does not for the
  next option: `!tag @alex @sam release notes`. `T` is any type a prefix
  option can be, `Member` and `Role` included. Discord has no list
  options, so the command must be `prefix_only` (a hybrid command gets a
  compile error; take a `String` and split it there).
- `#[option(flag)]` on a `bool` is `true` when the text has `--name`
  (the option's name, any case) anywhere, and `false` otherwise; the flag
  is taken out before the other options are read. `—name` counts too,
  since phone keyboards turn `--` into an em dash, and a quoted
  `"--name"` is plain text. In the slash form a flag is an optional
  boolean option.
- `#[option(flag)]` on any other type takes a value: with
  `#[option(flag)] days: Option<u8>`, both `!warnings --days 7` and
  `!warnings --days=7` give `Some(7)`. Quotes group words, as in
  `--kind "two words"`. In the slash form it is an ordinary option.

  ```rust
  /// Tags users
  #[command(prefix_only)]
  async fn tag(
      ctx: Ctx,
      #[option(greedy)] users: Vec<Member>,
      #[option(flag)] silent: bool,
      #[option(rest)] note: Option<String>,
  ) -> Result {
      // `!tag @alex @sam --silent release notes`
      Ok(())
  }
  ```

  `rest`, `greedy` and `flag` exclude each other, and none of them works
  in a `#[derive(Args)]` group. The built-in prefix help shows the
  command above as `!tag <users...> [--silent] [note...]`.
- `CodeBlock` and `KeyValueArgs` (from `rda::interaction::prefix`) read
  text with structure; take them with `#[option(rest)]` so they get all
  of it. A `CodeBlock` must be a code span or fenced block (with its
  language, if named on the first line); `KeyValueArgs` reads
  `color=red title="Release notes"` (values quoted like any argument, a
  repeated key keeps its last value). In the slash form both are string
  options; there a `CodeBlock` also takes plain text as code, since
  backticks are awkward to type in an option.

  ```rust
  use rda::interaction::prefix::KeyValueArgs;

  /// Creates an embed
  #[command(prefix)]
  async fn embed(ctx: Ctx, #[option(rest)] fields: KeyValueArgs) -> Result {
      let title = fields.get("title").unwrap_or("Untitled");
      ctx.reply(format!("{title} ({} fields)", fields.len())).await?;
      Ok(())
  }
  ```

- `min`, `max`, `min_length` and `max_length` are checked by the framework
  for messages, as Discord checks them for slash commands.
- Text that does not fit gets a reply explaining what is wrong, such as
  "Argument 1: expected an integer, got `abc`."

For a `#[derive(Choice)]` enum, users type a choice's value or its name, in
any case; a name with spaces needs quotes. With `choices = [..]` they type
one of the values; anything else is answered with the list, such as
"`seat` must be one of: `window`, `aisle`."

Option types must work both ways: strings, integers, `f64`, `bool`,
`Duration`, `UserId`, `ChannelId` and `RoleId` (a mention or an ID),
`EmojiId`, `Timestamp`, `Color`, `InviteCode`,
and `MessageLink`: a link such as
`https://discord.com/channels/<server>/<channel>/<message>` (also from
the `canary.` and `ptb.` clients, with `@me` for DMs, or wrapped in
`<..>`), read as its three IDs.

`User`, `Member`, `UserOrMember` and `Role` (and `Option` of them) work
too, with the `cache` feature (on by default). From a message they are looked up
in this order:

1. A mention (`<@id>`, `<@!id>`, `<@&id>` for roles) or a raw ID: the
   object is fetched (the invoking user and member come from the
   message; roles from the cache, else from Discord). An ID that names
   nothing is an error.
2. Otherwise a name, compared without case: for users and members their
   username, display name or server nickname, found with Discord's
   member search (one request per lookup, so mentions are cheaper); for
   roles the role name, from the cache or else from Discord. `@alex` typed
   as text counts as `alex`. Only exact names count: `ale` does not find
   `alex`. A name several members or
   roles share is refused with "use a mention or an ID".

`Member` and `Role` need a server: in a DM a required one answers
"This only works in a server.", an optional one reads as `None`. In a DM
a `User` name matches only the author. An optional parameter whose name
matches nothing reads as `None` and leaves the word for the next option,
like other optional options.

An `Attachment` parameter takes the next file of the message, in the
order they were attached, and no word of the text; `Option<Attachment>`
is `None` when no file is left. A command written for both forms gets the
file option in its slash form.

Channels work the same way: `ResolvedChannel` (any channel or thread),
`TextChannel`, `VoiceChannel`, `Thread`, `ForumChannel` and `CategoryChannel` (and
`Option` of them). A mention (`<#id>`) or an ID is looked up in the
cache, else fetched from Discord; a name (with or without `#`, compared
without case) is searched among the server's cached channels and
threads, or its channels from Discord when the cache does not have the
server. Only channels of the server the command was used in count, and
channels the cache knows the user cannot see count as missing, as in the
slash command's channel picker. A channel of the wrong type is refused
("<#id> is not a voice channel"); a name is matched against the
channels of the right type only.

A `Message` parameter (and `Option<Message>`) takes a message link
(**Copy Message Link**), `channel-message` (the client's
**Copy ID** with Shift held) or a message ID in the channel the command
was used in, and fetches the message from Discord. The message must be in
the same server (or DM); one in another channel needs a channel the user
can read (View Channel and Read Message History, from the cache; when
the cache cannot tell, the command asks for a message from the current
channel). When the bot lacks access the user is told which permissions
it needs there; an unknown message is "there is no message with the ID
`..` in <#channel>". In the slash form a `Message` is a string option
read the same way.

A `#[derive(Args)]` group needs `#[args(prefix)]` for a `prefix` command. Extractors must implement `HybridExtract` (`State<T>`,
`Http`, the cache and `GuildConfig<T>` do); an interaction-only extractor such as
`Target<User>` is a compile error, and the first parameter must be `Ctx`.

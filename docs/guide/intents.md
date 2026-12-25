# Intents

Intents tell Discord which events to send. RDA adds the intents your
handlers need by itself: registering a `GuildMemberAdd` handler adds the
Server Members intent. Without any handler the bot asks only for
`GUILDS`; slash commands, components and modals need no intents at all.

The cache policy adds intents the same way: keeping bans adds
`GUILD_MODERATION`, keeping messages adds the message intents. Resources
the cache keeps by default add none.

Presence updates are often most of a bot's traffic. If they are more
than 70% of the events the bot receives, the client logs a warning once;
drop `GUILD_PRESENCES` if the bot does not read presences.

Three cases need you:

- **Leaving an intent out:** message, reaction and typing events come from
  servers and from direct messages, so a handler for them asks for both. A bot
  that ignores direct messages can leave them out, and Discord never sends
  them: `.without_intents(Intents::DIRECT_MESSAGES)`.
- **Privileged intents** (Server Members, Presence, Message Content) must
  also be switched on for the bot in the Developer Portal, under **Bot ›
  Privileged Gateway Intents**. Once more than 10,000 users can see the bot,
  Discord reviews it and must agree, and you apply again every year (Discord
  tells you when), so ask only for what you need. If one is
  missing there, the bot stops at
  start-up with an error that names it. A cache policy that needs one
  (members besides the bot, other users in thread member lists,
  presences) does not add it: the client logs a warning until you ask
  for it with `.intents(..)`. Until then that data is incomplete, not
  empty: the cache still holds the bot, members in voice channels and
  the bot's own thread memberships.
- **Message Content** does not belong to any event, so RDA cannot infer
  it. Ask for it when you read the text of messages:

  ```rust
  Client::from_env()?
      .intents(Intents::GUILDS | Intents::MESSAGE_CONTENT)
  ```

  Without it, `content` is empty except in direct messages, messages
  that mention the bot, and the bot's own messages.

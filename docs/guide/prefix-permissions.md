# Permissions of prefix commands

Discord enforces a slash command's settings itself; for messages RDA
enforces them:

- `guild_only` (or `contexts` without `bot_dm`) refuses DMs, and
  `contexts` without `guild` refuses server channels ("This only works
  in DMs."). A message in a DM with the bot is the `bot_dm` context;
  `private_channel` alone does not allow it.
- `default_permissions` is required like `user_permissions`
  (`admins_only` means Administrator).
- `user_permissions` are computed from the roles in the message and the
  roles and channel overwrites in the **cache**. When the cache cannot
  tell (the server is still loading, or the cache is off), the use is
  refused with "This is temporarily unavailable." Authority is never
  assumed.
- `bot_permissions` are checked against the cache when it knows them;
  otherwise the request goes to Discord, which refuses what the bot may
  not do.
- `owners_only`, `check`, `cooldown` and `concurrency` work as for slash
  commands. The role checks `requires_role` and `any_role` read the
  roles of the message's member; in DMs they refuse with "This only
  works in a server.".
- `nsfw` and `requires_sku` commands are refused from messages: only an
  interaction tells reliably whether a channel is age-restricted for the
  user and what they are entitled to.

Middleware and error handlers run for prefix uses as for slash uses; see
[Answering](prefix-answers.md).

## Server command permissions (Integrations)

> **Read this if servers restrict your commands.** Server admins can
> allow or deny each command for users, roles and channels under
> *Server Settings > Integrations*. Discord applies these overwrites to
> the slash command only; a message reaches your bot regardless.

RDA reads a server's overwrites (one request, kept for a minute and
refreshed when Discord reports a change) and **refuses** a prefix use
with "This only works with the slash command." when any overwrite of
the command, or of the whole bot, **denies** the user, one of their
roles, `@everyone`, the channel, a thread's parent channel or all
channels. A `prefix_only` command has no overwrites of its own, so only
those of the whole bot count for it. Members with Administrator pass, as on Discord. When the
overwrites cannot be read, uses in that server are refused as
temporarily unavailable.

Discord does not document how it weighs overwrites against each other,
so RDA does not imitate it: **allow overwrites grant nothing from
messages**. With "`@everyone` denied, Moderators allowed", moderators
must use the slash command too, where Discord decides exactly. Without
any deny overwrite nothing changes.

To ignore the overwrites for messages, for a bot whose servers do not
use them or that guards its prefix commands with `user_permissions` and
checks, turn the check off:

```rust
PrefixConfig::new().prefix("!").without_command_permissions()
```

Then a member an admin barred from a command can still run it from a
message.

# Missing permissions

Code: `missing-permissions` · `ErrorKind::MissingPermissions { missing, holder }` · shown to the user when found before sending

## What happens

Someone lacks a permission for what was asked; `holder` says who.

- `PermissionHolder::User`: the user lacks a permission the command
  requires (`user_permissions`). The user is told which.
- `PermissionHolder::Bot`: the bot lacks it. Either the command's
  `bot_permissions` or RDA's permission check found it before sending
  (the user is told what is missing), or Discord refused with error
  50013. Discord does not say which permission was missing, so then
  `missing` is empty and the error is internal.

## What to do

- Give the bot's role the permission, in the server settings or in the
  channel's overrides. The bot also cannot act on roles or members above
  its own highest role.
- Declare what a command needs with `bot_permissions` and
  `user_permissions`, so users get a clear message before anything is
  sent; see [Required permissions](../command-permissions.md#required-permissions).
- `error.culprit()` is `Culprit::Permissions`: a setup problem in the
  server, not a bug.

## Seen as

The handler's log line: `error_code=missing-permissions`. When Discord
refused, it is a warning with a `docs` link to this page; when RDA found the
missing permission first and told the user, it is an INFO line.

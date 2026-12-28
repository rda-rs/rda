# Changing a bot that is running

Your bot is out: servers have settings, reminders wait, and old messages
have buttons. A new build must still understand all of that. New commands and
handlers are always safe. This page is about renaming, changing and removing.

## Names are storage keys

RDA finds saved data by the names in your code.

| You rename or change | What happens to saved data | Do this |
|---|---|---|
| a component or modal template | old buttons stop working | never edit it; add a second handler |
| a `#[job]` function | its saved jobs wait and then die | `former_names = ["old"]` |
| a job's `queue` | its waiting jobs still run, with a warning | nothing |
| a job's payload | old jobs die as unreadable | `version` and `migrate_from` |
| `ConfigSection::NAME` | every server is back to the defaults | `FORMER_NAMES` |
| a settings field | the settings fail to load | `#[serde(alias = "old")]` |
| a plugin's type, without `name()` | its on/off switches are forgotten | always write `name()` |
| the steps of a flow | running flows break | raise `version` |
| a persistent View's `name` or state | open menus are invalid | keep the name; `#[serde(default)]` |
| a cluster task's function | it counts from now again | nothing |
| a command's subcommands or options | until the commands are synced, users read "This command was changed." | nothing |
| the View secret | every open menu is invalid | [rotate it](persistent-views.md#rotate-the-key) |

Details: [jobs](job-payloads.md),
[settings](settings.md#changing-the-settings-type-later),
[flows](flows.md), [persistent Views](persistent-views.md).

## Buttons that are already out

A button keeps the custom ID it was sent with, for years. Say
`approve:{author}` also needs the channel now. Add a handler, and let the old
one live:

```rust
# async fn approve(ctx: ComponentCtx, author: UserId, channel: Option<ChannelId>) -> Result { Ok(()) }
#[component("approve:{author}")]
async fn approve_old(ctx: ComponentCtx, author: UserId) -> Result {
    approve(ctx, author, None).await
}

#[component("approve2:{author}:{channel}")]
async fn approve_in(ctx: ComponentCtx, author: UserId, channel: ChannelId) -> Result {
    approve(ctx, author, Some(channel)).await
}
```

## Rolling out

1. Try the new build on a test server with a copy of the store.
2. Look at the log of the first minutes: RDA warns about data it cannot read.
3. Remove an old name or handler only when nothing uses it any more.
   `rda jobs ls --name old` shows waiting jobs.

## Going back

An older build runs on the same store: it leaves newer jobs and flows alone
and keeps settings fields it does not know. If it has far fewer commands,
[the command guard](command-sync.md) keeps the newer ones registered. What it
cannot read is data whose type you changed, so ship such a change alone.

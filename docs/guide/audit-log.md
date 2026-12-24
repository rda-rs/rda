# Find out who did it

Gateway events say what happened, not who did it. `ctx.audit_for(&event)`
finds the audit log entry that explains an event: who banned a user,
kicked a member, deleted a channel or changed a role, and the reason they
gave.

(`tracing::..` writes to the log and needs `cargo add tracing`.)

```rust
# Client::from_env()?
.on(async |ban: GuildBanAdd, ctx: EventCtx| {
    if let Some(entry) = ctx.audit_for(&ban).await? {
        tracing::info!(
            moderator = ?entry.user_id,
            reason = ?entry.reason,
            "user banned"
        );
    }
    Ok(())
})
```

Discord sends each audit log entry as its own event
(`GUILD_AUDIT_LOG_ENTRY_CREATE`), shortly before or after the event it
explains. The client keeps the entries of the last 30 seconds and waits
up to five seconds (`.timeout(..)` to change it) for one that has not
arrived yet. `None` means there is no entry: a member who left on their
own (a `GuildMemberRemove` without a kick), an action Discord does not
log, or a bot without the View Audit Log permission in that guild. To tell
the last one apart, for example before you announce that someone "left", add
`.require_permission()`: the lookup then fails with a missing-permission
error when the cache knows that the bot may not look.

It works with member removals (kicks), bans and unbans, member updates
(nickname, roles, timeouts), and channel and role creation, updates and
deletion. For anything else, build an `AuditQuery` with the guild, the
target ID and the action types, and pass that instead.

An entry's `changes` say what became of each field. `change(key)` finds
one by the name Discord's documentation gives the field, `old_as` and
`new_as` read its values as the type you name, and `roles_added()` and
`roles_removed()` list the roles of a member update:

```rust
# let entry: rda::model::gateway::GuildAuditLogEntryCreate = any();
if let Some(name) = entry.change("name") {
    let (old, new) = (name.old_as::<String>(), name.new_as::<String>());
    tracing::info!(?old, ?new, "renamed");
}
for role in entry.roles_added() {
    tracing::info!(id = %role.id, name = %role.name, "role given");
}
```

The client must receive audit log events: add `Intents::GUILD_MODERATION`
(a ban handler adds it already). Without it, `audit_for` fails with an
error that says so. To read older entries, page through the audit log
with `guild_id.audit_log(&ctx)`.

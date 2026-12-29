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

An entry does not say which event it belongs to, so `audit_for` compares the
two: one kick explains one removal, and for an update the entry must have the
change that the event shows. If two moderators change the same member at the
same moment, each update gets its own entry. The member's old values, with
`CachePolicy::members`, make this more exact.

It works with member removals (kicks), bans and unbans, member updates
(nickname, roles, timeouts), and channel and role creation, updates
(changed channel permissions too) and deletion. For anything else, build an `AuditQuery` with the guild, the
target ID and the action types, and pass that instead.

In an entry, `target()` is what it is about, such as
`AuditLogTarget::User(id)` or `AuditLogTarget::Role(id)`.

Some entries name nobody: Discord says that a moderator moved or disconnected
somebody, not whom. `audit_entry` finds these by the action alone, and
`filter` keeps those that fit:

```rust
# let client: ClientBuilder = any();
use rda::model::audit_log::AuditLogActionType;

client.on(async |voice: VoiceStateUpdate, ctx: EventCtx| {
    let (Some(guild), Some(moved)) = (voice.guild_id, voice.moved()) else {
        return Ok(());
    };
    let entry = ctx
        .audit_entry(guild, &[AuditLogActionType::MemberMove])
        .filter(move |entry| entry.channel_id() == Some(moved.to))
        .await?;
    if let Some(moderator) = entry.and_then(|entry| entry.user_id) {
        tracing::info!(%moderator, "probably moved by");
    }
    Ok(())
})
```

It is a guess: members also move on their own, and when a moderator moves
several members in a short time, Discord counts them in one entry and sends no
new event.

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

Other methods read what an entry says besides the changes, such as
`count()`, `prune_days()`, `rule_trigger_type()` and, for a permission
overwrite, `overwrite_kind()` and `overwrite_id()`.

The client must receive audit log events: add `Intents::GUILD_MODERATION`
(a ban handler adds it already). Without it, `audit_for` fails with an
error that says so. To read older entries, page through the audit log
with `guild_id.audit_log(&ctx)`.

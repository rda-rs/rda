# Auto moderation rules

Auto moderation rules run inside Discord, before a message is posted, so
they work even while the bot is offline. A rule has a trigger and one to
five actions:

```rust
use rda::ext::{AutoModAction, AutoModTrigger};
# let (ctx, guild, mod_log, moderators): (Ctx, GuildId, ChannelId, RoleId) = any();

guild
    .create_automod_rule(
        &ctx,
        "No invite links",
        AutoModTrigger::keywords(["discord.gg/*", "*discord.com/invite*"])
            .allow(["discord.gg/our-server"]),
    )
    .action(AutoModAction::block_with("Invite links are not allowed here."))
    .action(AutoModAction::alert(mod_log))
    .exempt_roles([moderators])
    .enabled(true)
    .await?;
```

Discord creates rules **disabled** unless `.enabled(true)` is set.

| Trigger | What it catches | Settings |
|---|---|---|
| `AutoModTrigger::keywords([..])` | Words and phrases (up to 1000, 60 characters each); `*` at either end matches part of a word | `.regex([..])` (10 patterns of up to 260 characters, Rust regex syntax), `.allow([..])` (100 words) |
| `AutoModTrigger::spam()` | Messages Discord considers spam | none |
| `AutoModTrigger::presets([..])` | Discord's word lists: profanity, sexual content, slurs | `.allow([..])` (1000 words) |
| `AutoModTrigger::mention_spam(limit)` | More than `limit` (up to 50) distinct mentions | `.raid_protection(true)` |
| `AutoModTrigger::member_profile([..])` | Member profiles (names and the like) with those words, checked when a member joins or edits their profile | `.regex([..])`, `.allow([..])` (100 words) |

A guild can have up to six keyword rules and one rule of each other
kind.

| Action | Effect |
|---|---|
| `AutoModAction::block()`, `block_with(text)` | Blocks the message, optionally telling the author why (150 characters) |
| `AutoModAction::alert(channel)` | Posts the flagged content to a channel |
| `AutoModAction::timeout(duration)` | Times the author out, up to 28 days; only on keyword and mention spam rules, and the bot needs Moderate Members |
| `AutoModAction::block_interactions()` | Keeps the member from using text, voice and other interactions; the usual action of a member profile rule |

`edit_automod_rule(rule)` changes the name, the trigger's settings (the
kind of trigger cannot change), the actions, the exempt roles and
channels, or turns the rule on and off. `fetch_automod_rules`,
`fetch_automod_rule` and `delete_automod_rule` complete the set. Every
auto moderation call needs Manage Server.

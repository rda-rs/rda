# Edited prefix commands

You need this page when users correct a [prefix command](prefix-commands.md)
by editing their message.

With edit tracking on, a user who fixes a command message gets the
answer fixed too: the command runs again and edits the bot's earlier
answer instead of posting a second one.

> **The command runs again in full.** `!pay @Sam 50` corrected to
> `!pay @Sam 60` pays both amounts. Put `rerun_on_edit = false` on every
> command that must not do its work twice.

```rust
use std::time::Duration;
use rda::interaction::prefix::{EditTracking, PrefixConfig};

let config = PrefixConfig::new()
    .prefix("!")
    .edit_tracking(EditTracking::new(Duration::from_secs(5 * 60)).track_deletion());
```

```rust
/// Pays coins to a member
#[command(prefix, rerun_on_edit = false)]
async fn pay(ctx: Ctx, to: UserId, coins: u32) -> Result {
    ctx.reply(format!("Paid {coins} coins to {}.", to.mention())).await?;
    Ok(())
}
```

- With `rerun_on_edit = false` an edit still runs the command if it did
  not run before: the name had a typo, a value could not be read, or a
  check refused it. On a group the key covers every subcommand.
- `ctx.is_rerun()` tells a command that it ran for this message before,
  for example to change the entry it made instead of adding another one.
- Only edits within the window (here five minutes after sending) count,
  and only when the text changed; Discord also sends edits for link
  previews and pins, which run nothing.
- Every message starting with a trigger is remembered, so turning
  `!rol 6` into `!roll 6` works. Memory is bounded by the window and by
  `capacity` (1000 by default).
- The re-run's first message replaces the earlier answer completely
  (text, embeds, components, files). A poll cannot be added by an edit,
  so such an answer is posted new, as is one whose predecessor was
  deleted.
- The waits, prompts and Views of the run before end: only a click on the new
  answer counts.
- `track_deletion` deletes the answer when the invocation is deleted
  within the window.
- The re-run passes the same checks, cooldowns and middleware as any
  use; a cooldown can therefore refuse it.

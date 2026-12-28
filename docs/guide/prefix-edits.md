# Edited prefix commands

You need this page when users correct a [prefix command](prefix-commands.md)
by editing their message.

With edit tracking on, a user who fixes a command message gets the
answer fixed too: the command runs and edits the bot's earlier answer
instead of posting a second one.

- A command that did not run yet runs now: its name had a typo, a value
  could not be read, or a check refused it.
- A command that already ran runs again only with the key
  `rerun_on_edit`. Give it to commands that show something. Without it,
  `!pay @Sam 50` corrected to `!pay @Sam 60` pays once, the 50.

```rust
use std::time::Duration;
use rda::interaction::prefix::{EditTracking, PrefixConfig};

let config = PrefixConfig::new()
    .prefix("!")
    .edit_tracking(EditTracking::new(Duration::from_secs(5 * 60)).track_deletion());
```

```rust
/// Adds two numbers
#[command(prefix, rerun_on_edit)]
async fn add(ctx: Ctx, a: i32, b: i32) -> Result {
    ctx.reply(format!("{a} + {b} = {}", a + b)).await?;
    Ok(())
}
```

- On a group the key covers every subcommand; `rerun_on_edit = false`
  takes one out.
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
  within the window, alone or in bulk by a purge.
- The re-run passes the same checks, cooldowns and middleware as any
  use; a cooldown can therefore refuse it.

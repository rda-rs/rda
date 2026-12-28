# Views that survive a restart

A **persistent View** keeps its state in the message instead of in
memory, so its buttons keep working after a restart. It needs the
`gateway` feature (on by default), serde for the state, `#[view(persistent)]`
and a signing key that stays the same across restarts:

(Run `cargo add serde --features derive` first.)

```rust
# let store: Store = any();
#[derive(serde::Serialize, serde::Deserialize)]
struct Tally {
    count: i64,
}

#[view(persistent, name = "tally")]
impl Tally {
    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("Tally: **{}**", self.count));
        ui.button("+1", Self::add);
    }

    #[action]
    async fn add(&mut self, _ctx: ComponentCtx) -> Result {
        self.count += 1;
        Ok(())
    }
}

/// Shows a tally
#[command]
async fn tally(ctx: Ctx) -> Result {
    ctx.reply_persistent_view(Tally { count: 0 }).await?;
    Ok(())
}

Client::from_env()?
    .commands(tally)
    .view::<Tally>()
    // The signing key: VIEW_SECRET, or a file named by VIEW_SECRET_FILE.
    .views_secret_from_env("VIEW_SECRET")
    .store(store) // for states too large for a custom ID
```

`views_secret_from_env("VIEW_SECRET")` reads the key from the variable,
or from the file `VIEW_SECRET_FILE` names (for Docker and Kubernetes
secrets). Use at least 32 random bytes, such as the output of
`openssl rand -base64 48`, and the same value in every process of the
bot. When it is missing, empty, unreadable or too short, `build()` fails
with a message naming the variable, so the bot does not start with
buttons it cannot sign. The same key signs [flows](flows.md).

The block is the same as for an in-memory View; `#[view(persistent)]`
also implements `PersistentView`, whose keys are `name` (the type's name
in custom IDs; default the type name), `version`, `state_in_kv` and
`remove_on_expiry`, and a `fn ttl(&self) -> Duration` in the block sets
the expiry.

Every button's custom ID carries the View's type, the action and the
state, signed with the key and an expiry (30 days by default; override
`ttl`). A click checks the signature, rebuilds the state, runs the action
and updates the message to the new render, which signs new IDs with a
fresh expiry. A state that does not fit Discord's 100-character custom
IDs (or a type with `state_in_kv`) is kept in the store, and the
ID carries only the record's key.

- A click after the expiry gets an ephemeral "This menu expired.", one
  whose ID was altered gets "This button is no longer valid." Both are
  translatable (`rda-view-expired`, `rda-component-invalid`).
- `ctx.reply_persistent_view` makes the View the invoking user's; others
  get "This menu isn't yours.". `ctx.persistent_views()?.render(&view,
  None)` makes one anyone may click. In an event handler, task or job,
  `ctx.persistent_views(guild)?` does the same for a message to `guild`.
- Changing the secret makes every open View and flow invalid at once. To
  replace it without that, [rotate it](#rotate-the-key).
- To update a View's message without a click (from a task, say), use
  `PersistentViews::edit_message`, which edits it by its message ID with
  the bot token; this works long after the 15-minute interaction token
  has expired, but not for ephemeral messages.
- Raise `version` when old states can no longer be read as the type:
  clicks on old messages then get the expired note. A state that does not
  parse gets it too, and the log has a warning with the reason. Adding
  fields with `#[serde(default)]` needs no new version. Renaming or removing an
  action method makes the old buttons that name it answer "This button
  is no longer valid.".
- An expired View keeps its buttons unless its type sets
  `remove_on_expiry` (`REMOVE_ON_EXPIRY = true` by hand) and the bot has a store.
  Each render then schedules the removal of its message's components at
  its expiry; a later click moves it. A failed edit is tried again. A
  message made of components alone keeps them, grayed out.
- On a View anyone may click, people do not wait for each other, also while
  one of them fills in a form. Two clicks at the same moment work on the same
  state, and one change is lost. Set `state_in_kv` for a state that several
  people change: then nothing is lost, and somebody whose state changed
  during a form is asked to try again.
- `ctx.modal::<M>()` works in its actions as in a View in memory;
  `ctx.close_view()` does not: render the closed state without buttons.
- Signing proves a custom ID came from the bot, not that the clicker may
  do what it says: check permissions in the action as a command would.
  Anyone can read a custom ID, so never put secrets in a View's state.

## Rotate the key

Build the signer yourself instead of calling `views_secret_from_env`: it
signs with the new key and still accepts what the old one signed.

```rust
use std::sync::Arc;
use rda::crypto::{CustomIdSigner, SigningKey};
use rda::time::RealClock;

let old = std::env::var("VIEW_SECRET")?;
let new = std::env::var("VIEW_SECRET_NEW")?;
// `views_secret_from_env` names its key 'A'.
let old = SigningKey::new('A', old.trim().as_bytes())?;
let new = SigningKey::new('B', new.trim().as_bytes())?;
let signer = CustomIdSigner::new(new, Arc::new(RealClock::new())).with_previous(old, None)?;
let client = Client::from_env()?.custom_id_signer(signer) /* .. */;
```

Start every process with both keys. After 30 days, or your longest `ttl`,
no open View needs the old key: remove `with_previous`. Keep the `'B'`: the
letter is part of every signed ID, so going back to `views_secret_from_env`
would make the open Views invalid. The next key gets `'C'`.

For a conversation of several steps (a select, then a form, then a
confirmation) use a [flow](flows.md) instead.

See the [`persistent_view`](../../examples/examples/persistent_view.rs)
example.

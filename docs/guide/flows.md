# Flows

Some interactions are conversations: pick a plan, describe the problem
in a form, confirm, and only then open the ticket. With plain components
every step is a separate handler, and the state between them has to go
somewhere. A **flow** writes the whole conversation as one `async fn`
that reads top to bottom, and keeps working when the bot restarts
between two steps.

Flows need the `flows` feature of `rda`, a [store](settings.md#a-store)
and a custom ID signer:

```toml
rda = { version = "0.1", features = ["flows"] }
serde = { version = "1", features = ["derive"] }
```

## A flow

```rust
use rda::flow::Flow;
use rda::prelude::*;

#[derive(rda::Modal, serde::Serialize, serde::Deserialize)]
#[modal(title = "Your ticket")]
struct Detail {
    #[input(label = "What happened?", paragraph)]
    text: String,
}

#[rda::flow(version = 1, idle = mins(10), ttl = hours(24))]
async fn ticket(flow: Flow, State(db): State<Db>) -> Result {
    let plan = flow
        .choose("plan", "Which plan are you on?", &[("Basic", "basic"), ("Pro", "pro")])
        .await?;
    let detail: Detail = flow.modal("detail").await?;
    if !flow.confirm("confirm", format!("Open a {plan} ticket?")).await? {
        return flow.finish("Cancelled.").await;
    }
    let number: u64 = flow
        .once("create", async || db.create_ticket(&plan, &detail.text).await)
        .await?;
    flow.finish(format!("Ticket #{number} opened.")).await
}

/// Opens a support ticket
#[command(defer = off)]
async fn open_ticket(ctx: Ctx) -> Result {
    ctx.start_flow(ticket).await
}
```

Register the flow next to the command, with the store and the signer:

```rust
let secret = std::env::var("SIGNING_SECRET")?;
let signer = CustomIdSigner::new(SigningKey::new('A', secret.as_bytes())?, clock);
let client = Client::builder(token)
    .store(store)
    .custom_id_signer(signer)
    .commands(open_ticket)
    .flows((ticket,))
    .build()?;
```

Keep the signing secret the same across restarts and deploys, or every
open flow stops working. Without the macro, build the same flow with
`FlowBuilder::new("ticket", 1).idle(mins(10)).run(async |flow: Flow| ..)`.

The steps:

| Step | Shows | Returns |
|---|---|---|
| `flow.ask(key, \|ui\| ..)` | a message built with buttons and selects | `Answer { action, values }` |
| `flow.choose(key, text, &[(label, value)])` | one button per choice | the chosen value |
| `flow.confirm(key, text)` | "Yes" and "No" | `bool` |
| `flow.modal::<M>(key)` | the modal `M` | the submitted `M` |
| `flow.once(key, work)` | nothing | the result of `work` |
| `flow.finish(reply)` | the final message | ends the flow |

A prompt replaces the message of the button that was clicked; after a
command, or a modal opened by one, it is sent as a new message. A modal
is sent as the interaction's first answer, which is why flow components
are never deferred automatically. Start a flow that opens with a modal
from a command with `defer = off`.

## How a flow survives a restart

Rust cannot save a suspended `async fn`. A flow does not try to: every
step has a key, and the result of every step is saved in the store. When
an answer arrives, the function runs again **from the start**. Each step
that already has a result returns it at once, without showing anything
or running any work, until the function reaches the first step without
one. That step runs for real, and at the next prompt the function is
dropped again until the answer comes.

So a restart between two steps costs nothing: the next answer reaches
whichever process is running, it loads the record and replays. This has
three rules:

- **Code between steps is deterministic.** It may only use the flow's
  input and the results of earlier steps. Read the time, random numbers
  and anything from a database inside a `once`.
- **Side effects go into `once`.** Its result is saved, and every later
  run gets the saved result instead of running the work again. If the
  process dies after the work and before the result is saved, the work
  runs again on the next answer, so make it idempotent where that
  matters (a unique key in the database, a nonce on a message).
- **Step keys are unique and keep their order.** A run that meets another
  key where the record has a different one ends the flow with an error.
  When you change the steps, raise the `version`: running flows of the
  old version then end with an "expired" note.

Replay is cheap: a flow records at most 32 steps and 64 KiB of results,
and replaying them takes microseconds.

## Who may answer, and when

- Only the user who started a flow may answer it; others get "This menu
  isn't yours.". Add `shared` (`#[rda::flow(shared)]` or
  `FlowBuilder::shared`) to let anyone answer.
- Each prompt waits `idle` (default 10 minutes) for its answer, and the
  whole flow ends after `ttl` (default 24 hours).
- A late answer ends the flow: the prompt's components are removed and
  the user gets "This menu expired.". To end flows on time even when
  nobody clicks, also after a restart, register the `FlowTimeouts` job
  with the bot's [jobs](jobs.md):

  ```rust
  let jobs = Jobs::new(store.clone()).register(FlowTimeouts);
  let client = Client::builder(token).store(store).jobs(jobs) /* .. */;
  ```

- A second click on a prompt that was already answered (a double click,
  or two devices) is acknowledged and ignored: the record is saved with a
  compare-and-set, and only one answer wins.
- Flow components have custom IDs starting with `f:`, signed for the
  application and the server, with an expiry. A forged or altered ID gets
  "This button is no longer valid.". Signing proves the ID came from the
  bot; it does not check permissions, so do that in the flow where it
  matters.

## Input

Start a flow with input when it needs something from the command:

```rust
ctx.start_flow_with(ticket, &TicketInput { topic }).await
```

and read it in the flow with `flow.input::<TicketInput>()?`. The input
is saved with the flow, so it is the same in every run.

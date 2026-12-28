# Views

A View is a message whose buttons drive a state struct. Put `#[view]`
on an impl block of the struct: `render` builds the message, and each
`#[action] async fn` is something a button or select does. Actions get
the click's `ComponentCtx`, return `Result` like any handler, and may
take extractors after the context:

```rust
struct Counter {
    count: i64,
}

#[view]
impl Counter {
    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("Count: **{}**", self.count));
        ui.button("+1", Self::inc).button("-1", Self::dec);
        ui.button_with(CounterAction::Reset, |id| Button::danger("Reset", id));
    }

    #[action]
    async fn inc(&mut self, _ctx: ComponentCtx) -> Result {
        self.count += 1;
        Ok(())
    }

    #[action]
    async fn dec(&mut self, _ctx: ComponentCtx) -> Result {
        ensure!(self.count > 0, "The count cannot go below zero.");
        self.count -= 1;
        Ok(())
    }

    #[action]
    async fn reset(&mut self, ctx: ComponentCtx) -> Result {
        self.count = 0;
        ctx.reply("Reset.").ephemeral().await?;
        Ok(())
    }
}

/// Shows a counter
#[command]
async fn counter(ctx: Ctx) -> Result {
    ctx.reply_view(Counter { count: 0 }).await?;
    Ok(())
}
```

- After an action the message is updated to the new render. If the
  action answered itself (`ctx.reply(..)`), the message is edited to the
  new render by its ID instead.
- `ui.button("+1", Self::inc)` names the action by its method, so
  go-to-definition works. The macro also generates `CounterAction` with
  one variant per action (`Inc`, `Dec`, `Reset`); use it where a value
  is easier, as in `button_with`. Buttons share a row until it holds
  five; `ui.select(action, |id| Select::string(id)..)` gets a row of its
  own, and the action reads the choice with `ctx.values::<T>()`.
- An error from an action goes to your error handlers like a command's
  (`❌ The count cannot go below zero.` by default), and the message
  keeps its old render.
- Clicks on one View run one at a time, so `&mut self` needs no lock.
  `ctx.reply_view` makes the View the invoking user's: others get "This
  menu isn't yours.". `ctx.reply_view(view).anyone().await?` lets
  everyone click, and `.ephemeral()` shows it to them only; a `#[check] fn(&self, ctx: &ComponentCtx) -> Result`
  in the block then decides who may act.
- `#[action(row)]` on `async fn pick(&mut self, ctx: ComponentCtx, row: u8)`
  puts `row` on the button: `ui.button("3", CounterAction::Pick(3))`.
- `ctx.close_view()` in an action ends the View: its buttons are grayed out
  after the action, or gone if the action deletes the message.
- An action may open a form with `ctx.modal::<M>()`. While one is open, other
  people's clicks are answered with a short note; the user who opened it can
  click again, for example after closing it.
- While an action waits for a click or a message, such as the answer to
  `ctx.confirm(..)`, the View takes no other click: they get a short note
  to try again. Set a short `timeout` on such a wait.
- `ui.embed(..)` puts an embed above the buttons.
- A View is kept in memory: it closes after five minutes without clicks
  and with the process, and later clicks get "This menu expired.". So do
  clicks that reach another process, as with several replicas of an HTTP
  bot or on Cloudflare Workers. The time
  starts again when an action ends, but not for a click that `#[check]`
  refused.

## When the time is over

`#[view(timeout = mins(2), disable_on_timeout)]` closes the View after two
minutes without clicks and grays out its buttons and selects. To do
something else, mark a method with `#[on_timeout]`:

```rust
struct Offer;

#[view(timeout = secs(30))]
impl Offer {
    fn render(&self, ui: &mut Ui<Self>) {
        ui.content("Who wants it?").button("Me", Self::take);
    }

    #[action]
    async fn take(&mut self, ctx: ComponentCtx) -> Result {
        ctx.reply(format!("It goes to {}.", ctx.user_id().mention())).await?;
        ctx.close_view() // no more clicks, and `over` does not run
    }

    #[on_timeout]
    async fn over(&mut self, ctx: ViewTimeout) -> Result {
        if let Some(message) = ctx.message() {
            message.edit(Reply::new().content("Too late.").clear_components()).await?;
        }
        Ok(())
    }
}
```

`ctx.message()` is the View's message, and `ctx.disable(self).await?` does
what `disable_on_timeout` does. Neither runs when the bot shuts down.

## Changing it without a click

The handle that `ctx.reply_view(view).await?` returns is for a countdown or a
panel that follows something:

```rust
# struct Counter { count: u32 }
# #[view]
# impl Counter {
#     fn render(&self, ui: &mut Ui<Self>) { ui.content(self.count.to_string()); }
#     #[action]
#     async fn add(&mut self, _ctx: ComponentCtx) -> Result { Ok(()) }
# }
# let ctx: Ctx = any();
let view = ctx.reply_view(Counter { count: 0 }).anyone().await?;
view.update(|counter| counter.count += 10).await?; // shows it as well
view.closed().await;                               // or `view.close().await?`
let count = view.read(|counter| counter.count).await?;
```

## Without the macro

Implement `View` yourself: `type Action` (an enum
with `#[derive(ViewAction)]`, whose variants may carry data, or `String`),
`render` and an
`async fn on_action(&mut self, ctx: ComponentCtx, action: Self::Action)
-> Result` that matches on the action. `timeout` and `on_timeout` are
optional functions of the trait.

# Confirmations and pages

Two patterns need no component handler at all. `ctx.confirm(..)` asks
the invoking user a yes/no question with two buttons and waits for the
answer; a question nobody answers in time counts as "no":

```rust
/// Deletes the last 50 messages
#[command]
async fn purge(ctx: Ctx) -> Result {
    if !ctx.confirm("Delete the last 50 messages?").yes("Delete").danger().await? {
        return Ok(());
    }
    // ... delete them ...
    Ok(())
}
```

`ctx.paginate(pages)` shows a list one page at a time, with first,
previous, next and last buttons and a "Page 1 of 3" indicator:

```rust
# let ctx: Ctx = any();
let pages = vec![
    Embed::new().title("Rule 1").description("Be kind."),
    Embed::new().title("Rule 2").description("No spam."),
];
ctx.paginate(pages).await?;
```

Options go on the builders: `confirm(..).no(..).timeout(..).ephemeral(..)`,
and `Paginator::new(pages)` with `timeout` (time without clicks),
`only_invoker`, `start_at` and `ephemeral`. Both also take
`ephemeral_if(..)`, the name it has on a reply. `Paginator::lazy(count, f)`
makes each page only when it is shown. Both answer every click, turn
away other users' clicks with "This menu isn't yours.", and disable or
remove their buttons when they end, also when a time limit stops the
command while it waits. After a crash the buttons stay, and a click on them
says "This menu expired." They work in prefix commands too; only
`confirm(..).in_place()` needs a click to answer. See the
[`prompts`](../../examples/examples/prompts.rs) example.

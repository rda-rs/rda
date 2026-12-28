# Confirmations and pages

Two patterns need no component handler at all. `ctx.confirm(..)` asks
the invoking user a yes/no question with two buttons and waits for the
answer; a question nobody answers in time counts as "no":

```rust
/// Deletes the last 50 messages
#[command(guild_only, permissions = MANAGE_MESSAGES)]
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

A long list does not have to be read at once. `Paginator::lazy` makes each page
when it is shown, and `jump()` lets the user type a page number:

```rust
use rda::interaction::prompt::Paginator;

/// The members with the most points, ten from `skip` on
async fn ranks(skip: usize) -> Result<Vec<String>> {
    // SELECT .. ORDER BY points DESC LIMIT 10 OFFSET skip
    Ok(vec![format!("Rank {}", skip + 1)])
}

# async fn run(ctx: Ctx, members: usize) -> Result {
let pages = Paginator::lazy(members.div_ceil(10), |page| async move {
    Ok(Embed::new().description(ranks(page * 10).await?.join("\n")))
});
ctx.paginate(pages.jump()).await?;
# Ok(()) }
```

`confirm(..).user(other)` asks somebody else in the channel, such as the
opponent of a game; with `.in_dm()` the question goes to their direct
messages.

Options go on the builders: `confirm(..).no(..).timeout(..).ephemeral()`,
and `Paginator::new(pages)` with `timeout` (time without clicks),
`for_everyone`, `start_at` and `ephemeral`. Both also take
`ephemeral_if(condition)`. `Paginator::lazy(count, f)`
makes each page only when it is shown. Both answer every click, turn
away other users' clicks with "This menu isn't yours.", and disable or
remove their buttons when they end, also when a time limit stops the
command while it waits. After a crash the buttons stay, and a click on them
says "This menu expired." They work in prefix commands too; only
`confirm(..).in_place()` needs a click to answer. See the
[`prompts`](../../examples/examples/prompts.rs) example.

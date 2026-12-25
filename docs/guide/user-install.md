# Commands users take with them

A user can add your app to their own account instead of a server. Its commands
then work for that user everywhere: in every server, in direct messages and in
group chats.

```rust
/// Shows the time in a city
#[command(install = [guild, user], contexts = [guild, bot_dm, private_channel])]
async fn time(ctx: Ctx, city: String) -> Result {
    ctx.reply(format!("It is noon in {city}.")).await?;
    Ok(())
}
```

- `install` says who can have the command: servers, users, or both.
- `contexts` says where it can be used. `private_channel` means direct messages
  between users, and groups.

In the Developer Portal, on the **Installation** page, **User Install** must be
on. New apps have it on.

## What is different

The bot is **not a member** of a server where a user brought it. So:

- Answer with `ctx.reply(..)`. Sending to the channel, reading its messages or
  changing members and roles fails.
- At most five followups per use.
- When the server does not allow external apps, only the user sees the answers.

## Try it

Commands of a test server ignore both keys. Start the bot once without
`RDA_DEV_GUILD`, which registers them everywhere, and add the app to your
account with the link of the Installation page.

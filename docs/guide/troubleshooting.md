# Troubleshooting

Where to look when a bot does not do what you expect, and what the
compiler errors around handlers mean.

## Start with the error code

Every error RDA reports has a stable code and a page that explains it,
listed in the [error index](errors/README.md). You find the code in three
places:

- **The log.** A handler that fails logs a line with `error_code` and a
  `docs` link to the page, for example
  `error_code=missing-access docs=https://rda.rs/v/0.1/e/missing-access`.
  A shard that stops for good logs the same two fields.
- **`run`'s error.** When the bot cannot start (an invalid token, a
  privileged intent that is not enabled, a [wrong setup](errors/setup.md)),
  the message comes with the link.
- **In code.** `error.code()` and `error.docs_url()` on any `rda::Error`, for
  example in your bot's one [error handler](command-errors.md):

(`tracing::..` writes to the log and needs `cargo add tracing`.)

```rust
use rda::interaction::router::ErrorCtx;

Client::from_env()?
    .on_error(async |ctx: ErrorCtx| {
        let error = ctx.error();
        if error.code() == "missing-access" {
            tracing::warn!(docs = %error.docs_url(), "the bot cannot see a channel");
        }
        ctx.reply_default().await;
        Ok(())
    })
```

The link always points at the pages of the release line you use, so it
describes the code that runs.

## A user reports "Something went wrong"

That is an [internal error](errors/internal.md). The message the user saw
has a short reference; search the logs for it. The line names the handler
and holds the whole error chain.

## "The application did not respond"

Discord shows this when a bot did not answer an interaction within 3
seconds: see [interaction expired](errors/interaction-expired.md). The log
warns once per handler with how long the answer took. Defer first in
handlers that do slow work, and never block the async runtime.

## "This isn't available right now."

The bot has no handler for the command, button or form. The log says which
one and where it belongs: `.commands(..)`, `.components(..)` or
`.modals(..)`. After you change the custom ID of a button, the messages
sent before still have the old one.

## The bot does not see messages or members

Usually an intent: message content and member events need privileged
intents, enabled in the Developer Portal. See [Intents](intents.md)
and [privileged intent not enabled](errors/disallowed-intents.md).

## Compiler errors around handlers

Some compiler errors around handlers come from rustc itself, so RDA cannot
reword them. These are the common ones.

### "type annotations needed"

The type of an event handler's **first parameter selects the event**, so
it must be written out:

```rust
# let client = Client::from_env()?;
// Does not compile: which event is `message`?
// client.on(async |message| Ok(()));

// Compiles: the type says it is a MessageCreate handler.
client.on(async |message: MessageCreate| Ok(()));
```

### A variable from outside the closure

A handler can run many times, at the same time, long after the code that
registered it returned, so it cannot borrow a local variable. Errors such
as "borrowed value does not live long enough", "closure may outlive the
current function" or "cannot move out of a captured variable" mean the
closure uses one.

Share values through **state** instead: give the client the value once
with `.state(value)` and take it as a `State<T>` parameter:

```rust
struct Greeting(String);

Client::from_env()?
    .state(Greeting("Welcome!".into()))
    .on(async |member: GuildMemberAdd, State(greeting): State<Greeting>| {
        tracing::info!("{} {}", greeting.0, member.user.username);
        Ok(())
    });
```

If you really need to capture, clone the value first and move the clone
into the async block:

```rust
# let client = Client::from_env()?;
# let db = std::sync::Arc::new(String::new());
client.on(move |message: MessageCreate| {
    let db = db.clone();
    async move {
        let _ = (&db, &message);
        Ok(())
    }
});
```

### A variable is called like a handler

> error[E0308]: mismatched types: expected `Option<Id>`, found `channel`
>
> `channel` is interpreted as a unit struct, not a new binding

`#[command]`, `#[component]` and `#[modal]` make a unit struct of the
function's name. In the same module, `let channel = ..` or a parameter
`channel` then compares with that struct instead of making a variable, and
the error stands there, not at the handler. Give the handler another name; a
verb such as `choose_channel` rarely clashes.

### "future cannot be sent between threads safely"

A value that is not `Send` (an `Rc`, a `RefCell` borrow, a
`std::sync::MutexGuard`) is held across an `.await`. Drop it before the
`.await`, or use `tokio::sync::Mutex`, whose guard may be held across one.

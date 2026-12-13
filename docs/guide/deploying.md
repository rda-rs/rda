# Deploying

This chapter covers running a bot outside your editor: configuration,
how commands reach Discord, stopping cleanly, and what this version of RDA
does not do yet.

## Configuration

Keep secrets and per-environment settings out of the code and read them
from the environment.

| Variable | Read by | Meaning |
|---|---|---|
| `RDA_TOKEN` | `Token::from_env` | The bot token. |
| `RDA_TOKEN_FILE` | `Token::from_env` | A file holding the token, for container and orchestrator secrets (Docker, Kubernetes, systemd credentials). Surrounding whitespace is trimmed. |
| `DISCORD_TOKEN` | `Token::from_env` | Fallback name for the token. |
| `RDA_DEV_GUILD` | your code (the examples) | A test server to sync commands to in debug builds. |

`Token::from_env` checks them in that order and uses the first one set.
Its errors name the variable, never the value.

Build for production in release mode:

```sh
cargo build --release
```

The default TLS backend compiles a small C library at build time. TLS
certificates are checked with the operating system's verifier, so a
minimal container image needs the system CA certificates installed.

## Command sync

Every time the bot starts, the client compares your registered commands
with what Discord has and changes only what differs: one request to read
them, and one to overwrite them if anything changed. Unchanged commands
cost nothing, and commands that stay keep their IDs.

- **Debug builds with `dev_guild(..)`** sync to that one server, where
  changes show at once. Use a private test server.
- **Release builds** (and debug builds without `dev_guild`) sync
  globally, to every server and DM where the bot is available.

Two guards protect a running bot from a bad deploy:

- An empty command list is never synced over registered commands, so a
  build that forgot `.commands(..)` cannot wipe them.
- A sync that would remove more than 20% of the registered commands (and
  more than three) is refused, and the bot does not start. In this
  version the client has no switch to allow such a removal; remove
  commands in smaller steps.

Commands synced to the test server while developing stay there. Once the
same commands are also registered globally, that server shows both
copies. Use a separate test server for development, or remove the guild
commands through Discord's API when you no longer need them.

Run only **one process per bot token**. Two processes with the same token
can both receive the same interactions and events, and both try to
answer them.

## Graceful shutdown

`run()` runs until Ctrl-C. On shutdown the client stops taking new work,
closes its gateway connections and gives running handlers up to ten
seconds to finish before it returns.

Ctrl-C is `SIGINT` on Linux and macOS. Service managers and container
runtimes (systemd, Docker, Kubernetes) stop a process with `SIGTERM`
instead, which `run()` does not listen for. Pass your own signal to
`run_until` so the bot also shuts down cleanly there:

```rust
use rda::prelude::*;

/// Completes on Ctrl-C, or on SIGTERM where it exists.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = signal(SignalKind::terminate()).expect("a SIGTERM handler");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = Client::builder(Token::from_env()?)
        .commands(hello)
        .build()?;
    client
        .run_until(shutdown_signal())
        .await
        .map_err(|error| error.to_string())?;
    Ok(())
}
```

This needs Tokio's `signal` feature in your `Cargo.toml`
(`features = ["macros", "rt-multi-thread", "signal"]`). From other code,
`client.shutdown()` stops a running client the same way (share the client
with an `Arc`).

`build()` checks the whole setup before connecting (command definitions
Discord would reject, duplicate names, component templates that overlap)
and lists every problem at once, so you can call it in a test.

## Errors at start-up

`run` returns an error, instead of retrying forever, when:

- the token is rejected (reset it in the Developer Portal),
- a privileged intent the bot asks for is not enabled in the Developer
  Portal (the message names it),
- command sync fails, for example because of the removal guard above,
- a gateway connection stops for good, for example after the token was
  reset while the bot was running.

Temporary problems (network errors, Discord restarting a gateway
connection, rate limits) are handled inside the client: it reconnects and
resumes the session, and it waits out rate limits before sending.

## Not supported in v0.1

This first version is a reliable **single-process** core. Plan around
these limits:

- **No resume across restarts.** While the process runs, a dropped
  gateway connection is resumed without losing events. A restart (a
  deploy, a crash) starts a new session: events sent while the bot was
  down are not replayed, and the bot receives every server again as on a
  first start.
- **State is in memory.** `State<T>` values, the cache, cooldowns and
  inline waits (`ctx.modal()`, `wait_for`, `collect`) are lost on a
  restart. Routed components and `#[modal]` handlers keep working because
  their data is in the custom ID; keep anything else that must last in
  your own database.
- **One process.** All shards run in one process; splitting shards across
  processes or machines is not supported yet.
- **Gateway only.** Interactions arrive over the gateway connection; an
  HTTP interactions endpoint (receiving interactions as webhooks) is not
  available yet.
- **No voice**, no scheduled or durable background jobs, and no
  storage backends besides memory.

These are planned for later versions; the API is designed so they can be
added without breaking your code.

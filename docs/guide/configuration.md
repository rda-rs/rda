# Configuration and secrets

Where a bot reads its token and settings from, and how to add your own.

Keep secrets and per-environment settings out of the code. `Config::load`
reads them from three layers, each overriding the one before:

1. `rda.toml` in the current directory (with the `config-file` feature),
2. environment variables,
3. command-line arguments.

```rust
# /// Replies with Pong!
# #[command]
# async fn ping(ctx: Ctx) -> Result { Ok(()) }
use rda::config::Config;
use rda::prelude::*;

#[rda::main]
async fn main() -> rda::Result {
    let config = Config::load()?;
    Client::builder(config.token()?)
        .config(config)
        .commands(ping)
        .run()
        .await
}
```

| Setting | `rda.toml` | Environment | Argument |
|---|---|---|---|
| Bot token | `token_file` | `RDA_TOKEN`, `RDA_TOKEN_FILE`, `DISCORD_TOKEN` | `--token-file` |
| Test server for command sync in debug builds | `dev_guild` | `RDA_DEV_GUILD` | `--dev-guild` |
| Shards (`0..4/4`) | `shards` | `RDA_SHARDS` | `--shards` |
| Log filter | `log_filter` | `RUST_LOG` | `--log-filter` |
| Log format (`text`, `pretty`, `json`) | `log_format` | `RDA_LOG_FORMAT` | `--log-format` |
| Another configuration file | | `RDA_CONFIG` | `--config` |

Arguments take the form `--dev-guild 123` or `--dev-guild=123`; other
arguments belong to your program and are left alone. `Token::from_env`
still works on its own and reads the same three variables in the same
order; its errors name the variable, never the value.

Configuration that is wrong or ambiguous stops the bot before it
connects, with a message that says where the problem is:

```text
rda.toml:3:13: `dev_guild`: expected a guild ID (a positive number), found "general"
environment variable RDA_DEV_GIULD: unknown RDA setting; did you mean RDA_DEV_GUILD? ...
```

That covers any `RDA_*` variable RDA does not know, an unknown top-level
key in `rda.toml`, and an invalid value or log format.

## Secrets

The token is never read from a plain key in `rda.toml` or from the
command line, where it is easily leaked. Put it in `RDA_TOKEN`, or better,
in a file named by `RDA_TOKEN_FILE` or `token_file`: a Docker or
Kubernetes secret, or a systemd credential. Surrounding whitespace is
trimmed. An environment variable can be read by anyone who can inspect
the process; a file can be locked down.

Your own secrets follow the same rule. In a section of `rda.toml`, a key
ending in `_file` is replaced by the key without the suffix, holding the
trimmed contents of that file (relative paths are relative to
`rda.toml`):

```toml
dev_guild = 81384788765712384

[database]
url_file = "/run/secrets/database-url"

[music]
volume = 80
```

## Your own settings

Tables in `rda.toml` are your bot's sections. Read one into any
`serde::Deserialize` type; a missing section reads as an empty table, so
fields with `#[serde(default)]` get their defaults. A value of the wrong
type is reported with its line and column.

(Run `cargo add serde --features derive` first.)

```rust
# let config: rda::config::Config = any();
#[derive(serde::Deserialize)]
struct Database {
    url: rda::model::secret::Secret<String>,
}

let database: Database = config.section("database")?;
```

Sections come only from the file; environment variables and arguments
set RDA's own settings.

## Behind a network proxy

In a network that reaches the internet only through an HTTP proxy, set the
usual variables; REST requests and the gateway connections go through it:

```sh
HTTPS_PROXY=http://user:password@proxy.example:3128
NO_PROXY=internal.example,10.0.0.0/8
```

`ALL_PROXY` works too, and `ClientBuilder::network_proxy` sets the proxy in
code. The proxy sees that the bot talks to Discord, but not the token or the
messages. Services in your own network with an `http://` address, such as a
[REST proxy](rest-proxy.md), are reached directly. Voice needs UDP, which such
a proxy does not carry. SOCKS proxies are not supported: the bot says so
instead of connecting without the proxy.

## Reloading

On `SIGHUP` (Linux and macOS) or `client.reload()`, a client given a
configuration reads the file and the environment again, then runs the
`Reload` handlers, which already see the new values:

(`tracing::..` writes to the log and needs `cargo add tracing`.)

```rust
use rda::config::ConfigWatch;

# #[derive(serde::Deserialize)]
# struct Music { volume: u8 }
# Client::from_env()?
.on(async |_: Reload, State(config): State<ConfigWatch>| {
    let music: Music = config.section("music")?;
    tracing::info!(volume = music.volume, "music settings reloaded");
    Ok(())
})
```

`ConfigWatch::watch_section::<T>("music")` follows one section and wakes
only when it changed. A file that no longer parses is logged and the
previous configuration stays in use. The token, the shards, the dev guild
and the log settings do not change while the bot runs: a reload that
changes them logs a warning, and they apply at the next start.

Build for production in release mode:

```sh
cargo build --release
```

The default TLS backend compiles a small C library at build time. TLS
certificates are checked with the operating system's verifier, so a
minimal container image needs the system CA certificates installed.

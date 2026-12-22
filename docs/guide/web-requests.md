# Call a web API

A weather command, a random fact, a picture from a link: all of them open an
address on the internet. RDA has a small client for it, the `Fetcher`, which
opens only the hosts you allow.

## A command that asks a website

You need `serde` to read the answer:

```sh
cargo add serde --features derive
cargo add serde_json
```

```rust
use rda::error::ResultExt;
use rda::http::fetch::{FetchPolicy, Fetcher};
use rda::prelude::*;

#[derive(serde::Deserialize)]
struct Fact {
    text: String,
}

/// Tells a random fact
#[command]
async fn fact(ctx: Ctx, State(web): State<Fetcher>) -> Result {
    ctx.defer().await?; // the website may be slow
    let answer = web
        .get("https://facts.example.com/random.json")
        .await
        .user_context("The fact service does not answer. Try again later.")?;
    let found: Fact = serde_json::from_slice(&answer)?;
    ctx.reply(found.text).await?;
    Ok(())
}

#[tokio::main]
async fn main() -> Result {
    let web = Fetcher::new(FetchPolicy::hosts(["facts.example.com"]))?;
    Client::from_env()?.state(web).commands(fact).run().await?;
    Ok(())
}
```

- **Defer first.** Discord waits three seconds for an answer; `ctx.defer()`
  gives you 15 minutes.
- **Make one `Fetcher`** at start-up and share it as [state](commands.md).
- `user_context` shows the user a sentence and keeps the real error for your
  log.
- A request ends after 10 seconds and 10 MiB. Change that with
  `FetchPolicy::timeout` and `max_bytes`.

`Fetcher` only reads. To send data, or a key in a header, use the
[`reqwest`](https://docs.rs/reqwest) crate the same way: one
`reqwest::Client` in the state, a timeout, and a defer.

## Links from users

A link a user types can point into the network your bot runs in, such as
`http://localhost:8080`. **Never open such a link with a plain HTTP client.**
A `Fetcher` opens only `https` links to public servers, whatever its policy
allows:

```rust
# let (ctx, link): (Ctx, String) = any();
use rda::http::fetch::{FetchPolicy, Fetcher};

let web = Fetcher::new(FetchPolicy::any_public_host().max_bytes(5 * 1024 * 1024))?;
let picture = web.get(&link).await?;
ctx.reply(Reply::new().file(Upload::bytes("picture.png", picture))).await?;
```

`FetchPolicy::discord_cdn()` allows only files uploaded to Discord. A file
from a command option needs no fetcher: see
[Files](embeds-and-files.md#files).

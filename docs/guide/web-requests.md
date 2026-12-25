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

#[rda::main]
async fn main() -> Result {
    rda::telemetry::init()?;
    let web = Fetcher::new(FetchPolicy::hosts(["facts.example.com"]))?;
    Client::from_env()?.state(web).commands(fact).run().await
}
```

- **Defer first.** Discord waits three seconds for an answer; `ctx.defer()`
  gives you 15 minutes.
- **Make one `Fetcher`** at start-up and share it as [state](commands.md).
- `user_context` shows the user a sentence and keeps the real error for your
  log.
- A request ends after 10 seconds and 10 MiB. Change that with
  `FetchPolicy::timeout` and `max_bytes`.

`Fetcher` only reads. To send data, use the
[`reqwest`](https://docs.rs/reqwest) crate the same way: one
`reqwest::Client` in the state, a timeout, and a defer.

## Keys, and files that rarely change

`request` sets headers, and its answer has a status and headers too. A bot
that looks at a news feed every ten minutes should ask "anything new?" instead
of loading it all again:

```rust
# async fn news(web: rda::http::fetch::Fetcher, mut tag: Option<String>) -> Result {
let answer = web
    .request("https://news.example.com/feed.json")
    .header("Authorization", "Bearer my-key") // only if the service wants one
    .if_none_match(tag.as_deref())
    .send()
    .await?;
match answer.status() {
    200 => {
        tag = answer.etag().map(str::to_owned); // keep it for next time
        println!("{} bytes of news", answer.body().len());
    }
    304 => {} // nothing new
    _ => println!("ask again in {:?}", answer.retry_after()),
}
# let _ = tag;
# Ok(()) }
```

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

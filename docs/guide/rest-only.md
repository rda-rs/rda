# Use the REST API without a bot

Scripts, CI jobs and web backends often only need to call Discord's REST
API, without connecting to the gateway. `Http::new` makes a REST client
from the token alone; it has the same rate limiter, retries and errors as
the client a bot uses:

(Run `cargo add tokio --features macros,rt-multi-thread` first; reading JSON as
below also needs `cargo add serde_json`.)

```rust
use rda::http::api::CreateMessageRequest;
use rda::prelude::*;

#[tokio::main]
async fn main() -> Result {
    let http = Http::new(Token::from_env()?);
    let channel = ChannelId::new(80351110224678912).unwrap();
    http.api()
        .create_message(channel, CreateMessageRequest::new().content("Deploy finished"))
        .await?;
    Ok(())
}
```

`Http::new` must run inside a tokio runtime. To change a setting first
(a REST proxy, a dry run, metrics), start with `Http::builder(token)` and
finish with `.build_default()?`.

A request body is a struct from `rda::http::api`: `new` takes what Discord
requires and the setters take the rest. A value Discord fixes, mostly the
`type`, is already filled in:

```rust
use rda::http::api::{BlockMessageAction, CreateKeywordRuleRequest, KeywordTriggerMetadata};
use rda::model::automod::AutomodEventType;
# let (http, guild): (Http, GuildId) = any();

let rule = CreateKeywordRuleRequest::new(
    AutomodEventType::MessageSend,
    "No spoilers",
    [BlockMessageAction::new()],
    KeywordTriggerMetadata::new().keyword_filter(["spoiler"]),
)
.enabled(true);
http.api().create_auto_moderation_rule(guild, rule.into()).await?;
```

When Discord adds an endpoint that RDA has no method for yet, call it
with `http.raw(method, path)`. A path RDA knows uses that endpoint's rate
limit; any other path is limited by its channel, guild or webhook, like
Discord does:

```rust
use rda::http::route::Method;
# let http: Http = any();

let response = http
    .raw(Method::Get, "/channels/80351110224678912/new-feature")
    .query("limit", 5)
    .await?;
let value: serde_json::Value = response.json()?;
```

The request takes `.json(..)`, `.query(..)`, `.header(..)` and
`.reason(..)` like any other, and goes through the same rate limiter and
retries.

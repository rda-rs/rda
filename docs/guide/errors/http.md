# REST request failed

Code: `http` · `ErrorKind::Http` · the user sees the generic message

## What happens

A request to Discord's REST API failed for a reason without a code of its
own: another Discord error code, a server error after the retries, a
timeout or a network failure. Errors with a clearer meaning have their own
codes: [missing permissions](missing-permissions.md),
[missing access](missing-access.md),
[interaction expired](interaction-expired.md) and
[rate limited](rate-limited.md).

## What to do

- Read the log line: it holds the status, Discord's JSON error code and
  message, and the route. `rda::http::error::codes` has a constant for each
  code that Discord documents, with what it means.
- A `400` usually means a value broke a Discord rule RDA could not check
  before sending. The log line names the fields, with a reason for each:
  `embeds[0].title[BASE_TYPE_MAX_LENGTH]: Must be 256 or fewer in length.`
  When Discord refuses the bot's commands, it names the command too.
- `5xx` and timeouts are on Discord's side. Reads are retried for you; if
  they keep failing, look at Discord's status page.
- In code, get the details from the error:

(`tracing::..` writes to the log and needs `cargo add tracing`.)

```rust
# let error = rda::Error::internal("x");
if let Some(http) = error.http_error() {
    tracing::warn!(code = ?http.code(), "Discord refused the request");
    if let rda::http::error::HttpError::Status { error: Some(refused), .. } = http {
        for field in refused.fields() {
            tracing::warn!("{}: {}", field.path(), field.message());
        }
    }
}
```

## Seen as

The handler's log line: `error_code=http` and a `docs` link to this page.

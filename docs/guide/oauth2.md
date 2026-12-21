# OAuth2 and linked roles

A bot acts with its own token. OAuth2 lets your application act on behalf
of a *user*, within the permissions (scopes) the user grants: read who
they are, list their servers, or store values for linked roles. This
chapter walks through the authorization code grant, using the user's
token, and linked roles. Everything here lives in `rda_http::oauth`.

You need the application's **client ID** and **client secret** (the OAuth2
page of the Developer Portal) and at least one **redirect URI** registered
there: the address Discord sends the user back to.

## The flow at a glance

1. Your server makes a random `state` (and, for PKCE, a code verifier),
   stores them with the user's session, and redirects the user to an
   authorization URL.
2. The user approves the scopes on Discord's page. Discord redirects them
   to your redirect URI with a `code`, the `state` and an `iss`.
3. Your server checks the `state` and the issuer, then exchanges the code
   for an access token and a refresh token.
4. With the access token, your server calls the API as the user.
5. Before the access token expires, it gets a new one with the refresh
   token.

## The client

`OAuth` is the application's side of the token endpoints. A bot shares its
`Http` client; a web server without a bot builds its own:

```rust
use rda_http::oauth::{ClientSecret, OAuth};

# let (http, application_id): (Http, rda::model::id::ApplicationId) = any();
# let (runtime, clock): (rda_rt::tokio::TokioRuntime, std::sync::Arc<dyn rda_base::time::Clock>) = any();
// Sharing the bot's connection pool and rate limiter:
let oauth = OAuth::new(&http, application_id)
    .client_secret(ClientSecret::new(std::env::var("DISCORD_CLIENT_SECRET")?))
    .redirect_uri("https://example.com/callback");

// Or standalone, with no bot token at all:
let (oauth, _task) = OAuth::builder(application_id)
    .client_secret(ClientSecret::new(std::env::var("DISCORD_CLIENT_SECRET")?))
    .redirect_uri("https://example.com/callback")
    .build(&runtime, clock)?;
```

Keep the client secret out of your source code. Token requests are
authenticated with it (HTTP Basic authentication) and never carry the bot
token.

An application that cannot keep a secret (a desktop app, a CLI) is a
*public client*: leave out `client_secret`. It then must use PKCE, and RDA
refuses a code exchange without a verifier before sending it.

## Step 1: the authorization URL

```rust
use rda_http::oauth::{CodeVerifier, state_from_random_bytes};
use rda_model::application::OAuth2Scope;
# let oauth: rda_http::oauth::OAuth = any();
# let (random_16_bytes, random_32_bytes): ([u8; 16], [u8; 32]) = any();

// Fill these from a cryptographically secure source, such as the
// operating system's random number generator (`getrandom`).
let state = state_from_random_bytes(random_16_bytes);
let verifier = CodeVerifier::from_random_bytes(random_32_bytes);

let url = oauth
    .authorization_url()
    .scopes([OAuth2Scope::Identify, OAuth2Scope::Guilds])
    .state(state.clone())
    .pkce(&verifier)
    .build()?;

// Store `state` and `verifier.expose_secret()` with the user's session,
// then redirect the user to `url`.
```

RDA has no random number generator of its own, so the bytes come from
you. Do not use a fast, predictable generator for them.

`build` checks the parameters before anyone opens the link, for example a
user scope without a response type, or `role_connections.write` with the
implicit grant, and says how to fix the problem.

## Step 2 and 3: the redirect and the code exchange

In the handler of your redirect URI, read the query string, check it, and
exchange the code:

```rust
use rda_http::oauth::{CodeVerifier, Redirect};
# let oauth: rda_http::oauth::OAuth = any();
# let (query_string, stored_state, stored_verifier): (&str, String, String) = any();

let code = Redirect::from_query(query_string).verify(&stored_state)?;
let verifier = CodeVerifier::new(stored_verifier)?;
let grant = oauth.exchange(&code).code_verifier(&verifier).await?;
```

`verify` fails with a `RedirectError` when:

- the `state` is missing, empty or not the stored one (a forged or old
  request); an empty stored `state` never matches,
- the `iss` is missing or not `https://discord.com` (the response came
  from another authorization server). Discord sends `iss` with every
  redirect; if a proxy in front of your handler strips it and Discord is
  the only provider behind that redirect URI, call
  `Redirect::allow_missing_issuer()` before `verify`,
- Discord reports an error, such as `access_denied` when the user pressed
  Cancel,
- there is no code.

Codes are single-use and expire quickly, so the exchange is never retried
after a network error. Delete the stored `state` once it was used.

The returned `TokenGrant` holds the access token, the refresh token, the
granted scopes (they can be fewer than you asked for) and the expiry,
counted from the client's clock. For a `bot` authorization it also has the
server the bot was added to; for `webhook.incoming`, the new webhook.

## Step 4: acting as the user

`OAuthHttp` sends requests with the user's access token. It shares an
existing `Http` client (the bot's, or `oauth.http()` for a standalone
client) without ever sending its bot token:

```rust
use rda_http::oauth::OAuthHttp;
# let (http, grant): (Http, rda_http::oauth::TokenGrant) = any();

let user = OAuthHttp::from_grant(&http, &grant);
let me = user.get_my_user().await?;
let guilds = user.list_my_guilds().with_counts().await?;
```

| Method | Scope |
|---|---|
| `get_my_user` | `identify` (`email` adds the email address) |
| `list_my_guilds` | `guilds` |
| `list_my_connections` | `connections` |
| `get_my_oauth2_authorization` | none: tells the scopes and expiry of any token |
| `get_application_user_role_connection` | `role_connections.write` |
| `update_application_user_role_connection` | `role_connections.write` |
| `delete_application_user_role_connection` | `role_connections.write` |

What the client does for you:

- A request that needs a scope the token was not granted fails with
  `HttpError::MissingScope` and is not sent. (A client made with
  `with_http` from a bare access token does not know its scopes; add them
  with `with_scopes`.)
- Each user is rate limited on their own, and requests made with user
  tokens do not count against the bot's global limit.
- When Discord rejects the token (expired or revoked), the request fails
  with `HttpError::Reauthorize`, and so does every later request of that
  client, without being sent. The bot's own token is not affected.

## Step 5: keeping tokens fresh

Access tokens expire (`expires_in` in Discord's examples is a week).
Store the tokens, the scopes and
`grant.expires_at()`, restore them with `TokenGrant::new`, and refresh
shortly before the expiry:

```rust
use rda_base::time::secs;
use rda_http::oauth::TokenError;
# let (http, oauth): (Http, rda_http::oauth::OAuth) = any();
# let mut grant: rda_http::oauth::TokenGrant = any();

if grant.expires_within(http.clock().wall(), secs(60)) {
    match oauth.refresh(grant.refresh_token().unwrap()).await {
        Ok(fresh) => grant = fresh, // store the new refresh token too
        Err(error) if TokenError::from_http_error(&error)
            .is_some_and(|e| e.is_invalid_grant()) =>
        {
            // The user revoked access: forget the tokens, ask again.
        }
        Err(error) => return Err(error.into()), // transient: retry later
    }
}
```

Discord may hand out a new refresh token with each refresh, and the old
one may stop working. Never refresh the same token twice at the same time.

When a user disconnects your application on your side, revoke the token
with `oauth.revoke_refresh_token(..)` (or `revoke_access_token`); Discord
revokes the whole authorization.

For the application owner's own token (scripts, tests, updating command
permissions), `oauth.client_credentials([OAuth2Scope::Identify])` gets one
without a browser. It needs the client secret and has no refresh token.

## Linked roles

A server can require a value from your application for a role: "level 10
or higher", "verified account". Setting this up has three parts.

**1. Register the metadata records** once, with the bot token. An
application has at most five; each has a type that says how servers
compare the value:

```rust
use rda_http::oauth::RoleConnectionMetadata;
use rda_model::application::MetadataItemType;
# let (http, application_id): (Http, rda::model::id::ApplicationId) = any();

http.api().update_application_role_connections_metadata(
    application_id,
    [
        RoleConnectionMetadata::new(
            MetadataItemType::IntegerGreaterThanEqual,
            "level",
            "Level",
            "Reached at least this level",
        )
        .name_localization("de", "Stufe"),
        RoleConnectionMetadata::new(
            MetadataItemType::BooleanEqual,
            "verified",
            "Verified",
            "Has a verified account",
        ),
    ],
)
.await?;
```

The call replaces all records. RDA checks Discord's limits first (at most
five records, keys of `a-z`, `0-9` and `_`, name and description lengths)
and sends nothing if one is broken.

**2. Set the verification URL** (`role_connections_verification_url`) in
the Developer Portal to a page of your server that starts the authorization flow above with the
`role_connections.write` scope (and `identify`, to know who the user is).

**3. Store each user's values** after the code exchange, and again
whenever they change:

```rust
use rda_http::oauth::RoleConnection;
# use rda_http::oauth::OAuthHttp;
# let (http, grant, application_id): (Http, rda_http::oauth::TokenGrant, rda::model::id::ApplicationId) = any();

let user = OAuthHttp::from_grant(&http, &grant);
user.update_application_user_role_connection(
    application_id,
    &RoleConnection::new()
        .platform_name("Example Game")
        .platform_username("Nelly")
        .integer("level", 42)
        .boolean("verified", true),
)
.await?;
```

Values are strings on the wire; `integer`, `boolean` and `datetime` write
them in the form each metadata type expects. Values are checked against
Discord's limits before sending.

Updating values later needs the user's access token, so keep the refresh
token of every user whose values you keep up to date.

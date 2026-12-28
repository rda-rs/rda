# OAuth2 and linked roles

A bot acts with its own token. OAuth2 lets your application act on behalf
of a *user*, within the permissions (scopes) the user grants: read who
they are, list their servers, or store values for
[linked roles](linked-roles.md). This
chapter walks through the authorization code grant, using the user's
token, and linked roles. Turn on the feature `oauth`.

You need the application's **client ID** and **client secret** (the OAuth2
page of the Developer Portal) and at least one **redirect URI** registered
there: the address Discord sends the user back to.

## The short way

`OAuthManager` does the whole flow and keeps what it needs in the bot's
[store](settings.md#a-store): the random `state`, the checks, the encrypted
tokens and their refresh.

```rust
use rda::http::oauth::{ClientSecret, OAuth};
use rda::model::application::OAuth2Scope;
use rda::oauth::{OAuthManager, TokenKey};
# let (http, application_id): (Http, rda::model::id::ApplicationId) = any();
# let (store, query, cookie): (rda::store::Store, &str, &str) = any();

let oauth = OAuth::new(&http, application_id)
    .client_secret(ClientSecret::new(std::env::var("DISCORD_CLIENT_SECRET")?))
    .redirect_uri("https://example.com/callback");
let manager = OAuthManager::builder(oauth, &store)
    .token_key(TokenKey::from_env("OAUTH_TOKEN_KEY")?)
    .build();

// The login page: send the user to `login.url()`, and keep
// `login.state()` in an HTTP-only cookie.
let login = manager.authorize().scopes([OAuth2Scope::Identify, OAuth2Scope::Guilds]).await?;

// The redirect page: `query` is the query string of the request.
let grant = manager.callback(query).session_state(cookie).await?;
let me = grant.http().get_my_user().await?;
manager.save(me.id, grant.token()).await?;

// Later: act as the user, with a token that is refreshed when needed.
let guilds = manager.http(me.id).await?.list_my_guilds().await?;
```

The cookie ties the login to the browser that started it. Without it, someone
could log a visitor in to the wrong account with a link.
`OAuthError::Reauthorize` means that the user has to log in again. The rest of
this page is for an application that does it all itself.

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
use rda::http::oauth::{ClientSecret, OAuth};

# let (http, application_id): (Http, rda::model::id::ApplicationId) = any();
# let (runtime, clock): (rda_rt::tokio::TokioRuntime, std::sync::Arc<dyn rda::time::Clock>) = any();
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

Keep the client secret out of your source code. Token requests carry it,
never the bot token.

An application that cannot keep a secret (a desktop app, a CLI) is a
*public client*: leave out `client_secret`. It then must use PKCE.

## Step 1: the authorization URL

```rust
use rda::http::oauth::{CodeVerifier, state_from_random_bytes};
use rda::model::application::OAuth2Scope;
# let oauth: rda::http::oauth::OAuth = any();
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

Do not use a fast, predictable generator for these bytes.

## Step 2 and 3: the redirect and the code exchange

In the handler of your redirect URI, read the query string, check it, and
exchange the code:

```rust
use rda::http::oauth::{CodeVerifier, Redirect};
# let oauth: rda::http::oauth::OAuth = any();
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

A code works once. Delete the stored `state` once it was used.

The returned `TokenGrant` holds the access token, the refresh token, the
granted scopes (they can be fewer than you asked for) and the expiry.

## Step 4: acting as the user

`OAuthHttp` sends requests with the user's access token. It shares an
existing `Http` client (the bot's, or `oauth.http()` for a standalone
client) without ever sending its bot token:

```rust
use rda::http::oauth::OAuthHttp;
# let (http, grant): (Http, rda::http::oauth::TokenGrant) = any();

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
- When Discord rejects the token (expired or revoked), the request fails
  with `HttpError::Reauthorize`, and so does every later request of that
  client, without being sent. The bot's own token is not affected.

### Adding the user to your server

With the `guilds.join` scope, the bot can take the user into a server it is in
(it needs Create Invite there), right with their roles:

```rust
# let (ctx, guild, user, verified): (Ctx, GuildId, UserId, RoleId) = any();
# let grant: rda::http::oauth::TokenGrant = any();
let joined = guild
    .add_member(&ctx, user, grant.access_token())
    .roles([verified])
    .await?;
if joined.is_none() {
    // The user was a member before, and nothing changed.
    guild.add_roles(&ctx, user, [verified]).await?;
}
```

Without a `ctx`, pass the bot's `Http` client.

## Step 5: keeping tokens fresh

Access tokens expire (`expires_in` in Discord's examples is a week).
Store the tokens, the scopes and
`grant.expires_at()`, restore them with `TokenGrant::new`, and refresh
shortly before the expiry:

```rust
use rda::http::oauth::TokenError;
# let (http, oauth): (Http, rda::http::oauth::OAuth) = any();
# let mut grant: rda::http::oauth::TokenGrant = any();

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

Never refresh the same token twice at the same time.

When a user disconnects your application on your side, call
`oauth.revoke_refresh_token(..)`: Discord revokes the whole authorization.

To choose who may use a command, get [your own token](oauth2-own-token.md).

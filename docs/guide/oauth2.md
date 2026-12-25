# OAuth2 and linked roles

A bot acts with its own token. OAuth2 lets your application act on behalf
of a *user*, within the permissions (scopes) the user grants: read who
they are, list their servers, or store values for
[linked roles](linked-roles.md). This
chapter walks through the authorization code grant, using the user's
token, and linked roles. Everything here lives in `rda::http::oauth`; the `oauth` feature adds `rda::oauth`
for user authorizations that are kept.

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
use rda::http::oauth::{ClientSecret, OAuth};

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

RDA has no random number generator of its own, so the bytes come from
you. Do not use a fast, predictable generator for them.

`build` checks the parameters before anyone opens the link, for example a
user scope without a response type, or `role_connections.write` with the
implicit grant, and says how to fix the problem.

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
- Each user is rate limited on their own, and requests made with user
  tokens do not count against the bot's global limit.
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

A website has no `ctx`: pass the bot's `Http` client instead.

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

Discord may hand out a new refresh token with each refresh, and the old
one may stop working. Never refresh the same token twice at the same time.

When a user disconnects your application on your side, revoke the token
with `oauth.revoke_refresh_token(..)` (or `revoke_access_token`); Discord
revokes the whole authorization.

## Your own token, and command permissions

`oauth.client_credentials(..)` gets a token of the application's owner
without a browser, for scripts and tests. It needs the client secret and has
no refresh token.

With it you can set who may use a command in a server, which Discord refuses
to a bot:

```rust
use rda::http::api::ApplicationCommandPermission;
use rda::http::oauth::OAuthHttp;
use rda::model::application::OAuth2Scope;
use rda::model::interaction::ApplicationCommandPermissionType;
# let (http, oauth): (Http, rda::http::oauth::OAuth) = any();
# use rda::model::id::{ApplicationId, CommandId};
# let (app, guild, command, role): (ApplicationId, GuildId, CommandId, RoleId) = any();

let scope = OAuth2Scope::ApplicationsCommandsPermissionsUpdate;
let grant = oauth.client_credentials([scope]).await?;
let owner = OAuthHttp::from_grant(&http, &grant);
let allow = ApplicationCommandPermission::new(
    role.cast(),
    true,
    ApplicationCommandPermissionType::Role,
);
owner
    .set_guild_application_command_permissions(app, guild, command.cast(), [allow])
    .await?;
```

The owner needs Manage Server and Manage Roles there. An application that
belongs to a team gets only `identify` and `applications.commands.update`
this way: let a member authorize it with that scope instead.

For any other endpoint that wants a user's token, build the request as usual
and pass it on: `user.send(http.api().leave_lobby(lobby)).await?`.

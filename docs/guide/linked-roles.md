# Linked roles

You need: the OAuth2 login from [OAuth2](oauth2.md), with a client secret:
Discord does not allow PKCE here.

A server can require a value from your application for a role: "level 10
or higher", "verified account". Setting this up has three parts.

**1. Say which values there are.** A struct with
`#[derive(RoleConnectionMetadata)]` has a field for each, at most five, with
the comparison servers can require:

```rust
use rda::linked_roles::{LinkedRoles, RoleConnectionMetadata};
# let (http, manager): (Http, rda::oauth::OAuthManager) = any();
# async fn level_of(_: UserId) -> Result<i64> { Ok(7) }

#[derive(RoleConnectionMetadata)]
struct Rank {
    /// Reached at least this level
    #[meta(integer_gte, name = "Level", name_localizations("de" = "Stufe"))]
    level: i64,
    /// Has a verified account
    #[meta(boolean_eq)]
    verified: bool,
}

// `manager` is the `OAuthManager` from the OAuth2 page.
let linked = LinkedRoles::<Rank>::new(manager)
    .platform_name("Example Game")
    .resolve(async |user| Ok(Rank { level: level_of(user).await?, verified: true }));

linked.register_metadata(&http).await?; // once, when the struct changes
```

`resolve` computes the values of one user, for example from your database.

**2. Set the verification URL** (`role_connections_verification_url`) in
the Developer Portal to a page of your server. It has two routes:

```rust
# #[derive(rda::RoleConnectionMetadata)]
# struct Rank {
#     #[meta(integer_gte, description = "Level")]
#     level: i64,
# }
# let linked: rda::linked_roles::LinkedRoles<Rank> = any();
# let (query, cookie): (&str, &str) = any();
// The verification URL: send the user to `login.url()`, and keep
// `login.state()` in an HTTP-only cookie.
let login = linked.start().await?;

// The redirect URI: stores the user's token and sends their values.
let done = linked.complete(query).session_state(cookie).await?;
```

**3. Send the values again when they change:** `linked.push(user).await?` uses
the stored token. To do that for all users every day, register
`linked.push_job()` with the bot's [jobs](jobs.md) and
`linked.refresh_task(..)` with its [tasks](tasks.md).

Without the manager, the same requests are
`update_application_role_connections_metadata` on `http.api()` and
`update_application_user_role_connection` on an
[`OAuthHttp`](oauth2.md#step-4-acting-as-the-user).

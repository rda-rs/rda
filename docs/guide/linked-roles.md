# Linked roles

You need: the OAuth2 login from [OAuth2](oauth2.md).

A server can require a value from your application for a role: "level 10
or higher", "verified account". Setting this up has three parts.

**1. Register the metadata records** once, with the bot token. An
application has at most five; each has a type that says how servers
compare the value:

```rust
use rda::http::oauth::RoleConnectionMetadata;
use rda::model::application::MetadataItemType;
use rda::model::user::Locale;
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
        .name_localization(Locale::De, "Stufe"),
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
the Developer Portal to a page of your server that starts the
[authorization flow](oauth2.md) with the `role_connections.write` scope (and `identify`, to know who the user is).

**3. Store each user's values** after the code exchange, and again
whenever they change:

```rust
use rda::http::oauth::{OAuthHttp, RoleConnection};
# let (http, grant, application_id): (Http, rda::http::oauth::TokenGrant, rda::model::id::ApplicationId) = any();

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

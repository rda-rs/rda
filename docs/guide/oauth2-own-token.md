# Log in without a website

You need this page to choose from code who may use a command in a server, or
to log a user in from a program without a browser. It uses the client of
[OAuth2](oauth2.md).

## Your own token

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
# let (app, guild, command, role): (rda::model::id::ApplicationId, GuildId, rda::model::id::CommandId, RoleId) = any();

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

## Log in on another device

A command line tool or a console game cannot receive the redirect of a
website. It shows a code instead, which the user enters on a phone:

```rust
# use rda::model::application::OAuth2Scope;
# let oauth: rda::http::oauth::OAuth = any();
let code = oauth.device_code([OAuth2Scope::Identify]).await?;
println!("Open {} and enter {}", code.verification_uri(), code.user_code());
let grant = oauth.wait_for_device(&code).await?;
```

It returns once the user has accepted, or an error when they refuse or the code
runs out.

## Other endpoints

For any other endpoint that wants a user's token, build the request as usual
and pass it on: `user.send(http.api().leave_lobby(lobby)).await?`.

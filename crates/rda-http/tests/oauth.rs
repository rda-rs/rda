//! OAuth2 against a scripted in-memory transport: the token endpoints, the
//! bearer client and linked roles.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock as _, Wall};
use rda_http::api::ApplicationCommandPermission;
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::oauth::{
    AccessToken, AuthorizationCode, ClientSecret, CodeVerifier, DeviceLoginError, OAuth, OAuthHttp,
    RefreshToken, RoleConnection, RoleConnectionMetadata, ScopeSet, TokenError, TokenGrant,
};
use rda_http::route::Method;
use rda_http::transport::{Transport, TransportError};
use rda_model::application::{ApplicationIdentityProviderAuthType, MetadataItemType, OAuth2Scope};
use rda_model::id::{ApplicationId, CommandId, GuildId, LobbyId, RoleId, SkuId, WebhookId};
use rda_model::interaction::ApplicationCommandPermissionType;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};

type Reply = Result<http::Response<Bytes>, TransportError>;

/// Answers requests from a script and records what it was sent.
#[derive(Default)]
struct Script {
    replies: Mutex<VecDeque<Reply>>,
    seen: Mutex<Vec<http::Request<Bytes>>>,
}

impl Script {
    fn new(replies: impl IntoIterator<Item = Reply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into_iter().collect()),
            seen: Mutex::default(),
        })
    }

    fn seen(&self) -> Vec<http::Request<Bytes>> {
        self.seen.lock().unwrap().clone()
    }
}

impl Transport for Script {
    fn send(&self, request: http::Request<Bytes>) -> BoxFuture<'static, Reply> {
        self.seen.lock().unwrap().push(request);
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("an unscripted request");
        Box::pin(async move { reply })
    }
}

fn response(status: u16, body: &'static str) -> Reply {
    Ok(http::Response::builder()
        .status(status)
        .body(Bytes::from_static(body.as_bytes()))
        .unwrap())
}

const APP: u64 = 157730590492196864;
const TOKEN_RESPONSE: &str = r#"{"access_token": "user-access", "token_type": "Bearer",
    "expires_in": 604800, "refresh_token": "user-refresh",
    "scope": "identify guilds role_connections.write"}"#;
const USER: &str = r#"{"id": "80351110224678912", "username": "Nelly", "discriminator": "0",
    "global_name": null, "avatar": null, "flags": 0, "public_flags": 0,
    "mfa_enabled": false, "locale": "en-US"}"#;

fn app() -> ApplicationId {
    ApplicationId::new(APP).unwrap()
}

/// A bot client on a clock that starts at one second past the epoch.
fn bot(script: &Arc<Script>) -> Http {
    let clock = TestClock::new(Wall::from_unix_millis(1_000));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("bot.token").unwrap())
        .base_url("https://discord.test/api/v10")
        .transport(script.clone())
        .build(&runtime, Arc::new(clock))
        .unwrap();
    http
}

/// A standalone OAuth client with no bot token.
fn standalone(script: &Arc<Script>) -> OAuth {
    let clock = TestClock::new(Wall::from_unix_millis(1_000));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (oauth, _task) = OAuth::builder(app())
        .client_secret(ClientSecret::new("client-secret"))
        .redirect_uri("https://example.com/callback")
        .base_url("https://discord.test/api/v10")
        .transport(script.clone())
        .build(&runtime, Arc::new(clock))
        .unwrap();
    oauth
}

fn header<'a>(request: &'a http::Request<Bytes>, name: &str) -> Option<&'a str> {
    request
        .headers()
        .get(name)
        .map(|value| value.to_str().unwrap())
}

fn body(request: &http::Request<Bytes>) -> &str {
    std::str::from_utf8(request.body()).unwrap()
}

#[tokio::test(start_paused = true)]
async fn confidential_code_exchange_uses_basic_auth_and_a_form_body() {
    let script = Script::new([response(200, TOKEN_RESPONSE)]);
    let oauth = standalone(&script);
    let verifier = CodeVerifier::from_random_bytes([9; 32]);

    let grant = oauth
        .exchange(&AuthorizationCode::new("the-code"))
        .code_verifier(&verifier)
        .await
        .unwrap();

    assert_eq!(grant.access_token().expose_secret(), "user-access");
    assert_eq!(
        grant.refresh_token().unwrap().expose_secret(),
        "user-refresh"
    );
    assert!(grant.scopes().contains(&OAuth2Scope::RoleConnectionsWrite));
    // Counted from the client's clock when the response arrived.
    assert_eq!(
        grant.expires_at().to_wall(),
        Wall::from_unix_millis(604_801_000)
    );

    let seen = script.seen();
    let request = &seen[0];
    assert_eq!(request.method(), http::Method::POST);
    assert_eq!(request.uri(), "https://discord.test/api/v10/oauth2/token");
    // base64("157730590492196864:client-secret")
    assert_eq!(
        header(request, "authorization"),
        Some("Basic MTU3NzMwNTkwNDkyMTk2ODY0OmNsaWVudC1zZWNyZXQ=")
    );
    assert!(request.headers()["authorization"].is_sensitive());
    assert_eq!(
        header(request, "content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(
        body(request),
        format!(
            "grant_type=authorization_code&code=the-code\
             &redirect_uri=https%3A%2F%2Fexample.com%2Fcallback&code_verifier={}",
            verifier.expose_secret()
        )
    );
}

#[tokio::test(start_paused = true)]
async fn public_clients_send_their_id_and_need_a_verifier() {
    let script = Script::new([response(200, TOKEN_RESPONSE)]);
    let oauth = OAuth::new(&bot(&script), app()).redirect_uri("https://example.com/callback");
    let code = AuthorizationCode::new("c");

    let error = oauth.exchange(&code).await.unwrap_err();
    assert!(matches!(error, HttpError::InvalidBody { .. }), "{error}");
    assert!(error.to_string().contains("code verifier"), "{error}");
    assert!(script.seen().is_empty());

    let verifier = CodeVerifier::from_random_bytes([1; 32]);
    oauth
        .exchange(&code)
        .code_verifier(&verifier)
        .await
        .unwrap();
    let request = &script.seen()[0];
    // Neither the bot token nor client credentials are sent.
    assert_eq!(header(request, "authorization"), None);
    assert!(
        body(request).ends_with(&format!("&client_id={APP}")),
        "{}",
        body(request)
    );
}

#[tokio::test(start_paused = true)]
async fn a_code_exchange_without_a_redirect_uri_fails_before_sending() {
    let script = Script::new([]);
    let oauth = OAuth::new(&bot(&script), app()).client_secret(ClientSecret::new("secret"));
    let error = oauth
        .exchange(&AuthorizationCode::new("the-code"))
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::InvalidBody { .. }), "{error}");
    assert!(error.to_string().contains("redirect URI"), "{error}");
    assert!(script.seen().is_empty(), "the single-use code was spent");
}

#[tokio::test(start_paused = true)]
async fn a_code_of_an_activity_is_exchanged_without_a_redirect_uri() {
    let script = Script::new([response(200, TOKEN_RESPONSE)]);
    // The client's own redirect URI, for logins on its website, stays out.
    standalone(&script)
        .exchange(&AuthorizationCode::new("the-code"))
        .without_redirect_uri()
        .await
        .unwrap();
    assert_eq!(
        body(&script.seen()[0]),
        "grant_type=authorization_code&code=the-code"
    );
}

#[tokio::test(start_paused = true)]
async fn a_code_exchange_can_merge_a_provisional_account() {
    let script = Script::new([response(200, TOKEN_RESPONSE)]);
    let request = standalone(&script);
    let request = request
        .exchange(&AuthorizationCode::new("the-code"))
        .external_auth(
            ApplicationIdentityProviderAuthType::DiscordBotIssuedAccessToken,
            "provisional-token",
        );
    assert!(!format!("{request:?}").contains("provisional-token"));
    request.await.unwrap();
    let sent = body(&script.seen()[0]).to_owned();
    assert!(
        sent.ends_with(
            "&external_auth_type=DISCORD_BOT_ISSUED_ACCESS_TOKEN\
             &external_auth_token=provisional-token"
        ),
        "{sent}"
    );
}

/// Delays every answer by 5 seconds of (paused) time, like a slow
/// network or a rate-limit wait.
struct Slow(Arc<Script>, TestClock);

impl Transport for Slow {
    fn send(&self, request: http::Request<Bytes>) -> BoxFuture<'static, Reply> {
        let reply = self.0.send(request);
        let clock = self.1.clone();
        Box::pin(async move {
            clock.sleep(std::time::Duration::from_secs(5)).await;
            reply.await
        })
    }
}

#[tokio::test(start_paused = true)]
async fn the_expiry_counts_from_when_the_request_was_started() {
    let script = Script::new([response(200, TOKEN_RESPONSE)]);
    let clock = TestClock::new(Wall::from_unix_millis(1_000));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (oauth, _task) = OAuth::builder(app())
        .client_secret(ClientSecret::new("client-secret"))
        .base_url("https://discord.test/api/v10")
        .transport(Arc::new(Slow(script, clock.clone())))
        .build(&runtime, Arc::new(clock))
        .unwrap();
    let grant = oauth.refresh(&RefreshToken::new("r")).await.unwrap();
    // 1 s (start) + 604 800 s, not 5 s later.
    assert_eq!(
        grant.expires_at().to_wall(),
        Wall::from_unix_millis(604_801_000)
    );
}

#[tokio::test(start_paused = true)]
async fn the_builder_passes_its_settings_to_the_client() {
    let script = Script::new([response(200, TOKEN_RESPONSE)]);
    let clock = TestClock::new(Wall::from_unix_millis(1_000));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (oauth, _task) = OAuth::builder(app())
        .client_secret(ClientSecret::new("client-secret"))
        .base_url("https://discord.test/api/v10")
        .user_agent_suffix("my-site/1.0")
        .timeout(Duration::from_secs(2))
        .upload_timeout(Duration::from_secs(4))
        .invalid_request_limit(100)
        .transport(script.clone())
        .build(&runtime, Arc::new(clock))
        .unwrap();
    oauth.refresh(&RefreshToken::new("r")).await.unwrap();
    let agent = header(&script.seen()[0], "user-agent").unwrap().to_owned();
    assert!(agent.ends_with("my-site/1.0"), "{agent}");
}

#[tokio::test(start_paused = true)]
async fn a_refresh_without_a_new_refresh_token_keeps_the_old_one() {
    let script = Script::new([response(
        200,
        r#"{"access_token": "new-access", "token_type": "Bearer", "expires_in": 604800,
            "scope": "identify"}"#,
    )]);
    let grant = standalone(&script)
        .refresh(&RefreshToken::new("old-refresh"))
        .await
        .unwrap();
    assert_eq!(grant.access_token().expose_secret(), "new-access");
    assert_eq!(
        grant.refresh_token().unwrap().expose_secret(),
        "old-refresh"
    );
}

#[tokio::test(start_paused = true)]
async fn only_bearer_tokens_are_accepted() {
    let script = Script::new([
        response(
            200,
            r#"{"access_token": "a", "token_type": "bearer", "expires_in": 60, "scope": ""}"#,
        ),
        response(
            200,
            r#"{"access_token": "mac-token", "token_type": "mac", "expires_in": 60, "scope": ""}"#,
        ),
    ]);
    let oauth = standalone(&script);
    oauth
        .client_credentials([OAuth2Scope::Identify])
        .await
        .expect("the token type is case-insensitive");
    let error = oauth
        .client_credentials([OAuth2Scope::Identify])
        .await
        .unwrap_err();
    assert!(
        matches!(&error, HttpError::UnsupportedTokenType { token_type, .. } if token_type == "mac"),
        "{error:?}"
    );
    assert!(!format!("{error:?}").contains("mac-token"));
}

#[tokio::test(start_paused = true)]
async fn refresh_failures_expose_the_oauth_error() {
    let script = Script::new([response(
        400,
        r#"{"error": "invalid_grant", "error_description": "Invalid \"refresh_token\" in request."}"#,
    )]);
    let oauth = standalone(&script);

    let error = oauth.refresh(&RefreshToken::new("dead")).await.unwrap_err();
    let token_error = TokenError::from_http_error(&error).unwrap();
    assert!(token_error.is_invalid_grant());
    assert_eq!(
        token_error.description(),
        Some("Invalid \"refresh_token\" in request.")
    );
    assert_eq!(
        body(&script.seen()[0]),
        "grant_type=refresh_token&refresh_token=dead"
    );
}

#[tokio::test(start_paused = true)]
async fn client_credentials_need_the_secret_and_send_scopes() {
    let script = Script::new([response(
        200,
        r#"{"access_token": "owner", "token_type": "Bearer", "expires_in": 604800,
            "scope": "identify applications.commands.update"}"#,
    )]);
    let public = OAuth::new(&bot(&script), app());
    let error = public
        .client_credentials([OAuth2Scope::Identify])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("client secret"), "{error}");
    assert!(script.seen().is_empty());

    let grant = standalone(&script)
        .client_credentials([
            OAuth2Scope::Identify,
            OAuth2Scope::ApplicationsCommandsUpdate,
        ])
        .await
        .unwrap();
    assert!(grant.refresh_token().is_none());
    assert_eq!(
        body(&script.seen()[0]),
        "grant_type=client_credentials&scope=identify%20applications.commands.update"
    );
}

#[tokio::test(start_paused = true)]
async fn revocation_names_the_token_type() {
    let script = Script::new([response(200, "{}"), response(200, "{}")]);
    let oauth = standalone(&script);
    oauth
        .revoke_access_token(&AccessToken::new("a"))
        .await
        .unwrap();
    oauth
        .revoke_refresh_token(&RefreshToken::new("r"))
        .await
        .unwrap();
    let seen = script.seen();
    assert_eq!(
        seen[0].uri(),
        "https://discord.test/api/v10/oauth2/token/revoke"
    );
    assert_eq!(body(&seen[0]), "token=a&token_type_hint=access_token");
    assert_eq!(body(&seen[1]), "token=r&token_type_hint=refresh_token");
}

fn grant(scopes: &str) -> TokenGrant {
    TokenGrant::new(
        AccessToken::new("user-access"),
        None,
        ScopeSet::parse(scopes),
        Wall::from_unix_millis(i64::MAX),
    )
}

#[tokio::test(start_paused = true)]
async fn bearer_requests_carry_the_user_token_not_the_bot_token() {
    let script = Script::new([response(200, USER), response(200, "[]")]);
    let http = bot(&script);
    let user = OAuthHttp::from_grant(&http, &grant("identify guilds"));

    let me = user.get_my_user().await.unwrap();
    assert_eq!(&*me.username, "Nelly");
    user.list_my_guilds()
        .after(GuildId::new(5).unwrap())
        .limit(50)
        .with_counts()
        .await
        .unwrap();

    let seen = script.seen();
    assert_eq!(
        header(&seen[0], "authorization"),
        Some("Bearer user-access")
    );
    assert!(seen[0].headers()["authorization"].is_sensitive());
    assert_eq!(
        seen[1].uri(),
        "https://discord.test/api/v10/users/@me/guilds?after=5&limit=50&with_counts=true"
    );
}

#[tokio::test(start_paused = true)]
async fn missing_scopes_and_bad_limits_fail_without_sending() {
    let script = Script::new([]);
    let user = OAuthHttp::from_grant(&bot(&script), &grant("identify"));

    let error = user.list_my_guilds().await.unwrap_err();
    assert!(
        matches!(&error, HttpError::MissingScope { scope, .. } if *scope == OAuth2Scope::Guilds),
        "{error}"
    );
    let error = user
        .get_application_user_role_connection(app())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, HttpError::MissingScope { scope, .. } if *scope == OAuth2Scope::RoleConnectionsWrite),
        "{error}"
    );
    let unchecked = OAuthHttp::with_http(&bot(&script), &AccessToken::new("t"));
    assert!(unchecked.scopes().is_none());
    let error = unchecked.list_my_guilds().limit(0).await.unwrap_err();
    assert!(matches!(error, HttpError::InvalidBody { .. }), "{error}");
    assert!(script.seen().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_users_member_and_entitlements_are_read() {
    let script = Script::new([
        response(
            200,
            r#"{"user": null, "nick": "Sam", "roles": ["7"], "joined_at": "2026-01-01T00:00:00Z",
                "deaf": false, "mute": false, "flags": 0, "pending": false, "avatar": null,
                "banner": null, "communication_disabled_until": null, "premium_since": null}"#
                .replace("null, \"nick\"", &format!("{USER}, \"nick\""))
                .leak(),
        ),
        response(200, "[]"),
    ]);
    let user = OAuthHttp::from_grant(&bot(&script), &grant("guilds.members.read"));
    let member = user
        .get_my_guild_member(GuildId::new(5).unwrap())
        .await
        .unwrap();
    assert_eq!(member.roles, [RoleId::new(7).unwrap()]);
    let owned = user
        .get_current_user_application_entitlements(app(), [SkuId::new(8).unwrap()])
        .await
        .unwrap();
    assert!(owned.is_empty());
    let seen = script.seen();
    assert_eq!(
        seen[0].uri(),
        "https://discord.test/api/v10/users/@me/guilds/5/member"
    );
    assert_eq!(
        seen[1].uri().to_string(),
        format!("https://discord.test/api/v10/users/@me/applications/{APP}/entitlements?sku_ids=8")
    );
}

#[tokio::test(start_paused = true)]
async fn a_rejected_token_stops_the_client_but_not_the_bot() {
    let script = Script::new([
        response(401, r#"{"message": "401: Unauthorized", "code": 0}"#),
        response(200, USER),
    ]);
    let http = bot(&script);
    let user = OAuthHttp::from_grant(&http, &grant("identify"));

    let error = user.get_my_user().await.unwrap_err();
    assert!(matches!(error, HttpError::Reauthorize { .. }), "{error}");
    assert!(user.is_rejected());
    let error = user.get_my_user().await.unwrap_err();
    assert!(matches!(error, HttpError::Reauthorize { .. }), "{error}");
    // Only one request went out: no bot token check followed the 401, and
    // the second call was not sent.
    assert_eq!(script.seen().len(), 1);
    // The bot's own requests still work.
    http.api().get_my_user().await.unwrap();
    assert_eq!(
        header(&script.seen()[1], "authorization"),
        Some("Bot bot.token")
    );
}

#[tokio::test(start_paused = true)]
async fn any_request_can_be_sent_with_the_user_token() {
    let script = Script::new([
        response(204, ""),
        response(401, r#"{"message": "401: Unauthorized", "code": 0}"#),
        response(401, r#"{"message": "401: Unauthorized", "code": 0}"#),
    ]);
    let http = bot(&script);
    let user = OAuthHttp::from_grant(&http, &grant("identify"));
    let lobby = LobbyId::new(9).unwrap();

    user.send(http.api().leave_lobby(lobby)).await.unwrap();
    let seen = script.seen();
    assert_eq!(
        seen[0].uri(),
        "https://discord.test/api/v10/lobbies/9/members/@me"
    );
    assert_eq!(
        header(&seen[0], "authorization"),
        Some("Bearer user-access")
    );

    // A refused user token says nothing about the bot's.
    let raw = http
        .raw(Method::Get, "/oauth2/userinfo")
        .query("extra", "1");
    let error = user.send(raw).await.unwrap_err();
    assert!(matches!(error, HttpError::Reauthorize { .. }), "{error}");
    assert!(user.is_rejected());
    let seen = script.seen();
    assert_eq!(
        seen[1].uri(),
        "https://discord.test/api/v10/oauth2/userinfo?extra=1"
    );
    // Asked once whether it was the token or a scope.
    assert_eq!(seen[2].uri(), "https://discord.test/api/v10/oauth2/@me");
    assert_eq!(seen.len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_401_for_a_missing_scope_keeps_a_working_token() {
    let script = Script::new([
        response(401, r#"{"message": "401: Unauthorized", "code": 0}"#),
        response(
            200,
            r#"{"application": {"id": "7", "name": "Lounge", "icon": null, "description": "",
                "verify_key": "00", "flags": 0, "bot_public": true,
                "bot_require_code_grant": false},
                "expires": "2027-01-01T00:00:00Z", "scopes": ["identify"]}"#,
        ),
        response(200, USER),
    ]);
    // The scopes are not known to the client.
    let user = OAuthHttp::with_http(&bot(&script), grant("identify").access_token());

    let error = user.list_my_guilds().await.unwrap_err();
    assert!(matches!(error, HttpError::MissingScope { .. }), "{error}");
    assert!(!user.is_rejected());
    user.get_my_user().await.unwrap();
    assert_eq!(script.seen().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn a_route_with_its_own_token_is_not_sent_with_the_user_token() {
    let script = Script::new([]);
    let http = bot(&script);
    let user = OAuthHttp::with_http(&http, &AccessToken::new("user-access"));
    let webhook = http
        .api()
        .get_webhook_by_token(WebhookId::new(5).unwrap(), "secret-token");
    let error = user.send(webhook).await.unwrap_err();
    assert!(matches!(error, HttpError::InvalidRequest { .. }), "{error}");
    assert!(!error.to_string().contains("secret-token"), "{error}");
    assert!(script.seen().is_empty());
}

#[tokio::test(start_paused = true)]
async fn command_permissions_are_set_with_the_user_token() {
    const SCOPE: &str = "applications.commands.permissions.update";
    let script = Script::new([response(
        200,
        r#"{"id": "7", "application_id": "157730590492196864", "guild_id": "5",
            "permissions": [{"id": "6", "type": 1, "permission": true}]}"#,
    )]);
    let http = bot(&script);
    let (guild, command) = (GuildId::new(5).unwrap(), CommandId::new(7).unwrap());
    let rule = || {
        ApplicationCommandPermission::new(
            RoleId::new(6).unwrap().cast(),
            ApplicationCommandPermissionType::Role,
            true,
        )
    };

    let owner = OAuthHttp::from_grant(&http, &grant(SCOPE));
    let set = owner
        .set_guild_application_command_permissions(app(), guild, command, [rule()])
        .await
        .unwrap();
    assert_eq!(set.permissions.len(), 1);
    let seen = script.seen();
    assert_eq!(seen[0].method(), "PUT");
    assert_eq!(
        seen[0].uri().to_string(),
        format!("https://discord.test/api/v10/applications/{APP}/guilds/5/commands/7/permissions")
    );
    assert_eq!(
        header(&seen[0], "authorization"),
        Some("Bearer user-access")
    );
    assert_eq!(
        body(&seen[0]),
        r#"{"permissions":[{"id":"6","permission":true,"type":1}]}"#
    );

    let many = std::iter::repeat_with(rule).take(101);
    let error = owner
        .set_guild_application_command_permissions(app(), guild, command, many)
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::InvalidBody { .. }), "{error}");
    let other = OAuthHttp::from_grant(&http, &grant("identify"));
    let error = other
        .set_guild_application_command_permissions(app(), guild, command, [rule()])
        .await
        .unwrap_err();
    assert!(
        matches!(&error, HttpError::MissingScope { scope, .. } if scope.value() == SCOPE),
        "{error}"
    );
    assert_eq!(script.seen().len(), 1, "neither was sent");
}

#[tokio::test(start_paused = true)]
async fn lobby_messages_are_read_with_the_user_token() {
    let script = Script::new([response(200, "[]")]);
    let user = OAuthHttp::from_grant(&bot(&script), &grant("sdk.social_layer"));
    let lobby = LobbyId::new(9).unwrap();
    let messages = user.list_lobby_messages(lobby).limit(20).await.unwrap();
    assert!(messages.is_empty());
    assert_eq!(
        script.seen()[0].uri(),
        "https://discord.test/api/v10/lobbies/9/messages?limit=20"
    );
    for limit in [0, 201] {
        let error = user
            .list_lobby_messages(lobby)
            .limit(limit)
            .await
            .unwrap_err();
        assert!(matches!(error, HttpError::InvalidBody { .. }), "{error}");
    }
}

#[tokio::test(start_paused = true)]
async fn role_connections_are_validated_and_sent_as_json() {
    let script = Script::new([response(
        200,
        r#"{"platform_name": "Example Game", "platform_username": null,
            "metadata": {"level": "42"}}"#,
    )]);
    let user = OAuthHttp::from_grant(&bot(&script), &grant("role_connections.write"));

    let invalid = RoleConnection::new().integer("Level", 1);
    let error = user
        .update_application_user_role_connection(app(), &invalid)
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("invalid role connection metadata key"),
        "{error}"
    );
    assert!(script.seen().is_empty());

    let connection = RoleConnection::new()
        .platform_name("Example Game")
        .integer("level", 42);
    let stored = user
        .update_application_user_role_connection(app(), &connection)
        .await
        .unwrap();
    assert_eq!(stored.platform_name.as_deref(), Some("Example Game"));
    let request = &script.seen()[0];
    assert_eq!(request.method(), http::Method::PUT);
    assert_eq!(
        request.uri().to_string(),
        format!("https://discord.test/api/v10/users/@me/applications/{APP}/role-connection")
    );
    assert_eq!(
        body(request),
        r#"{"platform_name":"Example Game","metadata":{"level":"42"}}"#
    );
}

#[tokio::test(start_paused = true)]
async fn metadata_records_are_registered_with_the_bot_token() {
    let script = Script::new([response(
        200,
        r#"[{"type": 2, "key": "level", "name": "Level", "description": "Minimum level"}]"#,
    )]);
    let http = bot(&script);
    let level = RoleConnectionMetadata::new(
        MetadataItemType::IntegerGreaterThanEqual,
        "level",
        "Level",
        "Minimum level",
    );

    let six = (0..6).map(|index| {
        RoleConnectionMetadata::new(
            MetadataItemType::BooleanEqual,
            format!("k{index}"),
            "N",
            "D",
        )
    });
    let error = http
        .api()
        .update_application_role_connections_metadata(app(), six)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("at most 5"), "{error}");
    assert!(script.seen().is_empty());

    let records = http
        .api()
        .update_application_role_connections_metadata(app(), [level])
        .await
        .unwrap();
    assert_eq!(records.len(), 1);
    let request = &script.seen()[0];
    assert_eq!(header(request, "authorization"), Some("Bot bot.token"));
    assert_eq!(
        body(request),
        r#"[{"type":2,"key":"level","name":"Level","description":"Minimum level"}]"#
    );
}

const DEVICE_RESPONSE: &str = r#"{"device_code": "device-secret", "user_code": "WDJB-MJHT",
    "verification_uri": "https://discord.com/activate",
    "verification_uri_complete": "https://discord.com/activate?user_code=WDJB-MJHT",
    "expires_in": 300, "interval": 5}"#;

/// Runs a device login against `answers` to the token requests; also returns
/// the requests and how many seconds it took.
async fn device_login(
    answers: Vec<Reply>,
) -> (
    Result<TokenGrant, DeviceLoginError>,
    Vec<http::Request<Bytes>>,
    u64,
) {
    let script = Script::new(std::iter::once(response(200, DEVICE_RESPONSE)).chain(answers));
    let clock = TestClock::new(Wall::from_unix_millis(1_000));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (oauth, _task) = OAuth::builder(app())
        .client_secret(ClientSecret::new("client-secret"))
        .base_url("https://discord.test/api/v10")
        .transport(script.clone())
        .build(&runtime, Arc::new(clock.clone()))
        .unwrap();
    let code = oauth.device_code([OAuth2Scope::Identify]).await.unwrap();
    assert_eq!(code.user_code(), "WDJB-MJHT");
    assert_eq!(code.verification_uri(), "https://discord.com/activate");
    assert_eq!(code.expires_at().to_wall(), Wall::from_unix_millis(301_000));
    let shown = format!("{code:?}");
    assert!(
        !shown.contains("secret") && !shown.contains("WDJB"),
        "{shown}"
    );

    let started = clock.wall();
    let mut login = std::pin::pin!(oauth.wait_for_device(&code));
    let result = loop {
        tokio::select! {
            biased;
            result = &mut login => break result,
            () = tokio::task::yield_now() => clock.advance(std::time::Duration::from_secs(1)).await,
        }
    };
    let took = clock.wall().checked_duration_since(started).unwrap();
    (result, script.seen(), took.as_secs())
}

#[tokio::test(start_paused = true)]
async fn a_login_on_another_device_is_waited_for() {
    let pending = || response(400, r#"{"error": "authorization_pending"}"#);
    let slow_down = response(400, r#"{"error": "slow_down"}"#);
    let answers = vec![
        pending(),
        slow_down,
        pending(),
        response(200, TOKEN_RESPONSE),
    ];
    let (grant, seen, took) = device_login(answers).await;
    assert_eq!(grant.unwrap().access_token().expose_secret(), "user-access");
    // 5 + 5 s, then 10 s twice after `slow_down`.
    assert!((30..36).contains(&took), "{took}");
    assert_eq!(seen.len(), 5);
    assert_eq!(
        seen[0].uri().to_string(),
        "https://discord.test/api/v10/oauth2/device/authorize"
    );
    assert_eq!(body(&seen[0]), "scope=identify");
    assert!(
        header(&seen[0], "authorization")
            .unwrap()
            .starts_with("Basic ")
    );
    assert_eq!(
        body(&seen[1]),
        "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code\
         &device_code=device-secret"
    );
}

#[tokio::test(start_paused = true)]
async fn a_login_on_another_device_can_merge_a_provisional_account() {
    let script = Script::new([
        response(200, DEVICE_RESPONSE),
        response(200, TOKEN_RESPONSE),
    ]);
    let oauth = standalone(&script);
    let code = oauth.device_code([OAuth2Scope::Identify]).await.unwrap();
    let code = code.external_auth(ApplicationIdentityProviderAuthType::Oidc, "id-token");
    assert!(!format!("{code:?}").contains("id-token"));
    oauth.wait_for_device(&code).await.unwrap();
    let sent = body(&script.seen()[1]).to_owned();
    assert!(
        sent.ends_with(
            "&device_code=device-secret&external_auth_type=OIDC&external_auth_token=id-token"
        ),
        "{sent}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_login_on_another_device_can_fail() {
    let denied = vec![response(400, r#"{"error": "access_denied"}"#)];
    let (result, ..) = device_login(denied).await;
    assert!(
        matches!(result, Err(DeviceLoginError::Denied)),
        "{result:?}"
    );

    let wrong = vec![response(401, r#"{"error": "invalid_client"}"#)];
    let (result, seen, _) = device_login(wrong).await;
    assert!(
        matches!(result, Err(DeviceLoginError::Http(_))),
        "{result:?}"
    );
    assert_eq!(seen.len(), 2, "not asked again");

    // The user never enters the code; Discord documents any 400 as "not yet".
    let answers = (0..60).map(|_| response(400, "{}")).collect();
    let (result, seen, took) = device_login(answers).await;
    assert!(
        matches!(result, Err(DeviceLoginError::Expired)),
        "{result:?}"
    );
    assert!((298..=302).contains(&took), "{took}");
    assert!(seen.len() >= 55, "{}", seen.len());
}

#[tokio::test(start_paused = true)]
async fn stored_scopes_are_checked_like_granted_ones() {
    let script = Script::new([]);
    let user = OAuthHttp::with_http(&bot(&script), &AccessToken::new("user-access"));
    let limited = user.with_scopes(ScopeSet::parse("identify"));
    let error = limited.list_my_guilds().await.unwrap_err();
    assert!(
        matches!(&error, HttpError::MissingScope { scope, .. } if *scope == OAuth2Scope::Guilds),
        "{error}"
    );
    assert!(script.seen().is_empty());
    assert!(user.scopes().is_none(), "the first client stays as it was");
}

#[tokio::test(start_paused = true)]
async fn the_authorization_url_takes_what_the_client_knows() {
    let http = bot(&Script::new([]));
    let public = OAuth::new(&http, app());
    assert!(!public.has_client_secret());
    let oauth = public
        .client_secret(ClientSecret::new("client-secret"))
        .redirect_uri("https://example.com/callback");
    assert!(oauth.has_client_secret());
    let link = oauth.authorization_url().scopes([OAuth2Scope::Identify]);
    assert!(link.has_scope(&OAuth2Scope::Identify));
    assert!(!link.has_scope(&OAuth2Scope::Guilds));
    let link = link.build().unwrap();
    assert!(
        link.contains("redirect_uri=https%3A%2F%2Fexample.com%2Fcallback")
            && link.contains(&format!("client_id={APP}"))
            && !link.contains("client-secret"),
        "{link}"
    );
}

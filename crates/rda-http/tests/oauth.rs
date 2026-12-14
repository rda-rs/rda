//! OAuth2 against a scripted in-memory transport: the token endpoints, the
//! bearer client and linked roles.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::oauth::{
    AccessToken, AuthorizationCode, ClientSecret, CodeVerifier, OAuth, RefreshToken,
    RoleConnectionMetadata, TokenError,
};
use rda_http::transport::{Transport, TransportError};
use rda_model::application::{MetadataItemType, OAuth2Scope};
use rda_model::id::ApplicationId;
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
    assert_eq!(grant.expires_at(), Wall::from_unix_millis(604_801_000));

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
    let oauth = OAuth::new(&bot(&script), app());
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
        .update_application_role_connections_metadata(app(), six)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("at most 5"), "{error}");
    assert!(script.seen().is_empty());

    let records = http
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

//! The OAuth2 orchestration against a scripted transport and an in-memory
//! store on a test clock.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Wall, secs};
use rda_http::oauth::{ClientSecret, OAuth, RedirectError};
use rda_http::transport::{Transport, TransportError};
use rda_model::application::OAuth2Scope;
use rda_model::id::ApplicationId;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};

use super::*;

type Reply = Result<http::Response<Bytes>, TransportError>;

/// Answers requests from a script and records what it was sent.
#[derive(Default)]
pub(super) struct Script {
    replies: Mutex<VecDeque<Reply>>,
    seen: Mutex<Vec<http::Request<Bytes>>>,
}

impl Script {
    pub(super) fn push(&self, status: u16, body: &str) {
        let reply = http::Response::builder()
            .status(status)
            .body(Bytes::from(body.to_owned()))
            .unwrap();
        self.replies.lock().unwrap().push_back(Ok(reply));
    }

    pub(super) fn seen(&self) -> Vec<http::Request<Bytes>> {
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

pub(super) const TOKEN_RESPONSE: &str = r#"{"access_token": "user-access", "token_type": "Bearer",
    "expires_in": 604800, "refresh_token": "user-refresh", "scope": "identify guilds"}"#;

/// A manager, its store, clock and transport.
pub(super) struct Setup {
    pub(super) clock: TestClock,
    pub(super) store: Store,
    pub(super) script: Arc<Script>,
    pub(super) oauth: OAuth,
}

impl Setup {
    pub(super) fn new() -> Self {
        let clock = TestClock::new(Wall::from_unix_millis(1_000_000));
        let script = Arc::new(Script::default());
        let runtime = TokioRuntime::new(TaskTracker::new());
        let (oauth, _task) = OAuth::builder(ApplicationId::new(157730590492196864).unwrap())
            .client_secret(ClientSecret::new("client-secret"))
            .redirect_uri("https://example.com/callback")
            .base_url("https://discord.test/api/v10")
            .transport(script.clone())
            .build(&runtime, Arc::new(clock.clone()))
            .unwrap();
        let store = Store::memory(Arc::new(clock.clone()));
        Self {
            clock,
            store,
            script,
            oauth,
        }
    }

    pub(super) fn manager(&self) -> OAuthManager {
        OAuthManager::builder(self.oauth.clone(), &self.store).build()
    }
}

/// The query parameter `name` of `url`.
fn param(url: &str, name: &str) -> String {
    let query = url.split_once('?').unwrap().1;
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
        .unwrap()
        .to_owned()
}

fn body(request: &http::Request<Bytes>) -> &str {
    std::str::from_utf8(request.body()).unwrap()
}

fn callback_query(state: &str) -> String {
    format!("code=the-code&state={state}&iss=https%3A%2F%2Fdiscord.com")
}

#[tokio::test(start_paused = true)]
async fn authorization_round_trip_sends_the_verifier_and_returns_the_data() {
    let setup = Setup::new();
    let manager = setup.manager();
    let authorization = manager
        .authorize()
        .scopes([OAuth2Scope::Identify, OAuth2Scope::Guilds])
        .data("return-to=/dashboard")
        .await
        .unwrap();
    let url = authorization.url();
    assert!(url.starts_with("https://discord.com/oauth2/authorize?client_id=157730590492196864"));
    assert_eq!(param(url, "response_type"), "code");
    assert_eq!(param(url, "scope"), "identify%20guilds");
    assert_eq!(param(url, "state"), authorization.state());
    assert_eq!(authorization.state().len(), 22);
    assert_eq!(param(url, "code_challenge_method"), "S256");
    let challenge = param(url, "code_challenge");
    assert!(!format!("{authorization:?}").contains(authorization.state()));

    setup.script.push(200, TOKEN_RESPONSE);
    let grant = manager
        .callback(&callback_query(authorization.state()))
        .session_state(authorization.state())
        .await
        .unwrap();
    assert_eq!(grant.token().access_token().expose_secret(), "user-access");
    assert_eq!(grant.data(), Some(&b"return-to=/dashboard"[..]));
    assert!(!format!("{grant:?}").contains("user-access"));

    // The verifier sent with the exchange matches the challenge in the URL.
    let seen = setup.script.seen();
    let form = body(&seen[0]);
    let verifier = form
        .split('&')
        .find_map(|pair| pair.strip_prefix("code_verifier="))
        .unwrap();
    let verifier = rda_http::oauth::CodeVerifier::new(verifier).unwrap();
    assert_eq!(verifier.challenge(), challenge);
    assert!(form.contains("redirect_uri=https%3A%2F%2Fexample.com%2Fcallback"));
}

#[tokio::test(start_paused = true)]
async fn a_state_is_single_use() {
    let setup = Setup::new();
    let manager = setup.manager();
    let authorization = manager
        .authorize()
        .scopes([OAuth2Scope::Identify])
        .await
        .unwrap();
    setup.script.push(200, TOKEN_RESPONSE);
    let query = callback_query(authorization.state());
    manager.callback(&query).await.unwrap();
    let again = manager.callback(&query).await.unwrap_err();
    assert!(matches!(again, OAuthError::StateMismatch), "{again:?}");
    assert_eq!(setup.script.seen().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_state_expires_after_the_pending_ttl() {
    let setup = Setup::new();
    let manager = setup.manager();
    let late = manager
        .authorize()
        .scopes([OAuth2Scope::Identify])
        .await
        .unwrap();
    setup.clock.advance(DEFAULT_PENDING_TTL - secs(1)).await;
    let in_time = manager
        .authorize()
        .scopes([OAuth2Scope::Identify])
        .await
        .unwrap();
    setup.clock.advance(secs(2)).await;

    let error = manager
        .callback(&callback_query(late.state()))
        .await
        .unwrap_err();
    assert!(matches!(error, OAuthError::StateMismatch), "{error:?}");

    setup.script.push(200, TOKEN_RESPONSE);
    manager
        .callback(&callback_query(in_time.state()))
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn unknown_missing_and_foreign_session_states_are_refused() {
    let setup = Setup::new();
    let manager = setup.manager();
    let unknown = manager
        .callback(&callback_query("AAAAAAAAAAAAAAAAAAAAAA"))
        .await
        .unwrap_err();
    assert!(matches!(unknown, OAuthError::StateMismatch), "{unknown:?}");

    let missing = manager.callback("code=the-code").await.unwrap_err();
    assert!(
        matches!(missing, OAuthError::Redirect(RedirectError::MissingState)),
        "{missing:?}"
    );

    // Another browser's state: refused, and the authorization stays.
    let authorization = manager
        .authorize()
        .scopes([OAuth2Scope::Identify])
        .await
        .unwrap();
    let foreign = manager
        .callback(&callback_query(authorization.state()))
        .session_state("somebody-else")
        .await
        .unwrap_err();
    assert!(matches!(foreign, OAuthError::StateMismatch), "{foreign:?}");
    setup.script.push(200, TOKEN_RESPONSE);
    manager
        .callback(&callback_query(authorization.state()))
        .session_state(authorization.state())
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_foreign_issuer_is_refused_and_burns_the_state() {
    let setup = Setup::new();
    let manager = setup.manager();
    let authorization = manager
        .authorize()
        .scopes([OAuth2Scope::Identify])
        .await
        .unwrap();
    let state = authorization.state();
    let error = manager
        .callback(&format!(
            "code=the-code&state={state}&iss=https%3A%2F%2Fevil.example"
        ))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            OAuthError::Redirect(RedirectError::IssuerMismatch { .. })
        ),
        "{error:?}"
    );
    // A mix-up attempt consumes the authorization: the user starts over.
    let retry = manager.callback(&callback_query(state)).await.unwrap_err();
    assert!(matches!(retry, OAuthError::StateMismatch), "{retry:?}");

    let authorization = manager
        .authorize()
        .scopes([OAuth2Scope::Identify])
        .await
        .unwrap();
    let missing = manager
        .callback(&format!("code=the-code&state={}", authorization.state()))
        .await
        .unwrap_err();
    assert!(
        matches!(missing, OAuthError::Redirect(RedirectError::MissingIssuer)),
        "{missing:?}"
    );
    assert!(setup.script.seen().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_denied_authorization_reports_discords_error() {
    let setup = Setup::new();
    let manager = setup.manager();
    let authorization = manager
        .authorize()
        .scopes([OAuth2Scope::Identify])
        .await
        .unwrap();
    let error = manager
        .callback(&format!(
            "error=access_denied&state={}&iss=https%3A%2F%2Fdiscord.com",
            authorization.state()
        ))
        .await
        .unwrap_err();
    assert!(matches!(error, OAuthError::Redirect(_)), "{error:?}");
    assert!(setup.script.seen().is_empty());
}

#[tokio::test(start_paused = true)]
async fn without_pkce_no_verifier_is_sent() {
    let setup = Setup::new();
    let manager = setup.manager();
    let authorization = manager
        .authorize()
        .scopes([OAuth2Scope::Identify])
        .pkce(false)
        .redirect_uri("https://example.com/other")
        .await
        .unwrap();
    assert!(!authorization.url().contains("code_challenge"));
    assert_eq!(
        param(authorization.url(), "redirect_uri"),
        "https%3A%2F%2Fexample.com%2Fother"
    );
    setup.script.push(200, TOKEN_RESPONSE);
    manager
        .callback(&callback_query(authorization.state()))
        .await
        .unwrap();
    let seen = setup.script.seen();
    let form = body(&seen[0]);
    assert!(!form.contains("code_verifier"));
    assert!(form.contains("redirect_uri=https%3A%2F%2Fexample.com%2Fother"));
}

#[tokio::test(start_paused = true)]
async fn states_are_random_and_not_stored_in_the_clear() {
    let setup = Setup::new();
    let manager = setup.manager();
    let first = manager
        .authorize()
        .scopes([OAuth2Scope::Identify])
        .await
        .unwrap();
    let second = manager
        .authorize()
        .scopes([OAuth2Scope::Identify])
        .await
        .unwrap();
    assert_ne!(first.state(), second.state());
    let key = manager.pending_key(first.state());
    assert!(!key.contains(first.state()));
    assert!(setup.store.kv().get(&key).await.unwrap().is_some());
}

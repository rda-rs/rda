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
use rda_model::id::{ApplicationId, UserId};
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_store::Expect;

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

fn user(id: u64) -> UserId {
    UserId::new(id).unwrap()
}

fn grant(access: &str, refresh: Option<&str>, expires_at: Wall) -> TokenGrant {
    TokenGrant::new(
        AccessToken::new(access),
        refresh.map(RefreshToken::new),
        ScopeSet::parse("identify guilds"),
        expires_at,
    )
}

fn key(byte: u8) -> TokenKey {
    TokenKey::new(&[byte; 32])
}

fn token_store(setup: &Setup, key: TokenKey) -> KvTokenStore {
    KvTokenStore::new(&setup.store, setup.oauth.client_id(), key)
}

fn token_record_key(setup: &Setup, user: UserId) -> String {
    format!(
        "rda:oauth:{}:token:{}",
        setup.oauth.client_id().get(),
        user.get()
    )
}

#[tokio::test(start_paused = true)]
async fn tokens_round_trip_encrypted() {
    let setup = Setup::new();
    let manager = OAuthManager::builder(setup.oauth.clone(), &setup.store)
        .token_key(key(1))
        .build();
    let token = grant(
        "secret-access",
        Some("secret-refresh"),
        Wall::from_unix_millis(5_000),
    );
    manager.save(user(42), &token).await.unwrap();

    let loaded = manager.stored(user(42)).await.unwrap().unwrap();
    assert_eq!(loaded, token);
    assert_eq!(manager.stored(user(43)).await.unwrap(), None);

    let raw = setup
        .store
        .kv()
        .get(&token_record_key(&setup, user(42)))
        .await
        .unwrap()
        .unwrap();
    let text = String::from_utf8_lossy(&raw.value);
    assert!(!text.contains("secret-access") && !text.contains("secret-refresh"));
    assert_eq!(raw.value[..2], [1, 1], "format version and key ID");

    // Without a refresh token too.
    let bare = grant("only-access", None, Wall::from_unix_millis(9));
    manager.save(user(42), &bare).await.unwrap();
    assert_eq!(manager.stored(user(42)).await.unwrap().unwrap(), bare);

    assert!(manager.forget(user(42)).await.unwrap());
    assert_eq!(manager.stored(user(42)).await.unwrap(), None);
}

#[tokio::test(start_paused = true)]
async fn tampered_moved_or_foreign_key_records_fail_to_decrypt() {
    let setup = Setup::new();
    let store = token_store(&setup, key(1));
    let token = grant("access", Some("refresh"), Wall::from_unix_millis(5_000));
    store.save(user(42), &token, Expect::Any).await.unwrap();
    let kv = setup.store.kv();
    let record = kv
        .get(&token_record_key(&setup, user(42)))
        .await
        .unwrap()
        .unwrap()
        .value;

    // Another key.
    let other = token_store(&setup, key(2));
    let error = other.load(user(42)).await.unwrap_err();
    assert!(
        matches!(error, OAuthError::Decrypt { user: u } if u == user(42)),
        "{error:?}"
    );
    assert!(error.to_string().contains("could not be decrypted"));

    // A changed byte in the ciphertext.
    let mut changed = record.clone();
    let last = changed.len() - 1;
    changed[last] ^= 1;
    kv.put(
        &token_record_key(&setup, user(42)),
        changed,
        None,
        Expect::Any,
    )
    .await
    .unwrap();
    let error = store.load(user(42)).await.unwrap_err();
    assert!(matches!(error, OAuthError::Decrypt { .. }), "{error:?}");

    // A record copied to another user.
    kv.put(
        &token_record_key(&setup, user(7)),
        record.clone(),
        None,
        Expect::Any,
    )
    .await
    .unwrap();
    let error = store.load(user(7)).await.unwrap_err();
    assert!(matches!(error, OAuthError::Decrypt { .. }), "{error:?}");

    // An unknown format version.
    let mut future = record;
    future[0] = 9;
    kv.put(
        &token_record_key(&setup, user(8)),
        future,
        None,
        Expect::Any,
    )
    .await
    .unwrap();
    let error = store.load(user(8)).await.unwrap_err();
    assert!(matches!(error, OAuthError::Corrupt(_)), "{error:?}");
}

#[tokio::test(start_paused = true)]
async fn a_rotated_key_reads_old_records_and_writes_new_ones() {
    let setup = Setup::new();
    let old = token_store(&setup, key(1));
    let token = grant("access", Some("refresh"), Wall::from_unix_millis(5_000));
    old.save(user(42), &token, Expect::Any).await.unwrap();

    let rotated = token_store(&setup, key(2).id(2)).previous_key(key(1));
    let loaded = rotated.load(user(42)).await.unwrap().unwrap();
    assert_eq!(loaded.token, token);
    rotated
        .save(user(42), &token, Expect::Version(loaded.version))
        .await
        .unwrap();
    let raw = setup
        .store
        .kv()
        .get(&token_record_key(&setup, user(42)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(raw.value[1], 2);
    // A stale version conflicts.
    let stale = rotated
        .save(user(42), &token, Expect::Version(loaded.version))
        .await
        .unwrap_err();
    assert!(matches!(&stale, OAuthError::Store(error) if error.is_conflict()));
}

#[test]
fn token_keys_load_from_base64_and_hide_themselves() {
    // 32 bytes of 0xfb: '+' and '/' in the standard alphabet.
    let standard = "+/v7+/v7+/v7+/v7+/v7+/v7+/v7+/v7+/v7+/v7+/s=";
    let url_safe = "-_v7-_v7-_v7-_v7-_v7-_v7-_v7-_v7-_v7-_v7-_s";
    assert_eq!(TokenKey::from_base64(standard).unwrap().key_id(), 1);
    assert_eq!(
        TokenKey::from_base64(&format!(" {url_safe}\n"))
            .unwrap()
            .id(3)
            .key_id(),
        3
    );
    let short = TokenKey::from_base64("c2hvcnQ=").unwrap_err();
    assert!(short.to_string().contains("openssl rand -base64 32"));
    assert!(!short.to_string().contains("c2hvcnQ"));
    assert!(TokenKey::from_base64("not base64!").is_err());
    let missing = TokenKey::from_env("RDA_TEST_OAUTH_KEY_THAT_IS_NOT_SET").unwrap_err();
    assert!(matches!(missing, TokenKeyError::Missing { .. }));
    assert_eq!(format!("{:?}", key(1)), "TokenKey { id: 1, .. }");
}

#[tokio::test(start_paused = true)]
async fn token_operations_need_a_token_store() {
    let setup = Setup::new();
    let manager = setup.manager();
    let error = manager.stored(user(1)).await.unwrap_err();
    assert!(matches!(error, OAuthError::NoTokenStore), "{error:?}");
}

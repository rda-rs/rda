//! The OAuth2 orchestration against a scripted transport and an in-memory
//! store on a test clock.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock as _, Wall, secs};
use rda_http::oauth::{ClientSecret, OAuth, RedirectError};
use rda_http::transport::{Transport, TransportError};
use rda_model::application::OAuth2Scope;
use rda_model::id::{ApplicationId, UserId};
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_store::Expect;
use rda_store::conformance::{FlakyLeases, LeaseAnswer, LeaseCall};

use super::*;

type Reply = Result<http::Response<Bytes>, TransportError>;

/// Answers requests from a script and records what it was sent.
pub(crate) struct Script {
    clock: TestClock,
    replies: Mutex<VecDeque<Reply>>,
    seen: Mutex<Vec<http::Request<Bytes>>>,
}

impl Script {
    fn new(clock: TestClock) -> Self {
        Self {
            clock,
            replies: Mutex::default(),
            seen: Mutex::default(),
        }
    }

    pub(crate) fn push(&self, status: u16, body: &str) {
        let reply = http::Response::builder()
            .status(status)
            .body(Bytes::from(body.to_owned()))
            .unwrap();
        self.replies.lock().unwrap().push_back(Ok(reply));
    }

    pub(crate) fn seen(&self) -> Vec<http::Request<Bytes>> {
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
        let delay = self.clock.sleep(std::time::Duration::from_millis(5));
        // A reply takes a moment, so concurrent callers get to run while
        // a request is in flight.
        Box::pin(async move {
            delay.await;
            reply
        })
    }
}

pub(crate) const TOKEN_RESPONSE: &str = r#"{"access_token": "user-access", "token_type": "Bearer",
    "expires_in": 604800, "refresh_token": "user-refresh", "scope": "identify guilds"}"#;

/// A manager, its store, clock and transport.
pub(crate) struct Setup {
    pub(crate) clock: TestClock,
    pub(crate) store: Store,
    pub(crate) script: Arc<Script>,
    pub(crate) oauth: OAuth,
}

impl Setup {
    pub(crate) fn new() -> Self {
        let clock = TestClock::new(Wall::from_unix_millis(1_000_000));
        let script = Arc::new(Script::new(clock.clone()));
        let runtime = TokioRuntime::new(TaskTracker::new());
        let (oauth, _task) = OAuth::builder(ApplicationId::new(157730590492196864).unwrap())
            .client_secret(ClientSecret::new("client-secret"))
            .redirect_uri("https://example.com/callback")
            .base_url("https://discord.test/api/v10")
            .transport(script.clone())
            .build(&runtime, Arc::new(clock.clone()))
            .unwrap();
        let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
        Self {
            clock,
            store,
            script,
            oauth,
        }
    }

    pub(crate) fn manager(&self) -> OAuthManager {
        OAuthManager::builder(self.oauth.clone(), &self.store).build()
    }
}

/// The query parameter `name` of `url`.
pub(crate) fn param(url: &str, name: &str) -> String {
    let query = url.split_once('?').unwrap().1;
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{name}=")))
        .unwrap()
        .to_owned()
}

pub(crate) fn body(request: &http::Request<Bytes>) -> &str {
    std::str::from_utf8(request.body()).unwrap()
}

pub(crate) fn callback_query(state: &str) -> String {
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
async fn the_time_for_an_authorization_can_be_set() {
    let setup = Setup::new();
    // The shortest is a second.
    for (ttl, lasts) in [(secs(30), secs(30)), (secs(0), secs(1))] {
        let manager = OAuthManager::builder(setup.oauth.clone(), &setup.store)
            .pending_ttl(ttl)
            .build();
        let start = || manager.authorize().scopes([OAuth2Scope::Identify]);
        let in_time = start().await.unwrap();
        let late = start().await.unwrap();
        setup
            .clock
            .advance(lasts - std::time::Duration::from_millis(100))
            .await;
        setup.script.push(200, TOKEN_RESPONSE);
        manager
            .callback(&callback_query(in_time.state()))
            .await
            .unwrap();
        setup.clock.advance(secs(1)).await;
        let error = manager
            .callback(&callback_query(late.state()))
            .await
            .unwrap_err();
        assert!(matches!(error, OAuthError::StateMismatch), "{error:?}");
    }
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

/// However the scope got into the link, and an explicit wish for PKCE is an
/// error instead of a link that Discord refuses.
#[tokio::test(start_paused = true)]
async fn pkce_is_left_out_where_discord_does_not_allow_it() {
    let setup = Setup::new();
    let manager = setup.manager();
    let scope = OAuth2Scope::RoleConnectionsWrite;
    let mapped = manager.authorize().map_url(|url| url.scope(scope.clone()));
    assert!(!mapped.await.unwrap().url().contains("code_challenge"));

    let wanted = manager.authorize().scopes([scope.clone()]).pkce(true);
    let error = wanted.await.unwrap_err();
    assert!(
        matches!(
            error,
            OAuthError::Url(AuthorizationUrlError::ScopeNotAllowedWithPkce { .. })
        ),
        "{error:?}"
    );
    let usual = manager.authorize().scopes([OAuth2Scope::Identify]);
    assert!(usual.await.unwrap().url().contains("code_challenge"));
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

pub(crate) fn user(id: u64) -> UserId {
    UserId::new(id).unwrap()
}

pub(crate) fn grant(access: &str, refresh: Option<&str>, expires_at: Wall) -> TokenGrant {
    TokenGrant::new(
        AccessToken::new(access),
        refresh.map(RefreshToken::new),
        ScopeSet::parse("identify guilds"),
        expires_at,
    )
}

pub(crate) fn key(byte: u8) -> TokenKey {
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
async fn a_previous_key_with_the_same_id_still_reads_its_records() {
    let setup = Setup::new();
    let token = grant("access", Some("refresh"), Wall::from_unix_millis(5_000));
    let old = token_store(&setup, key(1));
    old.save(user(42), &token, Expect::Any).await.unwrap();

    // Neither key was given an ID, so both have the default one.
    let rotated = token_store(&setup, key(2)).previous_key(key(1));
    let loaded = rotated.load(user(42)).await.unwrap().unwrap();
    assert_eq!(loaded.token, token);
    // A key that is not there is still an error.
    let error = token_store(&setup, key(3))
        .previous_key(key(2))
        .load(user(42))
        .await
        .unwrap_err();
    assert!(matches!(error, OAuthError::Decrypt { .. }), "{error:?}");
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

const REFRESHED: &str = r#"{"access_token": "new-access", "token_type": "Bearer",
    "expires_in": 604800, "refresh_token": "new-refresh", "scope": "identify guilds"}"#;

impl Setup {
    fn token_manager(&self) -> OAuthManager {
        OAuthManager::builder(self.oauth.clone(), &self.store)
            .token_key(key(1))
            .build()
    }

    /// Stores a token for `user` that expires `in_secs` from now.
    async fn store_token(&self, manager: &OAuthManager, user: UserId, in_secs: u64) {
        let expires_at = self.clock.wall().saturating_add(secs(in_secs));
        let token = grant("old-access", Some("old-refresh"), expires_at);
        manager.save(user, &token).await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn tokens_are_refreshed_a_minute_before_they_expire() {
    let setup = Setup::new();
    let manager = setup.token_manager();
    setup.store_token(&manager, user(42), 600).await;

    // 61 seconds left: still used as is.
    setup.clock.advance(secs(539)).await;
    let token = manager.token(user(42)).await.unwrap();
    assert_eq!(token.access_token().expose_secret(), "old-access");
    assert!(setup.script.seen().is_empty());

    // 59 seconds left: refreshed, and the new token is stored.
    setup.clock.advance(secs(2)).await;
    setup.script.push(200, REFRESHED);
    let http = manager.http(user(42)).await.unwrap();
    assert!(http.scopes().unwrap().contains(&OAuth2Scope::Guilds));
    let seen = setup.script.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].uri(), "https://discord.test/api/v10/oauth2/token");
    assert_eq!(
        body(&seen[0]),
        "grant_type=refresh_token&refresh_token=old-refresh"
    );
    let stored = manager.stored(user(42)).await.unwrap().unwrap();
    assert_eq!(stored.access_token().expose_secret(), "new-access");
    assert_eq!(
        stored.refresh_token().unwrap().expose_secret(),
        "new-refresh"
    );
    assert!(!stored.expires_within(setup.clock.wall(), DEFAULT_REFRESH_MARGIN));

    // Fresh now: no further request.
    manager.token(user(42)).await.unwrap();
    assert_eq!(setup.script.seen().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_refresh_margin_can_be_set() {
    let setup = Setup::new();
    let manager = OAuthManager::builder(setup.oauth.clone(), &setup.store)
        .token_key(key(1))
        .refresh_margin(secs(300))
        .build();
    setup.store_token(&manager, user(42), 600).await;
    setup.clock.advance(secs(299)).await;
    let token = manager.token(user(42)).await.unwrap();
    assert_eq!(token.access_token().expose_secret(), "old-access");
    setup.clock.advance(secs(2)).await;
    setup.script.push(200, REFRESHED);
    let token = manager.token(user(42)).await.unwrap();
    assert_eq!(token.access_token().expose_secret(), "new-access");
}

#[tokio::test(start_paused = true)]
async fn concurrent_refreshes_of_one_user_send_one_request() {
    let setup = Setup::new();
    let manager = setup.token_manager();
    setup.store_token(&manager, user(42), 10).await;
    setup.script.push(200, REFRESHED);

    let (first, second, third) = tokio::join!(
        manager.token(user(42)),
        manager.token(user(42)),
        manager.token(user(42)),
    );
    for token in [first, second, third] {
        assert_eq!(token.unwrap().access_token().expose_secret(), "new-access");
    }
    assert_eq!(setup.script.seen().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn another_process_holding_the_lease_is_waited_for() {
    let setup = Setup::new();
    let manager = setup.token_manager();
    setup.store_token(&manager, user(42), 10).await;

    // Another process refreshes this user.
    let lease_key = manager.lease_key(user(42));
    let leases = setup.store.leases();
    let lease = leases
        .acquire(&lease_key, "other-process", secs(30))
        .await
        .unwrap()
        .unwrap();
    let waiting = tokio::spawn({
        let manager = manager.clone();
        async move { manager.token(user(42)).await }
    });
    setup.clock.advance(secs(1)).await;
    assert!(!waiting.is_finished());

    // It stores its fresh token and lets go.
    let other = setup.token_manager();
    let fresh = grant(
        "their-access",
        Some("their-refresh"),
        setup.clock.wall().saturating_add(secs(3600)),
    );
    other.save(user(42), &fresh).await.unwrap();
    leases.release(&lease).await.unwrap();

    let token = waiting.await.unwrap().unwrap();
    assert_eq!(token.access_token().expose_secret(), "their-access");
    assert!(setup.script.seen().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_lease_held_too_long_reports_busy() {
    let setup = Setup::new();
    let manager = setup.token_manager();
    setup.store_token(&manager, user(42), 10).await;
    let lease_key = manager.lease_key(user(42));
    setup
        .store
        .leases()
        .acquire(&lease_key, "stuck-process", secs(600))
        .await
        .unwrap()
        .unwrap();
    let error = manager.token(user(42)).await.unwrap_err();
    assert!(matches!(error, OAuthError::RefreshBusy { .. }), "{error:?}");
    assert!(setup.script.seen().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_wait_for_another_refresh_can_be_set() {
    let setup = Setup::new();
    let manager = OAuthManager::builder(setup.oauth.clone(), &setup.store)
        .token_key(key(1))
        .refresh_lease_ttl(secs(5))
        .build();
    setup.store_token(&manager, user(42), 10).await;
    let lease_key = manager.lease_key(user(42));
    setup
        .store
        .leases()
        .acquire(&lease_key, "stuck-process", secs(600))
        .await
        .unwrap()
        .unwrap();
    let started = setup.clock.mono();
    let error = manager.token(user(42)).await.unwrap_err();
    assert!(matches!(error, OAuthError::RefreshBusy { .. }), "{error:?}");
    let waited = setup.clock.mono().saturating_duration_since(started);
    assert!(waited >= secs(5) && waited < secs(6), "{waited:?}");
}

#[tokio::test(start_paused = true)]
async fn a_lost_refresh_lease_is_not_renewed_again() {
    let setup = Setup::new();
    for (answer, renewed) in [(LeaseAnswer::Unavailable, 6), (LeaseAnswer::Conflict, 0)] {
        let leases = Arc::new(FlakyLeases::new(
            Arc::clone(setup.store.leases()),
            Arc::new(setup.clock.clone()),
        ));
        let store = setup.store.clone().with_leases(leases.clone());
        let manager = OAuthManager::builder(setup.oauth.clone(), &store)
            .refresh_lease_ttl(secs(9))
            .build();
        let key = format!("{answer:?}");
        let lease = leases.acquire(&key, "me", secs(9)).await.unwrap().unwrap();
        // The first renewal, after 3 s, fails; one after 6 s would not.
        leases.answer(LeaseCall::Renew, answer);
        let recovers = async {
            setup.clock.sleep(secs(4)).await;
            leases.answer(LeaseCall::Renew, LeaseAnswer::Normal);
            setup.clock.sleep(secs(4)).await;
        };
        tokio::select! {
            never = manager.keep(&lease) => match never {},
            () = recovers => {}
        }
        let current = leases.current(&key).await.unwrap().unwrap();
        assert_eq!(
            current.expires_at,
            lease.expires_at.saturating_add(secs(renewed)),
            "{answer:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_dead_refresh_token_deletes_the_record() {
    let setup = Setup::new();
    let manager = setup.token_manager();
    setup.store_token(&manager, user(42), 10).await;
    setup.script.push(
        400,
        r#"{"error": "invalid_grant", "error_description": "Invalid \"refresh_token\" in request."}"#,
    );
    let error = manager.token(user(42)).await.unwrap_err();
    assert!(
        matches!(error, OAuthError::Reauthorize { user: u } if u == user(42)),
        "{error:?}"
    );
    assert_eq!(manager.stored(user(42)).await.unwrap(), None);
    let again = manager.token(user(42)).await.unwrap_err();
    assert!(matches!(again, OAuthError::Reauthorize { .. }), "{again:?}");
    assert_eq!(setup.script.seen().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn other_refresh_failures_keep_the_record() {
    let setup = Setup::new();
    let manager = setup.token_manager();
    setup.store_token(&manager, user(42), 10).await;
    setup.script.push(401, r#"{"error": "invalid_client"}"#);
    let error = manager.token(user(42)).await.unwrap_err();
    assert!(matches!(error, OAuthError::Http(_)), "{error:?}");
    assert!(manager.stored(user(42)).await.unwrap().is_some());
}

#[tokio::test(start_paused = true)]
async fn an_expired_token_without_refresh_token_needs_reauthorization() {
    let setup = Setup::new();
    let manager = setup.token_manager();
    let expired = grant("access", None, setup.clock.wall());
    manager.save(user(42), &expired).await.unwrap();
    let error = manager.token(user(42)).await.unwrap_err();
    assert!(matches!(error, OAuthError::Reauthorize { .. }), "{error:?}");
    assert_eq!(manager.stored(user(42)).await.unwrap(), None);
    assert!(setup.script.seen().is_empty());
}

#[tokio::test(start_paused = true)]
async fn revoking_tells_discord_and_deletes_the_record() {
    let setup = Setup::new();
    let manager = setup.token_manager();
    setup.store_token(&manager, user(42), 3600).await;
    setup.script.push(200, "");
    assert!(manager.revoke(user(42)).await.unwrap());
    let seen = setup.script.seen();
    assert_eq!(
        seen[0].uri(),
        "https://discord.test/api/v10/oauth2/token/revoke"
    );
    assert_eq!(
        body(&seen[0]),
        "token=old-refresh&token_type_hint=refresh_token"
    );
    assert_eq!(manager.stored(user(42)).await.unwrap(), None);
    assert!(!manager.revoke(user(42)).await.unwrap());
}

#[tokio::test(start_paused = true)]
async fn two_processes_refreshing_one_user_send_one_request() {
    let setup = Setup::new();
    let first = setup.token_manager();
    let second = setup.token_manager();
    setup.store_token(&first, user(42), 10).await;
    setup.script.push(200, REFRESHED);
    let (a, b) = tokio::join!(first.token(user(42)), second.token(user(42)));
    assert_eq!(a.unwrap().access_token().expose_secret(), "new-access");
    assert_eq!(b.unwrap().access_token().expose_secret(), "new-access");
    assert_eq!(setup.script.seen().len(), 1);
}

#[tokio::test]
async fn the_refresh_leases_of_all_users_have_a_fixed_number_of_names() {
    let setup = Setup::new();
    let manager = setup.token_manager();
    let names: std::collections::HashSet<_> = (0..20_000_u64)
        .map(|joined| manager.lease_key(user(((joined * 7919) << 22) | 5)))
        .collect();
    assert_eq!(names.len(), 1024);
    // Every process has to come to the same name.
    let name = manager.lease_key(user(80_351_110_224_678_912));
    assert!(name.ends_with(":729"), "{name}");
}

/// A token store whose saves can be made to fail.
struct Flaky {
    inner: KvTokenStore,
    failures: Arc<std::sync::atomic::AtomicU32>,
}

impl TokenStore for Flaky {
    fn load(&self, user: UserId) -> BoxFuture<'_, Result<Option<StoredToken>, OAuthError>> {
        self.inner.load(user)
    }

    fn save<'a>(
        &'a self,
        user: UserId,
        token: &'a TokenGrant,
        expect: Expect,
    ) -> BoxFuture<'a, Result<u64, OAuthError>> {
        use std::sync::atomic::Ordering;
        if self.failures.load(Ordering::Relaxed) > 0 {
            self.failures.fetch_sub(1, Ordering::Relaxed);
            let error = StoreError::unavailable("the store is unreachable");
            return Box::pin(std::future::ready(Err(error.into())));
        }
        self.inner.save(user, token, expect)
    }

    fn delete(&self, user: UserId, expect: Expect) -> BoxFuture<'_, Result<bool, OAuthError>> {
        self.inner.delete(user, expect)
    }
}

/// A manager whose next saves fail as often as the counter says.
fn flaky_manager(setup: &Setup) -> (OAuthManager, Arc<std::sync::atomic::AtomicU32>) {
    let failures = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let manager = OAuthManager::builder(setup.oauth.clone(), &setup.store)
        .tokens(Flaky {
            inner: token_store(setup, key(1)),
            failures: Arc::clone(&failures),
        })
        .build();
    (manager, failures)
}

#[tokio::test(start_paused = true)]
async fn a_refreshed_token_survives_a_failing_store() {
    let setup = Setup::new();
    let (manager, failures) = flaky_manager(&setup);
    setup.store_token(&manager, user(42), 10).await;
    let fresh = |token: TokenGrant| assert_eq!(token.access_token().expose_secret(), "new-access");

    // More failures than one refresh retries: the token is handed out and
    // kept, and saved once the store works again.
    failures.store(5, std::sync::atomic::Ordering::Relaxed);
    setup.script.push(200, REFRESHED);
    fresh(manager.token(user(42)).await.unwrap());
    let stored = || async { manager.stored(user(42)).await.unwrap().unwrap() };
    assert_eq!(stored().await.access_token().expose_secret(), "old-access");
    fresh(manager.token(user(42)).await.unwrap());
    fresh(manager.token(user(42)).await.unwrap());
    fresh(stored().await);
    assert_eq!(setup.script.seen().len(), 1, "one refresh is enough");
}

#[tokio::test(start_paused = true)]
async fn a_failed_revocation_keeps_the_refreshed_token() {
    let setup = Setup::new();
    let (manager, failures) = flaky_manager(&setup);
    setup.store_token(&manager, user(42), 10).await;
    failures.store(100, std::sync::atomic::Ordering::Relaxed);
    setup.script.push(200, REFRESHED);
    manager.token(user(42)).await.unwrap();

    setup.script.push(400, r#"{"error": "invalid_request"}"#);
    manager.revoke(user(42)).await.unwrap_err();
    // The next call revokes the token that is in use, not the dead one in
    // the store.
    setup.script.push(200, "");
    assert!(manager.revoke(user(42)).await.unwrap());
    let seen = setup.script.seen();
    assert_eq!(body(&seen[1]), body(&seen[2]));
    assert!(
        body(&seen[2]).starts_with("token=new-refresh"),
        "{}",
        body(&seen[2])
    );
    // Nothing is left that would be saved again.
    failures.store(0, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(manager.stored(user(42)).await.unwrap(), None);
    manager.token(user(42)).await.unwrap_err();
}

#[tokio::test(start_paused = true)]
async fn revoking_after_a_new_authorization_revokes_that_one() {
    let setup = Setup::new();
    let (manager, failures) = flaky_manager(&setup);
    setup.store_token(&manager, user(42), 10).await;
    failures.store(4, std::sync::atomic::Ordering::Relaxed);
    setup.script.push(200, REFRESHED);
    manager.token(user(42)).await.unwrap();
    // The refreshed token was never saved, and the user comes back.
    let expires_at = setup.clock.wall().saturating_add(secs(3600));
    let again = grant("again-access", Some("again-refresh"), expires_at);
    manager.save(user(42), &again).await.unwrap();

    setup.script.push(200, "");
    assert!(manager.revoke(user(42)).await.unwrap());
    let seen = setup.script.seen();
    assert!(
        body(&seen[1]).starts_with("token=again-refresh"),
        "{}",
        body(&seen[1])
    );
}

#[tokio::test(start_paused = true)]
async fn a_caller_that_gives_up_does_not_lose_the_refreshed_token() {
    let setup = Setup::new();
    let manager = setup.token_manager();
    setup.store_token(&manager, user(42), 10).await;
    setup.script.push(200, REFRESHED);
    // The reply takes 5 ms.
    let limit = std::time::Duration::from_millis(2);
    tokio::time::timeout(limit, manager.token(user(42)))
        .await
        .unwrap_err();
    setup.clock.sleep(secs(1)).await;
    let stored = manager.stored(user(42)).await.unwrap().unwrap();
    assert_eq!(stored.access_token().expose_secret(), "new-access");
}

/// The record RDA 0.1.1 stored for the token in the test below, under
/// `key(1)`: format, key ID, nonce and ciphertext. When it is not read any
/// more, every user has to authorize the bot again.
const RELEASED_TOKEN: &[u8] = b"\
    \x01\x01\
    \0\x01\x02\x03\x04\x05\x06\x07\x08\t\n\x0b\
    \xbb\xa6\x95+S\x8ai\x0b\x9b\x0e\xca\xa5C\n\xad\xd0\xdd\xc7k\n\xf5\x9f6t\x1e\xb8]\xe4\x8c\xf5X\
    \xd4 \xb6\xa9\xccq\xc3\x12\xa7c3a\xfb\x85i\xe6\xfav\x90%N*\xc7\x04\x85\xc4\xfeAv\x1b\xfe\r\
    \xa9\x08\x0c\x14\x12u\x029\xfa=.L6\xa2\x8a\xb5";

#[tokio::test(start_paused = true)]
async fn a_token_of_the_released_version_is_read() {
    let setup = Setup::new();
    let store = token_store(&setup, key(1));
    let token = grant(
        "stored-access",
        Some("stored-refresh"),
        Wall::from_unix_millis(1_767_225_600_000),
    );
    let kv = setup.store.kv();
    let record_key = token_record_key(&setup, user(42));
    assert_eq!(record_key, "rda:oauth:157730590492196864:token:42");
    kv.put(&record_key, RELEASED_TOKEN.to_vec(), None, Expect::Any)
        .await
        .unwrap();
    let read = store.load(user(42)).await.unwrap().unwrap();
    assert_eq!(read.token, token);

    // What is written today has the same form; only the nonce, and with it
    // the ciphertext, is another one each time.
    store.save(user(42), &token, Expect::Any).await.unwrap();
    let written = kv.get(&record_key).await.unwrap().unwrap().value;
    assert_eq!(written[..2], RELEASED_TOKEN[..2]);
    assert_eq!(written.len(), RELEASED_TOKEN.len());
}

/// The record RDA 0.1.1 stored for the pending authorization with the state
/// below: format, PKCE verifier, no redirect URI, and the bot's own data.
const RELEASED_PENDING: &[u8] = b"\
    \x01\
    \x01\0\0\0+AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8\
    \0\
    \x01\0\0\0\x14return-to=/dashboard";
const RELEASED_STATE: &str = "AAECAwQFBgcICQoLDA0ODw";

#[tokio::test(start_paused = true)]
async fn a_pending_authorization_of_the_released_version_is_read() {
    let setup = Setup::new();
    let manager = setup.manager();
    let state_key = manager.pending_key(RELEASED_STATE);
    assert_eq!(
        state_key,
        "rda:oauth:157730590492196864:state:8ba7d33a293711d3afa5d99117613e4f"
    );
    let kv = setup.store.kv();
    kv.put(&state_key, RELEASED_PENDING.to_vec(), None, Expect::Any)
        .await
        .unwrap();
    setup.script.push(200, TOKEN_RESPONSE);
    let query = callback_query(RELEASED_STATE);
    let granted = manager.callback(&query).await.unwrap();
    assert_eq!(granted.data(), Some(&b"return-to=/dashboard"[..]));
    let sent = setup.script.seen();
    let verifier = "code_verifier=AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8";
    assert!(body(&sent[0]).contains(verifier), "the verifier is used");

    // Today's record differs in the random verifier only.
    let authorization = manager
        .authorize()
        .scopes([OAuth2Scope::Identify])
        .data("return-to=/dashboard")
        .await
        .unwrap();
    let written = kv
        .get(&manager.pending_key(authorization.state()))
        .await
        .unwrap()
        .unwrap()
        .value;
    assert_eq!(written.len(), RELEASED_PENDING.len());
    assert_eq!(written[..6], RELEASED_PENDING[..6]);
    assert_eq!(written[49..], RELEASED_PENDING[49..]);
}

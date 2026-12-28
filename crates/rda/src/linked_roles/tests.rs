//! Linked roles against the scripted transport of the OAuth2 tests.

use rda_base::time::{Clock as _, secs};
use rda_http::error::HttpError;
use rda_http::oauth::{AccessToken, RefreshToken, ScopeSet, TokenGrant};
use rda_model::application::OAuth2Scope;

use super::*;
use crate::oauth::OAuthManager;
use crate::oauth::tests::{Setup, body, callback_query, key, param, user};

#[derive(RoleConnectionMetadata, Debug, PartialEq)]
#[meta(crate = crate)]
struct Rank {
    /// Reached at least this level
    #[meta(integer_gte, name = "Level")]
    level: i64,
    /// Verified their account
    #[meta(boolean_eq)]
    verified: bool,
}

const USER: &str = r#"{"id": "42", "username": "nelly", "discriminator": "0",
    "global_name": null, "avatar": null, "locale": "de", "mfa_enabled": false}"#;

const CONNECTION: &str = r#"{"platform_name": "Example Game", "platform_username": null,
    "metadata": {"level": "7", "verified": "1"}}"#;

fn token_response(scope: &str) -> String {
    format!(
        r#"{{"access_token": "user-access", "token_type": "Bearer", "expires_in": 604800,
        "refresh_token": "user-refresh", "scope": "{scope}"}}"#
    )
}

fn linked(manager: OAuthManager) -> LinkedRoles<Rank> {
    LinkedRoles::new(manager)
        .platform_name("Example Game")
        .resolve(async |user| {
            Ok(Rank {
                level: i64::try_from(user.get() % 10).unwrap_or_default() + 5,
                verified: true,
            })
        })
}

fn token_manager(setup: &Setup) -> OAuthManager {
    OAuthManager::builder(setup.oauth.clone(), &setup.store)
        .token_key(key(1))
        .build()
}

const ROLE_CONNECTION_URI: &str =
    "https://discord.test/api/v10/users/@me/applications/157730590492196864/role-connection";

#[tokio::test(start_paused = true)]
async fn verification_stores_the_token_and_pushes_the_values() {
    let setup = Setup::new();
    let manager = token_manager(&setup);
    let linked = linked(manager.clone());
    let authorization = linked.start().data("from=discord").await.unwrap();
    assert_eq!(
        param(authorization.url(), "scope"),
        "identify%20role_connections.write"
    );
    // Discord does not allow PKCE with this scope.
    assert!(!authorization.url().contains("code_challenge"));

    setup
        .script
        .push(200, &token_response("identify role_connections.write"));
    setup.script.push(200, USER);
    setup.script.push(200, CONNECTION);
    let done = linked
        .complete(&callback_query(authorization.state()))
        .session_state(authorization.state())
        .await
        .unwrap();
    assert_eq!(done.user.id, user(42));
    assert_eq!(
        done.values,
        Rank {
            level: 7,
            verified: true
        }
    );
    assert_eq!(done.data.as_deref(), Some(&b"from=discord"[..]));

    let seen = setup.script.seen();
    assert_eq!(seen.len(), 3);
    let put = &seen[2];
    assert_eq!(put.method(), http::Method::PUT);
    assert_eq!(put.uri(), ROLE_CONNECTION_URI);
    assert_eq!(
        put.headers()["authorization"].to_str().unwrap(),
        "Bearer user-access"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(put.body()).unwrap(),
        serde_json::json!({
            "platform_name": "Example Game",
            "metadata": {"level": "7", "verified": "1"},
        })
    );
    let stored = manager.stored(user(42)).await.unwrap().unwrap();
    assert_eq!(stored.access_token().expose_secret(), "user-access");
}

#[tokio::test(start_paused = true)]
async fn a_verification_without_the_scope_sends_no_push() {
    let setup = Setup::new();
    let linked = linked(setup.manager());
    let authorization = linked.start().await.unwrap();
    setup.script.push(200, &token_response("identify"));
    setup.script.push(200, USER);
    let error = linked
        .complete(&callback_query(authorization.state()))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<HttpError>(),
            Some(HttpError::MissingScope { scope, .. }) if *scope == OAuth2Scope::RoleConnectionsWrite
        ),
        "{error:?}"
    );
    // The token exchange and the user, no push. Without a token store the
    // token is not kept, which is no error.
    assert_eq!(setup.script.seen().len(), 2);
}

/// Stores a token of `user` with `scope` that expires `in_secs` from now.
async fn store(setup: &Setup, manager: &OAuthManager, id: u64, scope: &str, in_secs: u64) {
    let expires_at = setup.clock.wall().saturating_add(secs(in_secs));
    let token = TokenGrant::new(
        AccessToken::new("old-access"),
        Some(RefreshToken::new("old-refresh")),
        ScopeSet::parse(scope),
        expires_at,
    );
    manager.save(user(id), &token).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn push_refreshes_the_stored_token_first() {
    let setup = Setup::new();
    let manager = token_manager(&setup);
    let linked = linked(manager.clone());
    store(&setup, &manager, 43, "identify role_connections.write", 10).await;

    setup.script.push(
        200,
        &token_response("identify role_connections.write").replace("user-", "new-"),
    );
    setup.script.push(200, CONNECTION);
    let values = linked.push(user(43)).await.unwrap();
    assert_eq!(values.level, 8);

    let seen = setup.script.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(
        body(&seen[0]),
        "grant_type=refresh_token&refresh_token=old-refresh"
    );
    assert_eq!(seen[1].uri(), ROLE_CONNECTION_URI);
    assert_eq!(
        seen[1].headers()["authorization"].to_str().unwrap(),
        "Bearer new-access"
    );

    // Fresh now: the next push reuses the stored token.
    setup.script.push(200, CONNECTION);
    linked
        .push_values(
            user(43),
            &Rank {
                level: 1,
                verified: false,
            },
        )
        .await
        .unwrap();
    let seen = setup.script.seen();
    assert_eq!(seen.len(), 3);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(seen[2].body()).unwrap()["metadata"],
        serde_json::json!({"level": "1", "verified": "0"})
    );
}

#[tokio::test(start_paused = true)]
async fn unlinking_removes_the_connection_and_keeps_the_token() {
    let setup = Setup::new();
    let manager = token_manager(&setup);
    let linked = linked(manager.clone());
    store(&setup, &manager, 43, "role_connections.write", 3600).await;
    // discord: discord-api-spec, `delete_application_user_role_connection`:
    // 204 without a body.
    setup.script.push(204, "");
    linked.unlink(user(43)).await.unwrap();
    let seen = setup.script.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method(), http::Method::DELETE);
    assert_eq!(seen[0].uri(), ROLE_CONNECTION_URI);
    assert_eq!(
        seen[0].headers()["authorization"].to_str().unwrap(),
        "Bearer old-access"
    );
    assert!(manager.stored(user(43)).await.unwrap().is_some());

    // Without a token there is nothing to do it with.
    let error = linked.unlink(user(44)).await.unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<crate::oauth::OAuthError>(),
            Some(crate::oauth::OAuthError::Reauthorize { .. })
        ),
        "{error:?}"
    );
    assert_eq!(setup.script.seen().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn push_refuses_a_token_without_the_scope_locally() {
    let setup = Setup::new();
    let manager = token_manager(&setup);
    let linked = linked(manager.clone());
    store(&setup, &manager, 44, "identify", 3600).await;
    let error = linked.push(user(44)).await.unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<HttpError>(),
            Some(HttpError::MissingScope { .. })
        ),
        "{error:?}"
    );
    assert!(setup.script.seen().is_empty());

    let error = linked.push(user(45)).await.unwrap_err();
    assert!(
        matches!(
            error.downcast_ref::<crate::oauth::OAuthError>(),
            Some(crate::oauth::OAuthError::Reauthorize { .. })
        ),
        "{error:?}"
    );
    #[cfg(feature = "gateway")]
    {
        assert!(super::refresh::is_final(&error));
        let busy = crate::Error::from(crate::oauth::OAuthError::RefreshBusy { user: user(45) });
        assert!(!super::refresh::is_final(&busy));
    }
}

#[tokio::test(start_paused = true)]
async fn a_push_without_a_resolver_says_so() {
    let setup = Setup::new();
    let manager = token_manager(&setup);
    store(&setup, &manager, 46, "role_connections.write", 3600).await;
    let error = LinkedRoles::<Rank>::new(manager)
        .push(user(46))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("no resolver"), "{error}");
    assert!(setup.script.seen().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_records_are_registered_with_the_bot_client() {
    let setup = Setup::new();
    let linked = linked(setup.manager());
    setup.script.push(
        200,
        r#"[{"type": 2, "key": "level", "name": "Level", "description": "Reached at least this level"},
        {"type": 7, "key": "verified", "name": "Verified", "description": "Verified their account"}]"#,
    );
    let registered = linked.register_metadata(setup.oauth.http()).await.unwrap();
    assert_eq!(registered.len(), 2);
    let seen = setup.script.seen();
    assert_eq!(seen[0].method(), http::Method::PUT);
    assert_eq!(
        seen[0].uri(),
        "https://discord.test/api/v10/applications/157730590492196864/role-connections/metadata"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(seen[0].body()).unwrap(),
        serde_json::json!([
            {"type": 2, "key": "level", "name": "Level",
             "description": "Reached at least this level"},
            {"type": 7, "key": "verified", "name": "Verified",
             "description": "Verified their account"},
        ])
    );
}

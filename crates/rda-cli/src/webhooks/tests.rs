use std::sync::Arc;

use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

use super::*;

const ME: &str = "/applications/@me";

/// The application as Discord returns it, with the given webhook event
/// fields (JSON values).
// discord: developers/resources/application.mdx, "Application Object"
// (event_webhooks_url, event_webhooks_status, event_webhooks_types).
fn application(url: &str, status: u8, types: &str) -> String {
    format!(
        r#"{{"id": "1", "name": "Bot", "description": "", "flags": 0,
        "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
        "owner": {{"id": "7", "username": "o", "discriminator": "0"}},
        "approximate_guild_count": 1, "approximate_user_install_count": 0,
        "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
        "eligible_oauth2_scopes": [], "integration_types_config": {{"0": {{}}}},
        "event_webhooks_url": {url}, "event_webhooks_status": {status},
        "event_webhooks_types": {types}}}"#
    )
}

fn action(args: &[&str]) -> Result<Option<Action>, String> {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    parse(&args)
}

fn execute_against(discord: &MockDiscord, action: &Action) -> (u8, String, String) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = runtime.block_on(async {
        let (http, _limiter) = Http::builder(Token::new("abc.def").unwrap())
            .transport(discord.transport())
            .build(
                &TokioRuntime::new(TaskTracker::new()),
                Arc::new(RealClock::new()),
            )
            .unwrap();
        let mut streams = Streams {
            out: &mut out,
            err: &mut err,
        };
        execute(&http, action, &mut streams).await
    });
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

/// The JSON body of the only PATCH sent.
fn patched(discord: &MockDiscord) -> serde_json::Value {
    let calls = discord.calls_to(Method::Patch, ME);
    assert_eq!(calls.len(), 1);
    serde_json::from_slice(&calls[0].body).unwrap()
}

#[test]
fn the_command_line_is_checked() {
    assert_eq!(
        action(&[
            "enable",
            "--url",
            "https://bot.example.com/events",
            "--events",
            "entitlement-create, ENTITLEMENT_UPDATE,entitlement_create",
        ])
        .unwrap(),
        Some(Action::Enable {
            url: "https://bot.example.com/events".to_owned(),
            events: Some(vec!["ENTITLEMENT_CREATE", "ENTITLEMENT_UPDATE"]),
        })
    );
    assert_eq!(action(&["disable"]).unwrap(), Some(Action::Disable));
    assert_eq!(action(&["status"]).unwrap(), Some(Action::Status));
    assert_eq!(action(&["--help"]).unwrap(), None);
    for (wrong, message) in [
        (&[][..], "missing the webhooks command"),
        (&["start"], "unknown webhooks command"),
        (&["enable"], "missing --url"),
        (
            &["enable", "--url", "http://bot.example.com"],
            "not an https://",
        ),
        (&["enable", "--url", "https://"], "no host"),
        (
            &["enable", "--url", "https://user@bot.example.com"],
            "no host",
        ),
        (
            &["enable", "--url", "https://bot.example.com/#x"],
            "fragment",
        ),
        (
            &["enable", "--url", "https://bot.example.com/a b"],
            "spaces",
        ),
        (
            &[
                "enable",
                "--url",
                "https://bot.example.com",
                "--events",
                "MESSAGE_CREATE",
            ],
            "not a webhook event type",
        ),
        (
            &[
                "enable",
                "--url",
                "https://bot.example.com",
                "--events",
                " , ",
            ],
            "empty",
        ),
        (
            &["status", "--url", "https://bot.example.com"],
            "options of",
        ),
    ] {
        let error = action(wrong).unwrap_err();
        assert!(error.contains(message), "{wrong:?}: {error}");
    }
}

#[test]
fn enable_sets_the_url_status_and_types() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        ME,
        MockResponse::json(200, application("null", 1, "[]")),
    );
    discord.respond(
        Method::Patch,
        ME,
        MockResponse::json(
            200,
            application(
                r#""https://bot.example.com/events""#,
                2,
                r#"["ENTITLEMENT_CREATE"]"#,
            ),
        ),
    );
    let enable = Action::Enable {
        url: "https://bot.example.com/events".to_owned(),
        events: Some(vec!["ENTITLEMENT_CREATE"]),
    };
    let (code, out, err) = execute_against(&discord, &enable);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(out.contains("Webhook events are on."), "{out}");
    assert!(out.contains("Events: ENTITLEMENT_CREATE"), "{out}");
    let body = patched(&discord);
    assert_eq!(body["event_webhooks_url"], "https://bot.example.com/events");
    assert_eq!(body["event_webhooks_status"], 2);
    assert_eq!(body["event_webhooks_types"][0], "ENTITLEMENT_CREATE");
    assert_eq!(body.as_object().unwrap().len(), 3, "nothing else: {body}");
}

#[test]
fn enable_keeps_the_subscribed_types_or_asks_for_them() {
    let discord = MockDiscord::new();
    let current = application(
        r#""https://old.example.com""#,
        3,
        r#"["APPLICATION_AUTHORIZED", "APPLICATION_DEAUTHORIZED"]"#,
    );
    discord.respond(Method::Get, ME, MockResponse::json(200, current.clone()));
    discord.respond(Method::Patch, ME, MockResponse::json(200, current.clone()));
    let enable = Action::Enable {
        url: "https://bot.example.com".to_owned(),
        events: None,
    };
    assert_eq!(execute_against(&discord, &enable).0, EXIT_OK);
    let types = &patched(&discord)["event_webhooks_types"];
    assert_eq!(types[1], "APPLICATION_DEAUTHORIZED");

    let empty = MockDiscord::new();
    empty.respond(
        Method::Get,
        ME,
        MockResponse::json(200, application("null", 1, "[]")),
    );
    let (code, _, err) = execute_against(&empty, &enable);
    assert_eq!(code, EXIT_USAGE);
    assert!(err.contains("--events"), "{err}");
    assert!(empty.calls_to(Method::Patch, ME).is_empty());
}

#[test]
fn disable_and_status() {
    let discord = MockDiscord::new();
    let disabled = application(
        r#""https://bot.example.com""#,
        3,
        r#"["ENTITLEMENT_CREATE"]"#,
    );
    discord.respond_always(Method::Get, ME, MockResponse::json(200, disabled.clone()));
    let (code, out, _) = execute_against(&discord, &Action::Status);
    assert_eq!(code, EXIT_FAILED);
    assert!(out.contains("Status: disabled by Discord"), "{out}");
    assert!(out.contains("URL:    https://bot.example.com"), "{out}");
    assert!(out.contains("rda webhooks enable"), "{out}");

    discord.respond(Method::Patch, ME, MockResponse::json(200, disabled.clone()));
    let (code, out, _) = execute_against(&discord, &Action::Disable);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("Webhook events are off."), "{out}");
    let body = patched(&discord);
    assert_eq!(body["event_webhooks_status"], 1);
    assert_eq!(body.as_object().unwrap().len(), 1, "{body}");
}

#[test]
fn a_refused_url_is_explained() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        ME,
        MockResponse::json(200, application("null", 1, "[]")),
    );
    // discord: developers/topics/opcodes-and-status-codes.mdx, "JSON Error Codes"
    // (50035 is an invalid form body).
    discord.respond(
        Method::Patch,
        ME,
        MockResponse::error(400, 50_035, "Invalid Form Body"),
    );
    let enable = Action::Enable {
        url: "https://bot.example.com".to_owned(),
        events: Some(vec!["ENTITLEMENT_CREATE"]),
    };
    let (code, _, err) = execute_against(&discord, &enable);
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("refused"), "{err}");
    assert!(err.contains("PING"), "{err}");
}

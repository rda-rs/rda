//! A whole `run-once` against `rda-test`'s mock Discord and fake gateway,
//! so CI covers the contract bot without a token.

use std::path::PathBuf;
use std::time::Duration;

use rda_base::time::Clock;
use rda_contract_bot::config::{Args, Mode, Setup};
use rda_contract_bot::drift::DriftKind;
use rda_contract_bot::report::Outcome;
use rda_contract_bot::{RunOptions, run};
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId};
use rda_model::secret::Token;
use rda_rt::tokio::RealClock;
use rda_test::gateway::FakeGateway;
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::sync::oneshot;

const GUILD: u64 = 197_038_439_483_310_086;
const CHANNEL: u64 = 41_771_983_423_143_937;
const LIMIT: Duration = Duration::from_secs(10);

const GUILD_CREATE: &str =
    include_str!("../../../crates/rda-model/tests/fixtures/guild_create.json");
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;
/// The bot user, with a locale RDA does not know and a field it does not
/// know: drift the run must report.
const USER: &str = r#"{"avatar": null, "discriminator": "0", "flags": 0, "global_name": null,
    "id": "3", "locale": "xx-FUTURE", "mfa_enabled": true, "public_flags": 0, "username": "bot",
    "bot": true, "future_field": {"nested": true}}"#;
const GUILD_COMMANDS: &str = "/applications/{application_id}/guilds/{guild_id}/commands";
const MESSAGES: &str = "/channels/{channel_id}/messages";
const MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";

fn message(id: u64, content: &str, rest: &str) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "{CHANNEL}", "author": {{"id": "3", "username": "bot",
        "discriminator": "0", "avatar": null, "global_name": null}}, "content": "{content}",
        "timestamp": "2026-01-01T00:00:00Z", "tts": false, "mention_everyone": false,
        "mentions": [], "mention_roles": [], "pinned": false, "type": 0{rest}}}"#
    )
}

fn guild() -> String {
    format!(
        r#"{{"afk_channel_id": null, "afk_timeout": 60, "application_id": null, "banner": null,
        "default_message_notifications": 0, "description": null, "discovery_splash": null,
        "emojis": [], "explicit_content_filter": 0, "features": [], "icon": null, "id": "{GUILD}",
        "mfa_level": 0, "name": "Contract", "nsfw": false, "nsfw_level": 0,
        "owner_id": "80351110224678912", "preferred_locale": "en-US",
        "premium_progress_bar_enabled": false, "premium_tier": 0, "public_updates_channel_id": null,
        "region": "deprecated", "roles": [], "rules_channel_id": null,
        "safety_alerts_channel_id": null, "splash": null, "stickers": [],
        "system_channel_flags": 0, "system_channel_id": null, "vanity_url_code": null,
        "verification_level": 0, "widget_channel_id": null, "widget_enabled": false,
        "approximate_member_count": 2, "approximate_presence_count": 1}}"#
    )
}

fn thread() -> String {
    format!(
        r#"{{"id": "900", "guild_id": "{GUILD}", "parent_id": "{CHANNEL}", "type": 11,
        "name": "rda-contract-check", "owner_id": "3", "flags": 0, "member_count": 1,
        "message_count": 0, "total_message_sent": 0, "thread_metadata": {{"archived": false,
        "auto_archive_duration": 1440, "archive_timestamp": "2026-01-01T00:00:00Z",
        "locked": false}}}}"#
    )
}

fn command(description: &str) -> String {
    format!(
        r#"[{{"id": "11", "application_id": "3", "type": 1, "name": "contract-check",
        "description": "{description}", "version": "1", "default_member_permissions": null}}]"#
    )
}

/// Answers every request the walk sends.
fn discord(gateway_url: &str) -> MockDiscord {
    let discord = MockDiscord::new();
    let always = |method, template, response| discord.respond_always(method, template, response);
    always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    always(
        Method::Get,
        "/applications/{application_id}/commands",
        MockResponse::json(200, "[]"),
    );
    always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(
            200,
            format!(
                r#"{{"url": "{gateway_url}", "shards": 1, "session_start_limit":
                {{"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 1}}}}"#
            ),
        ),
    );
    always(
        Method::Get,
        "/users/@me",
        MockResponse::json(200, USER).header("x-ratelimit-bucket", "abcd1234"),
    );
    always(
        Method::Get,
        "/guilds/{guild_id}",
        MockResponse::json(200, guild()),
    );
    let channel = format!(
        r#"[{{"id": "{CHANNEL}", "guild_id": "{GUILD}", "type": 0, "name": "contract",
        "position": 0, "flags": 0, "permission_overwrites": [], "nsfw": false}}]"#
    );
    always(
        Method::Get,
        "/guilds/{guild_id}/channels",
        MockResponse::json(200, channel),
    );

    // The test message (its embed has a field RDA does not know), then the
    // file message, then the V2 message.
    let embed = r#", "embeds": [{"type": "rich", "title": "RDA contract check",
        "future_embed_field": {"id": "222222222222222222"}}], "attachments": []"#;
    discord.respond(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message(900, "RDA contract check, walk 1", embed)),
    );
    let file = r#", "embeds": [], "attachments": [{"id": "1", "filename": "contract.txt",
        "size": 23, "url": "https://cdn.example/contract.txt", "proxy_url": "https://cdn.example/p"}]"#;
    discord.respond(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message(901, "RDA contract check: file upload", file)),
    );
    let v2 = r#", "embeds": [], "attachments": [], "flags": 32768, "components": [{"type": 17,
        "id": 1, "spoiler": false, "components": [{"type": 10, "id": 2, "content": "RDA contract check"}]}]"#;
    discord.respond(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message(902, "", v2)),
    );
    let menus = r#", "embeds": [], "attachments": [], "flags": 32768, "components": [
        {"type": 24, "id": 1, "items": [{"label": "Details", "expanded": true,
            "components": [{"type": 10, "id": 2, "content": "RDA contract check"}]}]},
        {"type": 1, "id": 3, "components": [{"type": 25, "id": 4, "groups": [{"components": [
            {"type": 26, "id": 5, "style": 1, "label": "First", "custom_id": "contract:first"}]}]}]}]"#;
    discord.respond(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message(903, "", menus)),
    );
    always(
        Method::Get,
        "/guilds/{guild_id}/messages/search",
        MockResponse::json(
            200,
            r#"{"doing_deep_historical_index": false, "messages": [], "total_results": 0}"#,
        ),
    );
    let sticker = |description: &str| {
        format!(
            r#"{{"id": "950", "guild_id": "{GUILD}", "name": "contract check", "tags": "wave",
            "type": 2, "format_type": 1, "available": true, "description": "{description}"}}"#
        )
    };
    always(
        Method::Post,
        "/guilds/{guild_id}/stickers",
        MockResponse::json(201, sticker("An RDA contract check")),
    );
    always(
        Method::Patch,
        "/guilds/{guild_id}/stickers/{sticker_id}",
        MockResponse::json(200, sticker("An RDA contract check, edited")),
    );
    always(
        Method::Get,
        "/guilds/{guild_id}/stickers",
        MockResponse::json(
            200,
            format!("[{}]", sticker("An RDA contract check, edited")),
        ),
    );
    always(
        Method::Delete,
        "/guilds/{guild_id}/stickers/{sticker_id}",
        MockResponse::no_content(),
    );
    let edited = r#", "embeds": [], "attachments": [], "edited_timestamp": "2026-01-01T00:00:01Z""#;
    always(
        Method::Patch,
        MESSAGE,
        MockResponse::json(200, message(900, "RDA contract check, edited", edited)),
    );
    always(Method::Delete, MESSAGE, MockResponse::no_content());
    for method in [Method::Put, Method::Delete] {
        always(
            method,
            "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}/@me",
            MockResponse::no_content(),
        );
        always(
            method,
            "/channels/{channel_id}/messages/pins/{message_id}",
            MockResponse::no_content(),
        );
    }
    let pinned = format!(
        r#"{{"has_more": false, "items": [{{"message": {}, "pinned_at": "2026-01-01T00:00:02Z"}}]}}"#,
        message(
            900,
            "RDA contract check, edited",
            r#", "embeds": [], "attachments": []"#
        )
    );
    always(
        Method::Get,
        "/channels/{channel_id}/messages/pins",
        MockResponse::json(200, pinned),
    );
    always(
        Method::Post,
        "/channels/{channel_id}/messages/{message_id}/threads",
        MockResponse::json(201, thread()),
    );
    always(
        Method::Delete,
        "/channels/{channel_id}",
        MockResponse::json(200, thread()),
    );

    // The command list, the sync's own fetch, then the read back.
    discord.respond(Method::Get, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    discord.respond(Method::Get, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    discord.respond(
        Method::Get,
        GUILD_COMMANDS,
        MockResponse::json(200, command("Contract check A")),
    );
    always(
        Method::Put,
        GUILD_COMMANDS,
        MockResponse::json(200, command("Contract check A")),
    );
    discord
}

/// A fresh, empty report directory.
fn out_dir() -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "rda-contract-bot-test-{}-{}",
        std::process::id(),
        RealClock::new().wall().as_unix_millis()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_walks_every_check_and_reports_drift() {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = discord(gateway.url());
    let calls = discord.clone();
    let (done, finished) = oneshot::channel::<()>();

    // The gateway side: READY, the test guild, an unknown event and the
    // test message once the bot has sent it.
    let driver = tokio::spawn(async move {
        let mut connection = tokio::time::timeout(LIMIT, gateway.accept())
            .await
            .expect("the bot connects")
            .unwrap();
        connection.hello(45_000).await.unwrap();
        connection.expect_op(2).await.unwrap();
        connection.ready("session-1", gateway.url()).await.unwrap();
        connection
            .dispatch("GUILD_CREATE", GUILD_CREATE)
            .await
            .unwrap();
        connection.dispatch("BRAND_NEW_EVENT", "{}").await.unwrap();
        let clock = RealClock::new();
        while calls.calls_to(Method::Post, MESSAGES).is_empty() {
            clock.sleep(Duration::from_millis(10)).await;
        }
        let created = message(
            900,
            "RDA contract check, walk 1",
            r#", "embeds": [], "attachments": [], "guild_id": "197038439483310086""#,
        );
        connection
            .dispatch("MESSAGE_CREATE", &created)
            .await
            .unwrap();
        // Keep the connection open until the run is over.
        let _ = finished.await;
        drop(connection);
    });

    let out = out_dir();
    let args = Args {
        mode: Mode::RunOnce,
        out: out.clone(),
    };
    let setup = Setup {
        token: Token::new("test.token").unwrap(),
        guild: GuildId::new(GUILD).unwrap(),
        channel: ChannelId::new(CHANNEL).unwrap(),
    };
    let options = RunOptions {
        event_wait: LIMIT,
        // Covered by `mock_resume.rs`.
        resume_check: false,
        ..RunOptions::default()
    };
    let mut lines = Vec::new();
    let outcome = tokio::time::timeout(
        Duration::from_secs(60),
        run(&args, setup, discord.transport(), options, |line| {
            lines.push(line.to_owned())
        }),
    )
    .await
    .expect("the run ends")
    .expect("the run completes");
    let _ = done.send(());
    driver.await.unwrap();

    let walk = outcome.report.last_walk.as_ref().expect("one walk");
    let not_passed: Vec<String> = walk
        .checks
        .iter()
        .filter(|check| check.outcome != Outcome::Pass)
        .map(|check| format!("{}: {:?}", check.name, check.error))
        .collect();
    assert!(not_passed.is_empty(), "{not_passed:#?}");
    let names: Vec<&str> = walk
        .checks
        .iter()
        .map(|check| check.name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "gateway.ready",
            "gateway.guild_create",
            "rest.user.get",
            "rest.application.get",
            "rest.guild.get",
            "rest.guild.channels",
            "rest.message.create",
            "gateway.message_create",
            "rest.message.edit",
            "rest.reaction.add",
            "rest.reaction.remove",
            "rest.pin.add",
            "rest.pin.list",
            "rest.pin.remove",
            "rest.thread.create",
            "rest.thread.delete",
            "rest.message.delete",
            "rest.message.file",
            "rest.message.components_v2",
            "rest.message.menus",
            "rest.message.search",
            "rest.sticker",
            "rest.commands.list",
            "rest.commands.overwrite",
            "rest.commands.read_back",
            "gateway.events",
        ]
    );

    // Drift: the unknown locale and event always, the unknown field with
    // `retain-unknown`. Drift fails the run.
    let drift = &outcome.report.drift;
    let has = |kind: DriftKind, name: &str| {
        drift
            .iter()
            .any(|entry| entry.drift.kind == kind && entry.drift.name == name)
    };
    assert!(has(DriftKind::UnknownValue, "locale"), "{drift:#?}");
    assert!(
        has(DriftKind::UnknownEvent, "BRAND_NEW_EVENT"),
        "{drift:#?}"
    );
    assert_eq!(
        has(DriftKind::UnknownField, "future_field"),
        cfg!(feature = "retain-unknown"),
        "{drift:#?}"
    );
    assert!(!outcome.passed, "drift fails the run");

    // Unknown fields: listed by type and path in the default build (a
    // warning); with `retain-unknown` the model keeps them, so they are
    // drift instead and the list is empty.
    let unknown: Vec<(&str, &str, u64)> = outcome
        .report
        .unknown_fields
        .iter()
        .map(|entry| {
            (
                entry.field.type_name.as_str(),
                entry.field.path.as_str(),
                entry.count,
            )
        })
        .collect();
    if cfg!(feature = "retain-unknown") {
        assert!(unknown.is_empty(), "{unknown:?}");
    } else {
        assert_eq!(
            unknown,
            [
                ("Message", "embeds[].future_embed_field", 1),
                ("UserPii", "future_field", 1),
            ]
        );
    }

    // The bucket snapshot and the command PUT.
    assert_eq!(
        outcome.report.buckets["GET /users/@me"].buckets,
        ["abcd1234"]
    );
    assert_eq!(discord.calls_to(Method::Put, GUILD_COMMANDS).len(), 1);

    // The report files, without the token.
    let json = std::fs::read_to_string(out.join("report.json")).unwrap();
    let markdown = std::fs::read_to_string(out.join("report.md")).unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["walks"], 1);
    assert!(markdown.starts_with("# RDA contract report: FAIL"));
    assert!(markdown.contains("## Unknown fields"));
    if !cfg!(feature = "retain-unknown") {
        assert_eq!(value["unknown_fields"][0]["type"], "Message");
        assert_eq!(
            value["unknown_fields"][0]["path"],
            "embeds[].future_embed_field"
        );
        assert_eq!(value["unknown_fields"][0]["count"], 1);
        assert_eq!(
            value["unknown_fields"][0]["source"],
            "POST /channels/{channel_id}/messages"
        );
        assert!(markdown.contains(
            "| `Message` | `embeds[].future_embed_field` | 1 | POST /channels/{channel_id}/messages |"
        ));
    }
    for text in [&json, &markdown] {
        assert!(!text.contains("test.token"));
        // The unknown field's value never reaches the report.
        assert!(!text.contains("222222222222222222"));
    }
    assert_eq!(lines.len(), 1, "{lines:?}");
    let _ = std::fs::remove_dir_all(&out);
}

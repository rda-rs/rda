//! What a check leaves behind when it fails: its drift in the report, and
//! nothing in the test channel.

use std::sync::Arc;

use rda_base::time::Clock;
use rda_contract_bot::checks::{Target, Walker};
use rda_contract_bot::drift::DriftKind;
use rda_contract_bot::recorder::Recorder;
use rda_contract_bot::report::{CheckResult, Outcome, WalkReport};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId};
use rda_model::secret::Token;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const GUILD: u64 = 197_038_439_483_310_086;
const CHANNEL: u64 = 41_771_983_423_143_937;
const MESSAGES: &str = "/channels/{channel_id}/messages";
const MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";
const THREADS: &str = "/channels/{channel_id}/messages/{message_id}/threads";

/// The test message as Discord returns it. No client knows the kind of its
/// embed yet.
fn message(content: &str) -> MockResponse {
    let body = format!(
        r#"{{"id": "900", "channel_id": "{CHANNEL}", "author": {{"id": "3", "username": "bot",
        "discriminator": "0", "avatar": null, "global_name": null}}, "content": "{content}",
        "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null, "tts": false,
        "mention_everyone": false, "mentions": [], "mention_roles": [], "pinned": false,
        "type": 0, "attachments": [], "embeds": [{{"type": "hologram", "title": "New"}}]}}"#
    );
    MockResponse::json(200, body)
}

/// One walk without a gateway against `discord`, which knows nothing else.
async fn walk(discord: &MockDiscord) -> WalkReport {
    discord.respond_always(Method::Delete, MESSAGE, MockResponse::no_content());
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (recorder, records) = Recorder::new(discord.transport());
    let (http, _task) = Http::builder(Token::new("test.token").unwrap())
        .transport(Arc::new(recorder))
        .build(&runtime, Arc::clone(&clock))
        .unwrap();
    let target = Target {
        guild: GuildId::new(GUILD).unwrap(),
        channel: ChannelId::new(CHANNEL).unwrap(),
    };
    Walker::new(http, records, clock, target).walk(None).await
}

fn check<'a>(walk: &'a WalkReport, name: &str) -> &'a CheckResult {
    let mut checks = walk.checks.iter();
    checks.find(|check| check.name == name).expect("it ran")
}

#[tokio::test]
async fn a_failed_check_keeps_its_drift_and_deletes_its_message() {
    let discord = MockDiscord::new();
    discord.respond(Method::Post, MESSAGES, message("something else"));
    let walk = walk(&discord).await;

    let create = check(&walk, "rest.message.create");
    assert_eq!(create.outcome, Outcome::Fail);
    let error = create.error.as_deref().unwrap();
    assert_eq!(error, "the message content came back changed");
    let found = create
        .drift
        .iter()
        .any(|drift| drift.kind == DriftKind::UnknownValue && drift.detail.contains("hologram"));
    assert!(found, "{:#?}", create.drift);
    assert_eq!(discord.calls_to(Method::Delete, MESSAGE).len(), 1);
    assert_eq!(check(&walk, "rest.message.delete").outcome, Outcome::Skip);
}

#[tokio::test]
async fn a_thread_with_another_id_is_deleted() {
    let discord = MockDiscord::new();
    let marker = "RDA contract check, walk 1";
    discord.respond(Method::Post, MESSAGES, message(marker));
    let thread = format!(
        r#"{{"id": "901", "guild_id": "{GUILD}", "parent_id": "{CHANNEL}", "type": 11,
        "name": "rda-contract-check", "owner_id": "3", "flags": 0, "member_count": 1,
        "message_count": 0, "total_message_sent": 0, "thread_metadata": {{"archived": false,
        "auto_archive_duration": 1440, "archive_timestamp": "2026-01-01T00:00:00Z",
        "locked": false}}}}"#
    );
    discord.respond(Method::Post, THREADS, MockResponse::json(201, thread));
    let walk = walk(&discord).await;

    let create = check(&walk, "rest.thread.create");
    assert_eq!(create.outcome, Outcome::Fail);
    // The deletion has no answer here, which the report says as well.
    let error = create.error.as_deref().unwrap();
    assert!(error.starts_with("the thread ID differs"), "{error}");
    assert!(error.contains("could not be deleted"), "{error}");
    let deleted = discord.calls_to(Method::Delete, "/channels/{channel_id}");
    assert_eq!(deleted.len(), 1);
    assert!(deleted[0].path_and_query.ends_with("/channels/901"));
}

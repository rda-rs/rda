//! `rda::record`: what a recorder writes, and that no secret reaches the
//! file.
#![cfg(feature = "record")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rda::record::{Body, Entry, GatewaySignal, RecordOptions, Recorder, Recording};
use rda_base::time::{Clock as _, Wall};
use rda_http::api::MessageCreateRequest;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, WebhookId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

/// A fake token in the shape of a real one; it must never reach a file.
const CANARY: &str = "MTA0MzQ1Njc4OTAxMjM0NTY3OA.GcAnAr.canary-canary-canary-canary-0001";
const WEBHOOK_TOKEN: &str = "webhook-secret-canary-value";
const CHANNEL_ID: u64 = 1_043_456_789_012_345_678;

fn dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Waits until the recording has `count` entries.
async fn entries(path: &Path, count: usize) -> Recording {
    let clock = RealClock::new();
    for _ in 0..500 {
        if let Ok(recording) = Recording::read(path)
            && recording.entries.len() >= count
        {
            return recording;
        }
        clock.sleep(Duration::from_millis(10)).await;
    }
    panic!("the recording never got {count} entries");
}

#[tokio::test]
async fn dispatches_and_rest_exchanges_are_recorded_redacted() {
    let dir = dir("record-basic");
    let clock = Arc::new(TestClock::new(Wall::from_unix_millis(1_767_225_600_000)));
    let recorder = Recorder::start_with_clock(RecordOptions::new(&dir), clock.clone()).unwrap();
    assert!(recorder.is_active());

    let frame = format!(
        r#"{{"op":0,"t":"MESSAGE_CREATE","s":3,"d":{{"id":"{CHANNEL_ID}","channel_id":"{CHANNEL_ID}",
            "content":"hello {CANARY}","author":{{"id":"{CHANNEL_ID}","username":"alice"}}}}}}"#
    );
    recorder.tap().dispatch(2, &Bytes::from(frame));

    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        "/channels/{channel_id}/messages",
        MockResponse::json(
            200,
            format!(r#"{{"id":"{CHANNEL_ID}","content":"Pong!","channel_id":"{CHANNEL_ID}"}}"#),
        )
        .header("x-ratelimit-remaining", "4")
        .header("set-cookie", "tracking=1"),
    );
    discord.respond_always(
        Method::Get,
        "/webhooks/{webhook_id}/{webhook_token}",
        MockResponse::no_content(),
    );
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new(CANARY).unwrap())
        .transport(recorder.transport(discord.transport()))
        .build(&runtime, clock.clone())
        .unwrap();
    let channel = ChannelId::new(CHANNEL_ID).unwrap();
    // The response is partial, so parsing it fails; the exchange is
    // recorded all the same.
    let _ = http
        .api()
        .create_message(channel, MessageCreateRequest::new().content("Pong!"))
        .await;
    let webhook = WebhookId::new(CHANNEL_ID).unwrap();
    let _ = http
        .api()
        .get_webhook_by_token(webhook, WEBHOOK_TOKEN)
        .await;

    let recording = entries(recorder.path(), 3).await;
    let text = std::fs::read_to_string(recorder.path()).unwrap();
    for secret in [CANARY, "GcAnAr", WEBHOOK_TOKEN, "alice", "tracking"] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
    let started = recording.started_at.as_unix_millis();
    assert!(
        (1_767_225_600_000..1_767_225_660_000).contains(&started),
        "{started}"
    );
    let Entry::Gateway(gateway) = &recording.entries[0] else {
        panic!("{recording:?}")
    };
    assert_eq!(gateway.shard, 2);
    assert_eq!(gateway.event(), Some("MESSAGE_CREATE"));
    assert_eq!(gateway.seq(), Some(3));
    let data = &gateway.frame["d"];
    assert_eq!(data["author"]["username"], "user_1");
    assert_eq!(data["content"], "xxxxx xxxxxxxx");
    let id = data["id"].as_str().unwrap();
    assert_ne!(id, CHANNEL_ID.to_string());

    let rest: Vec<_> = recording.rest().collect();
    assert_eq!(rest[0].method, Method::Post);
    assert_eq!(
        rest[0].route.as_deref(),
        Some("/channels/{channel_id}/messages")
    );
    assert_eq!(rest[0].status, Some(200));
    assert_eq!(
        rest[0].headers,
        [
            ("content-type".to_owned(), "application/json".to_owned()),
            ("x-ratelimit-remaining".to_owned(), "4".to_owned())
        ],
        "cookies are not recorded"
    );
    let Body::Json(request) = &rest[0].request else {
        panic!("{:?}", rest[0])
    };
    assert_eq!(request["content"], "xxxx!");
    let Body::Json(response) = &rest[0].response else {
        panic!("{:?}", rest[0])
    };
    assert_eq!(response["channel_id"], id, "one mapping for the whole file");
    assert_eq!(
        rest[1].route.as_deref(),
        Some("/webhooks/{webhook_id}/{webhook_token}"),
        "the token in the path is reduced to the template"
    );
}

#[tokio::test]
async fn a_recording_stops_at_its_size_limit_and_old_ones_expire() {
    let dir = dir("record-limits");
    std::fs::create_dir_all(&dir).unwrap();
    // Last written "now" by the file system, which is long before the
    // test clock's wall time below.
    let old = dir.join("rda-recording-1-1.jsonl");
    std::fs::write(&old, "").unwrap();
    let unrelated = dir.join("notes.txt");
    std::fs::write(&unrelated, "").unwrap();
    // 2100-01-01.
    let far_future = Wall::from_unix_millis(4_102_444_800_000);
    let clock = Arc::new(TestClock::new(far_future));
    let recorder =
        Recorder::start_with_clock(RecordOptions::new(&dir).max_bytes(400), clock).unwrap();
    assert!(!old.exists(), "an expired recording is deleted");
    assert!(unrelated.exists(), "other files are left alone");

    let frame = Bytes::from_static(br#"{"op":0,"t":"TYPING_START","s":1,"d":{"channel_id":"1"}}"#);
    for _ in 0..20 {
        recorder.tap().dispatch(0, &frame);
    }
    let recording = entries(recorder.path(), 2).await;
    let clock = RealClock::new();
    for _ in 0..100 {
        if !recorder.is_active() {
            break;
        }
        clock.sleep(Duration::from_millis(10)).await;
    }
    assert!(!recorder.is_active(), "full");
    assert!(recording.entries.len() < 20);
    assert!(std::fs::metadata(recorder.path()).unwrap().len() <= 400);
}

#[test]
fn unknown_versions_and_torn_lines_are_handled() {
    let error =
        Recording::parse(r#"{"format":"rda-recording","version":3,"started_at":0}"#).unwrap_err();
    assert!(error.to_string().contains("version 3"), "{error}");
    let error = Recording::parse(r#"{"format":"other"}"#).unwrap_err();
    assert!(
        error.to_string().contains("not an RDA recording"),
        "{error}"
    );
    let recording = Recording::parse(concat!(
        r#"{"format":"rda-recording","version":1,"started_at":5}"#,
        "\n",
        r#"{"at":1,"kind":"gateway","shard":0,"frame":{"op":0,"t":"READY","s":1,"d":{}}}"#,
        "\n",
        r#"{"at":2,"kind":"rest","method":"GE"#,
    ))
    .unwrap();
    assert_eq!(recording.started_at.as_unix_millis(), 5);
    assert_eq!(recording.version, 1, "version 1 files still load");
    assert_eq!(recording.entries.len(), 1, "the torn last line is ignored");
}

#[tokio::test]
async fn reconnect_and_invalid_session_frames_are_recorded() {
    let dir = dir("record-signals");
    let clock = Arc::new(TestClock::new(Wall::from_unix_millis(1_767_225_600_000)));
    let recorder = Recorder::start_with_clock(RecordOptions::new(&dir), clock.clone()).unwrap();
    let tap = recorder.tap();
    tap.dispatch(
        0,
        &Bytes::from_static(br#"{"op":0,"t":"READY","s":1,"d":{}}"#),
    );
    tap.control(0, &Bytes::from_static(br#"{"op":7,"d":null}"#));
    tap.control(0, &Bytes::from_static(br#"{"op":9,"d":true}"#));
    tap.control(1, &Bytes::from_static(br#"{"op":9,"d":false}"#));

    let recording = entries(recorder.path(), 4).await;
    assert_eq!(recording.version, 2);
    let signals: Vec<_> = recording
        .gateway()
        .map(|entry| (entry.shard, entry.signal()))
        .collect();
    assert_eq!(
        signals,
        [
            (0, None),
            (0, Some(GatewaySignal::Reconnect)),
            (0, Some(GatewaySignal::InvalidSession { resumable: true })),
            (1, Some(GatewaySignal::InvalidSession { resumable: false })),
        ]
    );
    let gateway: Vec<_> = recording.gateway().collect();
    assert!(gateway[0].is_dispatch());
    assert!(!gateway[1].is_dispatch());
    assert_eq!(gateway[1].event(), None);
}

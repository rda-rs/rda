//! Recording a bot against the fake gateway, then replaying the recording
//! against the same bot and a changed one.
#![cfg(feature = "replay")]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rda::client::{Client, ClientBuilder};
use rda::event::{EventCtx, MessageCreate};
use rda::interaction::ctx::{Ctx, State};
use rda::record::{GatewaySignal, RecordOptions, Recorder, Recording};
use rda_base::time::{Clock as _, Wall};
use rda_http::api::CreateMessageRequest;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::GuildId;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::FakeGateway;
use rda_test::mock::{MockDiscord, MockResponse};
use rda_test::replay::{Replay, RestDifference};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);
const TOKEN: &str = "MTA0MzQ1Njc4OTAxMjM0NTY3OA.GcAnAr.canary-canary-canary-canary-0002";
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0, "flags_new": "0",
    "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;
const GUILD_COMMANDS: &str = "/applications/{application_id}/guilds/{guild_id}/commands";
const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
const MESSAGES: &str = "/channels/{channel_id}/messages";
const CHANNEL: &str = "1043456789012345601";

/// Checks that the bot is alive
#[rda::command]
async fn ping(ctx: Ctx) -> rda::Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

/// What the bot puts before an echoed message.
struct Prefix(&'static str);

fn bot(prefix: &'static str) -> ClientBuilder {
    Client::builder(Token::new(TOKEN).unwrap())
        .commands(ping)
        .dev_guild(GuildId::new(5).unwrap())
        .state(Prefix(prefix))
        .on(
            |message: MessageCreate, ctx: EventCtx, State(prefix): State<Prefix>| async move {
                let content = format!("{}: {}", prefix.0, message.content);
                let _ = ctx
                    .http()
                    .api()
                    .create_message(
                        message.channel_id,
                        CreateMessageRequest::new().content(content),
                    )
                    .await;
                Ok(())
            },
        )
}

fn message(id: &str, content: &str) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "{CHANNEL}", "guild_id": "1043456789012345602", "type": 0,
            "content": "{content}", "author": {{"id": "1043456789012345603", "username": "alice",
            "discriminator": "0", "avatar": null, "global_name": "Alice"}},
            "mentions": [], "mention_roles": [], "attachments": [], "embeds": [], "pinned": false,
            "mention_everyone": false, "tts": false, "timestamp": "2026-01-02T03:04:05.678+00:00",
            "edited_timestamp": null, "flags": 0, "components": []}}"#
    )
}

/// Runs the bot against a mock Discord and the fake gateway with a
/// recorder, sends a command and two messages, and returns the recording.
async fn record(dir: &Path, keep_content: bool) -> Recording {
    let _ = std::fs::remove_dir_all(dir);
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond_always(Method::Get, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(
        Method::Put,
        GUILD_COMMANDS,
        MockResponse::json(
            200,
            r#"[{"id": "11", "type": 1, "name": "ping", "description": "Checks that the bot is alive"}]"#,
        ),
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(
            200,
            format!(
                r#"{{"url": "{}", "shards": 1, "session_start_limit":
                {{"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 1}}}}"#,
                gateway.url()
            ),
        ),
    );
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    discord.respond_always(Method::Post, MESSAGES, MockResponse::json(200, "{}"));

    let options = RecordOptions::new(dir);
    let options = if keep_content {
        options.keep_content()
    } else {
        options
    };
    let recorder = Recorder::start(options).unwrap();
    let client = bot("echo").record(recorder.clone()).build().unwrap();
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new(TOKEN).unwrap())
        .transport(recorder.transport(discord.transport()))
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let stop = rda_rt::tokio::Cancellation::new();
    let mut running = tokio::spawn({
        let (client, stop) = (client.clone(), stop.clone());
        async move { rda::__private::serve_client(&client, http, tracker, stop.cancelled()).await }
    });
    let mut connection = tokio::select! {
        accepted = timeout(LIMIT, gateway.accept()) => accepted.unwrap().unwrap(),
        result = &mut running => panic!(
            "the client stopped before connecting: {:?}",
            result.unwrap().err().map(|error| error.to_string())
        ),
    };
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    let interaction = r#"{"id": "1043456789012345604", "application_id": "3", "type": 2,
        "token": "interaction-token-canary", "channel_id": "10", "version": 1,
        "user": {"id": "1043456789012345603", "username": "alice", "discriminator": "0"},
        "data": {"id": "11", "name": "ping", "type": 1}}"#;
    connection
        .dispatch("INTERACTION_CREATE", interaction)
        .await
        .unwrap();
    connection
        .dispatch(
            "MESSAGE_CREATE",
            &message("1043456789012345605", "hello there"),
        )
        .await
        .unwrap();
    connection
        .dispatch("MESSAGE_CREATE", &message("1043456789012345606", "bye"))
        .await
        .unwrap();
    let clock = RealClock::new();
    timeout(LIMIT, async {
        while discord.calls_to(Method::Post, MESSAGES).len() < 2
            || discord.calls_to(Method::Post, CALLBACK).is_empty()
        {
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the bot answers everything");
    stop.cancel();
    timeout(LIMIT, running).await.unwrap().unwrap().unwrap();

    timeout(LIMIT, async {
        loop {
            if let Ok(recording) = Recording::read(recorder.path())
                && recording
                    .rest()
                    .filter(|entry| entry.route.as_deref() == Some(MESSAGES))
                    .count()
                    == 2
            {
                return recording;
            }
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the recording is written")
}

#[tokio::test]
async fn a_recorded_session_replays_to_the_same_rest_calls() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-same");
    let recording = record(&dir, false).await;
    let text = std::fs::read_to_string(
        std::fs::read_dir(&dir)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path(),
    )
    .unwrap();
    for secret in [
        TOKEN,
        "GcAnAr",
        "interaction-token-canary",
        "alice",
        "hello there",
    ] {
        assert!(!text.contains(secret), "{secret} leaked");
    }
    assert_eq!(
        recording
            .gateway()
            .filter_map(|entry| entry.event())
            .collect::<Vec<_>>(),
        [
            "READY",
            "INTERACTION_CREATE",
            "MESSAGE_CREATE",
            "MESSAGE_CREATE"
        ]
    );

    // The rest runs on the replay's test clock.
    tokio::time::pause();
    let report = Replay::new(recording.clone()).run(bot("echo")).await;
    report.assert_same_rest();
    assert_eq!(report.started_at(), recording.started_at);
    let echoes = report.calls_to(Method::Post, MESSAGES);
    assert_eq!(echoes.len(), 2);
    assert!(
        String::from_utf8_lossy(&echoes[0].raw_body).contains("echo: xxxxx xxxxx"),
        "the bot saw the redacted content: {:?}",
        echoes[0].raw_body
    );
    assert_eq!(report.calls_to(Method::Post, CALLBACK).len(), 1);

    // A second replay does exactly the same.
    let again = Replay::new(recording.clone()).run(bot("echo")).await;
    assert_eq!(again.calls(), report.calls());

    // A changed bot shows where it differs: the texts are placeholders,
    // so a prefix of another length.
    let changed = Replay::new(recording).run(bot("answer")).await;
    let differences = changed.differences();
    assert_eq!(differences.len(), 2, "{differences:#?}");
    assert!(matches!(
        &differences[0],
        RestDifference::BodyChanged { method: Method::Post, route, .. } if route == MESSAGES
    ));
    let shown = differences[0].to_string();
    assert!(
        shown.contains("~ POST /channels/{channel_id}/messages"),
        "{shown}"
    );
    assert!(
        shown.contains(r#"recorded: {"content":"xxxx: xxxxx xxxxx"}"#),
        "{shown}"
    );
    assert!(
        shown.contains(r#"replayed: {"content":"xxxxxx: xxxxx xxxxx"}"#),
        "{shown}"
    );
}

#[tokio::test]
async fn with_content_kept_a_changed_wording_shows() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("replay-content");
    let recording = record(&dir, true).await;
    assert!(recording.keep_content);
    tokio::time::pause();
    Replay::new(recording.clone())
        .run(bot("echo"))
        .await
        .assert_same_rest();
    let differences = Replay::new(recording).run(bot("said")).await.differences();
    assert_eq!(differences.len(), 2, "{differences:#?}");
    let shown = differences[1].to_string();
    assert!(
        shown.contains(r#"recorded: {"content":"echo: bye"}"#),
        "{shown}"
    );
    assert!(
        shown.contains(r#"replayed: {"content":"said: bye"}"#),
        "{shown}"
    );
}

#[tokio::test(start_paused = true)]
async fn handlers_run_at_the_recorded_times() {
    let lines = [
        r#"{"format":"rda-recording","version":1,"started_at":1767225600000,"keep_content":false}"#
            .to_owned(),
        format!(
            r#"{{"at":0,"kind":"rest","method":"GET","route":"/applications/@me","request":null,"status":200,"response":{{"json":{}}}}}"#,
            APPLICATION.replace('\n', " ")
        ),
        format!(
            r#"{{"at":250,"kind":"gateway","shard":0,"frame":{{"op":0,"t":"MESSAGE_CREATE","s":1,"d":{}}}}}"#,
            message("1043456789012345605", "xxxxx").replace('\n', " ")
        ),
        format!(
            r#"{{"at":5250,"kind":"gateway","shard":0,"frame":{{"op":0,"t":"MESSAGE_CREATE","s":2,"d":{}}}}}"#,
            message("1043456789012345606", "xxx").replace('\n', " ")
        ),
    ];
    let recording = Recording::parse(&lines.join("\n")).unwrap();
    let replay = Replay::new(recording).tail(Duration::ZERO);
    let clock = Arc::new(replay.clock().clone());
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let builder = Client::builder(Token::new(TOKEN).unwrap()).on({
        let seen = Arc::clone(&seen);
        move |_: MessageCreate| {
            let (seen, clock) = (Arc::clone(&seen), Arc::clone(&clock));
            async move {
                seen.lock().unwrap().push(clock.wall().as_unix_millis());
                Ok(())
            }
        }
    });
    let report = replay.run(builder).await;
    report.assert_same_rest();
    assert_eq!(
        *seen.lock().unwrap(),
        [1_767_225_600_250, 1_767_225_605_250],
        "each event at its recorded time"
    );
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "the client stopped while starting: reading the application")]
async fn a_client_that_cannot_start_says_why() {
    let header =
        r#"{"format":"rda-recording","version":1,"started_at":1767225600000,"keep_content":false}"#;
    let recording = Recording::parse(header).unwrap();
    Replay::new(recording).run(bot("echo")).await;
}

#[tokio::test(start_paused = true)]
async fn a_call_to_an_unknown_route_is_listed_by_its_path() {
    let lines = [
        r#"{"format":"rda-recording","version":1,"started_at":1767225600000,"keep_content":false}"#
            .to_owned(),
        format!(
            r#"{{"at":0,"kind":"rest","method":"GET","route":"/applications/@me","request":null,"status":200,"response":{{"json":{}}}}}"#,
            APPLICATION.replace('\n', " ")
        ),
        format!(
            r#"{{"at":250,"kind":"gateway","shard":0,"frame":{{"op":0,"t":"MESSAGE_CREATE","s":1,"d":{}}}}}"#,
            message("1043456789012345605", "xxxxx").replace('\n', " ")
        ),
    ];
    let recording = Recording::parse(&lines.join("\n")).unwrap();
    let builder = Client::builder(Token::new(TOKEN).unwrap()).on(
        |_: MessageCreate, ctx: EventCtx| async move {
            let _ = ctx.http().raw(Method::Post, "/channels/7/new-thing").await;
            Ok(())
        },
    );
    let report = Replay::new(recording).run(builder).await;
    assert_eq!(report.calls().last().unwrap().path, "/channels/7/new-thing");
    let differences = report.differences();
    assert_eq!(differences.len(), 1, "{differences:#?}");
    assert_eq!(
        differences[0].to_string(),
        "+ POST /channels/7/new-thing (made now, not recorded) <no body>"
    );
}

#[tokio::test(start_paused = true)]
async fn an_invalidated_session_replays_as_a_new_session() {
    let ready = r#"{"v":10,"session_id":"s","resume_gateway_url":"wss://gateway.example","guilds":[],"user":{"id":"1","username":"bot","discriminator":"0","global_name":null,"avatar":null},"application":{"id":"1","flags":0},"shard":[0,1]}"#;
    let lines = [
        r#"{"format":"rda-recording","version":2,"started_at":1767225600000,"keep_content":false}"#
            .to_owned(),
        format!(
            r#"{{"at":0,"kind":"rest","method":"GET","route":"/applications/@me","request":null,"status":200,"response":{{"json":{}}}}}"#,
            APPLICATION.replace('\n', " ")
        ),
        format!(
            r#"{{"at":10,"kind":"gateway","shard":0,"frame":{{"op":0,"t":"READY","s":1,"d":{ready}}}}}"#
        ),
        format!(
            r#"{{"at":20,"kind":"gateway","shard":0,"frame":{{"op":0,"t":"MESSAGE_CREATE","s":2,"d":{}}}}}"#,
            message("1043456789012345605", "xxxxx").replace('\n', " ")
        ),
        r#"{"at":30,"kind":"gateway","shard":0,"frame":{"op":7,"d":null}}"#.to_owned(),
        r#"{"at":40,"kind":"gateway","shard":0,"frame":{"op":9,"d":false}}"#.to_owned(),
        format!(
            r#"{{"at":3000,"kind":"gateway","shard":0,"frame":{{"op":0,"t":"READY","s":1,"d":{ready}}}}}"#
        ),
        format!(
            r#"{{"at":3010,"kind":"gateway","shard":0,"frame":{{"op":0,"t":"MESSAGE_CREATE","s":2,"d":{}}}}}"#,
            message("1043456789012345606", "xxx").replace('\n', " ")
        ),
    ];
    let recording = Recording::parse(&lines.join("\n")).unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let builder = Client::builder(Token::new(TOKEN).unwrap()).on({
        let seen = Arc::clone(&seen);
        move |message: MessageCreate| {
            let seen = Arc::clone(&seen);
            async move {
                seen.lock().unwrap().push(message.id.get());
                Ok(())
            }
        }
    });
    let report = Replay::new(recording)
        .tail(Duration::ZERO)
        .run(builder)
        .await;
    assert_eq!(
        *seen.lock().unwrap(),
        [1_043_456_789_012_345_605, 1_043_456_789_012_345_606],
        "the event of the new session is handled although its seq starts over"
    );
    assert_eq!(report.sessions(0), 2);
    assert_eq!(report.sessions(1), 0);
    let signals: Vec<_> = report
        .signals()
        .iter()
        .map(rda::record::GatewayEntry::signal)
        .collect();
    assert_eq!(
        signals,
        [
            Some(GatewaySignal::Reconnect),
            Some(GatewaySignal::InvalidSession { resumable: false })
        ]
    );
}

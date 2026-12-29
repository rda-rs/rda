//! `rda::client::Client` end to end: a mock Discord for REST and a fake
//! gateway, from startup to a slash command answer and shutdown.

#![cfg(feature = "gateway")]

use std::sync::Arc;
use std::time::Duration;

use rda::client::Client;
use rda::event::EventErrorCtx;
use rda::interaction::command::Command as _;
use rda::interaction::ctx::Ctx;
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::FakeGateway;
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::sync::oneshot;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);
// The flags enable the (limited) Server Members intent, for member events.
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 32768,
    "flags_new": "32768", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;
const GUILD_COMMANDS: &str = "/applications/{application_id}/guilds/{guild_id}/commands";
const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";

/// Checks that the bot is alive
#[rda::command]
async fn ping(ctx: Ctx) -> rda::Result {
    ctx.reply("Pong!").await?;
    Ok(())
}

#[tokio::test]
async fn a_client_syncs_connects_answers_and_shuts_down() {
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
        MockResponse::json(200, r#"[{"id": "11", "type": 1, "name": "ping", "description": "Checks that the bot is alive"}]"#),
    );
    let bot_gateway = format!(
        r#"{{"url": "{}", "shards": 1, "session_start_limit":
            {{"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 1}}}}"#,
        gateway.url()
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, bot_gateway),
    );
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());

    let client = Client::builder(Token::new("test.token").unwrap())
        .commands(ping)
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    assert!(
        client.capabilities().is_none(),
        "nothing is read before the client runs"
    );
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("test.token").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn({
        let client = client.clone();
        async move {
            rda::__private::serve_client(&client, http, tracker, async {
                let _ = stopped.await;
            })
            .await
        }
    });

    let mut running = running;
    let mut connection = tokio::select! {
        accepted = timeout(LIMIT, gateway.accept()) => accepted.unwrap().unwrap(),
        result = &mut running => panic!(
            "the client stopped before connecting: {:?}",
            result.unwrap().err().map(|error| error.to_string())
        ),
    };
    connection.hello(45_000).await.unwrap();
    let identify = timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    assert!(identify.contains("test.token"));
    connection.ready("session-1", gateway.url()).await.unwrap();
    let put = discord.calls_to(Method::Put, GUILD_COMMANDS);
    assert_eq!(put.len(), 1, "synced to the dev guild in a debug build");
    let capabilities = client.capabilities().expect("read at startup");
    assert_eq!(capabilities.application_id.get(), 3);
    assert_eq!(
        client.command_ids().mention(&ping.spec(), None).unwrap(),
        "</ping:11>",
        "the IDs of the synced commands are kept for mentions"
    );

    let interaction = r#"{"id": "50", "application_id": "3", "type": 2, "token": "tok", "channel_id": "10",
        "version": 1, "user": {"id": "7", "username": "tester", "discriminator": "0"},
        "data": {"id": "11", "name": "ping", "type": 1}}"#;
    connection
        .dispatch("INTERACTION_CREATE", interaction)
        .await
        .unwrap();
    let clock = RealClock::new();
    timeout(LIMIT, async {
        while discord.calls_to(Method::Post, CALLBACK).is_empty() {
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the command is answered");
    let callback = &discord.calls_to(Method::Post, CALLBACK)[0];
    assert!(String::from_utf8_lossy(&callback.body).contains("Pong!"));

    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

fn message(id: u64, author: u64, content: &str) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "20", "guild_id": "30", "type": 0, "content": "{content}",
            "author": {{"id": "{author}", "username": "a", "discriminator": "0", "avatar": null, "global_name": null}},
            "mentions": [], "mention_roles": [], "attachments": [], "embeds": [], "pinned": false,
            "mention_everyone": false, "tts": false, "timestamp": "2026-01-02T03:04:05.678+00:00",
            "edited_timestamp": null, "flags": 0, "components": []}}"#
    )
}

#[tokio::test]
async fn event_handlers_get_gateway_events_but_not_own_messages() {
    use rda::event::{EventCtx, MessageCreate, Ready};
    use rda::interaction::ctx::State;

    struct Suffix(&'static str);
    use rda_model::gateway::Intents;

    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond_always(Method::Get, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(Method::Put, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    let bot_gateway = format!(
        r#"{{"url": "{}", "shards": 1, "session_start_limit":
            {{"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 1}}}}"#,
        gateway.url()
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, bot_gateway),
    );

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let ready_seen = seen.clone();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |ready: Ready| {
            let seen = ready_seen.clone();
            async move {
                let _ = seen.send(format!("ready as {}", ready.user.username));
                Ok(())
            }
        })
        .state(Suffix("!"))
        .on(
            move |message: MessageCreate, ctx: EventCtx, State(suffix): State<Suffix>| {
                let seen = seen.clone();
                async move {
                    let text = format!("{}{} on shard {}", message.content, suffix.0, ctx.shard());
                    let _ = seen.send(text);
                    Ok(())
                }
            },
        )
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    assert!(
        client
            .intents()
            .contains(Intents::GUILDS | Intents::GUILD_MESSAGES),
        "the handlers' intents are added"
    );
    let mut stream = client.events::<MessageCreate>();
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("test.token").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn({
        let client = client.clone();
        async move {
            rda::__private::serve_client(&client, http, tracker, async {
                let _ = stopped.await;
            })
            .await
        }
    });
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    let mut next = async || timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(next().await, "ready as bot");

    for (id, author, content) in [(100, 40, "hello"), (101, 1, "own"), (102, 41, "again")] {
        connection
            .dispatch("MESSAGE_CREATE", &message(id, author, content))
            .await
            .unwrap();
    }
    // One channel: the handlers run in order, so "own" was skipped.
    assert_eq!(next().await, "hello! on shard 0");
    assert_eq!(next().await, "again! on shard 0");
    let streamed = timeout(LIMIT, stream.next()).await.unwrap().unwrap();
    assert_eq!(&*streamed.content, "hello", "streams see events too");
    let streamed = timeout(LIMIT, stream.next()).await.unwrap().unwrap();
    assert_eq!(
        &*streamed.content, "again",
        "but not the bot's own messages"
    );

    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
    assert!(
        stream.next().await.is_none(),
        "the stream ends with the client"
    );
}

/// A mock Discord and fake gateway with `client` connected and ready;
/// returns the connection, the running client and its stop switch.
async fn connected(
    client: &Client,
) -> (
    rda_test::gateway::Connection,
    tokio::task::JoinHandle<rda::Result>,
    oneshot::Sender<()>,
    FakeGateway,
    MockDiscord,
) {
    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    discord.respond_always(Method::Get, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    discord.respond_always(Method::Put, GUILD_COMMANDS, MockResponse::json(200, "[]"));
    let bot_gateway = format!(
        r#"{{"url": "{}", "shards": 1, "session_start_limit":
            {{"total": 1000, "remaining": 999, "reset_after": 0, "max_concurrency": 1}}}}"#,
        gateway.url()
    );
    discord.respond_always(
        Method::Get,
        "/gateway/bot",
        MockResponse::json(200, bot_gateway),
    );
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("test.token").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let (stop, stopped) = oneshot::channel::<()>();
    let running = tokio::spawn({
        let client = client.clone();
        async move {
            rda::__private::serve_client(&client, http, tracker, async {
                let _ = stopped.await;
            })
            .await
        }
    });
    let mut connection = timeout(LIMIT, gateway.accept()).await.unwrap().unwrap();
    connection.hello(45_000).await.unwrap();
    timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    connection.ready("session-1", gateway.url()).await.unwrap();
    (connection, running, stop, gateway, discord)
}

#[tokio::test]
async fn a_handler_can_wait_for_the_next_message_of_its_channel() {
    use rda::event::{EventCtx, MessageCreate};
    use rda_base::time::secs;

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |message: MessageCreate, ctx: EventCtx| {
            let seen = seen.clone();
            async move {
                if &*message.content != "start" {
                    return Ok(());
                }
                let author = message.author.id;
                // Registered here, before the answer can arrive.
                let wait = ctx
                    .wait_for(move |next: &MessageCreate| next.author.id == author)
                    .timeout(secs(5));
                let _ = seen.send("waiting".to_owned());
                let answer = wait.await?;
                let _ = seen
                    .send(answer.map_or("timed out".to_owned(), |next| next.content.to_string()));
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    connection
        .dispatch("MESSAGE_CREATE", &message(100, 40, "start"))
        .await
        .unwrap();
    let waiting = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(waiting, "waiting");
    for (id, author, content) in [(101, 41, "other user"), (102, 40, "blue")] {
        connection
            .dispatch("MESSAGE_CREATE", &message(id, author, content))
            .await
            .unwrap();
    }
    // Same channel: without waits fed before the lanes this would hang.
    let answer = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(answer, "blue");

    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

/// A client whose handlers may work for 300 ms, and what they told.
fn telling_client(
    build: impl FnOnce(
        rda::client::ClientBuilder,
        tokio::sync::mpsc::UnboundedSender<String>,
    ) -> rda::client::ClientBuilder,
) -> (Client, tokio::sync::mpsc::UnboundedReceiver<String>) {
    let (tell, told) = tokio::sync::mpsc::unbounded_channel::<String>();
    let errors = tell.clone();
    let builder = Client::builder(Token::new("test.token").unwrap())
        .event_handler_timeout(Duration::from_millis(300))
        .on_event_error(move |failed: EventErrorCtx| {
            let _ = errors.send(format!("{}: {:?}", failed.event(), failed.error().kind()));
            async { Ok(()) }
        })
        .dev_guild(GuildId::new(5).unwrap());
    (build(builder, tell).build().unwrap(), told)
}

async fn next(told: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> String {
    timeout(LIMIT, told.recv()).await.unwrap().unwrap()
}

async fn stopped(running: tokio::task::JoinHandle<rda::Result>, stop: oneshot::Sender<()>) {
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn a_handler_that_hangs_or_panics_is_reported_and_the_others_run() {
    use rda::event::MessageCreate;

    let (client, mut told) = telling_client(|builder, tell| {
        builder
            .on(async |_: MessageCreate| {
                std::future::pending::<()>().await;
                Ok(())
            })
            .on(async |message: MessageCreate| -> rda::Result {
                panic!("a bug with {}", message.content);
            })
            .on(move |message: MessageCreate| {
                let _ = tell.send(format!("third handler: {}", message.content));
                async { Ok(()) }
            })
    });
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    connection
        .dispatch("MESSAGE_CREATE", &message(100, 40, "hello"))
        .await
        .unwrap();
    assert_eq!(
        next(&mut told).await,
        "MESSAGE_CREATE: HandlerTimeout { limit: 300ms }"
    );
    assert_eq!(next(&mut told).await, "MESSAGE_CREATE: Internal");
    assert_eq!(next(&mut told).await, "third handler: hello");
    stopped(running, stop).await;
}

#[tokio::test]
async fn a_handler_that_waits_holds_up_nothing_and_has_no_time_limit() {
    use rda::event::{EventCtx, MessageCreate};
    use rda_base::time::secs;

    let (client, mut told) = telling_client(|builder, tell| {
        let second = tell.clone();
        builder
            .on(move |message: MessageCreate, ctx: EventCtx| {
                let tell = tell.clone();
                async move {
                    if &*message.content != "start" {
                        return Ok(());
                    }
                    let answer = ctx
                        .wait_for(|next: &MessageCreate| &*next.content == "answer")
                        .timeout(secs(60))
                        .await?;
                    let _ = tell.send(format!("got it: {}", answer.is_some()));
                    Ok(())
                }
            })
            .on(move |message: MessageCreate| {
                let _ = second.send(format!("second handler: {}", message.content));
                async { Ok(()) }
            })
    });
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    for (id, text) in [(100, "start"), (101, "other")] {
        connection
            .dispatch("MESSAGE_CREATE", &message(id, 40, text))
            .await
            .unwrap();
    }
    // The other handler of the same event, and the next event of the same
    // channel, both run during the wait.
    assert_eq!(next(&mut told).await, "second handler: start");
    assert_eq!(next(&mut told).await, "second handler: other");
    // Longer than a handler may work.
    RealClock::new().sleep(Duration::from_millis(700)).await;
    assert!(told.try_recv().is_err(), "nothing was reported");
    connection
        .dispatch("MESSAGE_CREATE", &message(102, 40, "answer"))
        .await
        .unwrap();
    let mut rest = [next(&mut told).await, next(&mut told).await];
    rest.sort();
    assert_eq!(rest, ["got it: true", "second handler: answer"]);
    stopped(running, stop).await;
}

#[tokio::test]
async fn shutdown_waits_for_handlers_as_long_as_the_client_says() {
    use rda::event::MessageCreate;

    let grace = Duration::from_millis(100);
    let (client, mut told) = telling_client(|builder, tell| {
        builder
            .shutdown_grace(grace)
            .event_handler_timeout(Duration::from_secs(60))
            .on(move |_: MessageCreate| {
                let _ = tell.send("started".to_owned());
                async {
                    std::future::pending::<()>().await;
                    Ok(())
                }
            })
    });
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    connection
        .dispatch("MESSAGE_CREATE", &message(100, 40, "hello"))
        .await
        .unwrap();
    assert_eq!(next(&mut told).await, "started");
    stop.send(()).unwrap();
    // Well before the ten seconds without the setting.
    let result = timeout(Duration::from_secs(5), running)
        .await
        .unwrap()
        .unwrap();
    let error = result.unwrap_err().to_string();
    assert!(error.contains("still running 100ms"), "{error}");
}

#[tokio::test]
async fn a_handler_that_waits_when_the_client_stops_does_not_go_on() {
    use rda::event::{EventCtx, MessageCreate};
    use rda_base::time::secs;

    let (client, mut told) = telling_client(|builder, tell| {
        builder.on(move |_: MessageCreate, ctx: EventCtx| {
            let tell = tell.clone();
            async move {
                let wait = ctx.wait_for(|_: &MessageCreate| false).timeout(secs(60));
                let _ = tell.send("asked".to_owned());
                let answer = wait.await;
                let _ = tell.send(format!("went on: {answer:?}"));
                Ok(())
            }
        })
    });
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    connection
        .dispatch("MESSAGE_CREATE", &message(100, 40, "start"))
        .await
        .unwrap();
    assert_eq!(next(&mut told).await, "asked");
    stopped(running, stop).await;
    drop(client);
    assert_eq!(told.recv().await, None, "the handler was dropped");
}

#[tokio::test]
async fn waits_skip_the_bots_own_messages_but_its_polls_end() {
    use rda::event::{EventCtx, MessageCreate, PollEnded};
    use rda_base::time::secs;

    let (client, mut told) = telling_client(|builder, tell| {
        let polls = tell.clone();
        builder
            .on(move |message: MessageCreate, ctx: EventCtx| {
                let tell = tell.clone();
                async move {
                    if &*message.content == "start" {
                        let channel = message.channel_id;
                        let wait = ctx
                            .wait_for(move |next: &MessageCreate| next.channel_id == channel)
                            .timeout(secs(60));
                        let _ = tell.send("asked".to_owned());
                        let answer = wait.await?;
                        let _ = tell.send(answer.map_or_else(String::new, |answer| {
                            format!("answer: {}", answer.content)
                        }));
                    }
                    Ok(())
                }
            })
            .on(move |ended: PollEnded, ctx: EventCtx| {
                let polls = polls.clone();
                async move {
                    assert_eq!(ctx.bot_user_id().map(|id| id.get()), Some(1));
                    let poll = ended.fetch_poll(&ctx).await?;
                    let _ = polls.send(format!("poll {}: {}", poll.id, ended.question));
                    Ok(())
                }
            })
    });
    let mut polls = client.events::<PollEnded>();
    let (mut connection, running, stop, _gateway, discord) = connected(&client).await;
    discord.respond(
        Method::Get,
        "/channels/{channel_id}/messages/{message_id}",
        MockResponse::json(200, message(50, 1, "").to_string()),
    );
    connection
        .dispatch("MESSAGE_CREATE", &message(100, 40, "start"))
        .await
        .unwrap();
    assert_eq!(next(&mut told).await, "asked");
    // The bot is user 1.
    connection
        .dispatch("MESSAGE_CREATE", &message(101, 1, "What is your name?"))
        .await
        .unwrap();
    // discord: developers/resources/message.mdx, "Poll result messages":
    // "The author will be the same as the author of the poll".
    let result = r#"{"id": "60", "channel_id": "21", "guild_id": "30", "type": 46,
        "author": {"id": "1", "username": "bot", "discriminator": "0"}, "content": "",
        "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null, "tts": false,
        "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
        "pinned": false, "flags": 0, "components": [],
        "message_reference": {"type": 0, "message_id": "50", "channel_id": "21"},
        "embeds": [{"type": "poll_result", "fields": [
            {"name": "poll_question_text", "value": "Lunch?", "inline": false},
            {"name": "victor_answer_votes", "value": "3", "inline": false},
            {"name": "total_votes", "value": "6", "inline": false}]}]}"#;
    connection.dispatch("MESSAGE_CREATE", result).await.unwrap();
    assert_eq!(next(&mut told).await, "poll 50: Lunch?");
    let streamed = timeout(LIMIT, polls.next()).await.unwrap().unwrap();
    assert_eq!(streamed.question, "Lunch?");
    connection
        .dispatch("MESSAGE_CREATE", &message(102, 40, "Anna"))
        .await
        .unwrap();
    assert_eq!(next(&mut told).await, "answer: Anna");
    stopped(running, stop).await;
}

#[tokio::test]
async fn a_task_waits_until_the_client_is_ready() {
    use rda::tasks::{TaskCtx, TaskOptions, Tasks};
    use rda::time::mins;

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<bool>();
    let started = Arc::new(tokio::sync::Notify::new());
    let starting = Arc::clone(&started);
    let count = move |ctx: TaskCtx| {
        let (starting, seen) = (Arc::clone(&starting), seen.clone());
        async move {
            starting.notify_one();
            ctx.ready().await?;
            let ready = ctx
                .shards()
                .iter()
                .all(|shard| shard.readiness == rda::health::ShardReadiness::Ready);
            let _ = seen.send(ready && !ctx.shards().is_empty());
            Ok(())
        }
    };
    let client = Client::builder(Token::new("test.token").unwrap())
        .tasks(Tasks::new().add("count", TaskOptions::every(mins(5)), count))
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (_connection, running, stop, _gateway, _discord) = connected(&client).await;
    timeout(LIMIT, started.notified()).await.unwrap();
    assert!(timeout(LIMIT, received.recv()).await.unwrap().unwrap());
    stopped(running, stop).await;
}

#[tokio::test]
async fn handlers_read_the_cache_the_client_fills() {
    use rda::cache::Cache;
    use rda::event::MessageCreate;

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<Option<u64>>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |_message: MessageCreate, cache: Arc<Cache>| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(cache.current_user_id().map(|id| id.get()));
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    assert!(client.cache().is_some(), "the cache is on by default");
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    connection
        .dispatch("MESSAGE_CREATE", &message(100, 40, "hello"))
        .await
        .unwrap();
    let current = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(
        current,
        Some(1),
        "READY filled the cache before the message"
    );
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );

    let without = Client::builder(Token::new("test.token").unwrap())
        .without_cache()
        .build()
        .unwrap();
    assert!(without.cache().is_none());
}

#[tokio::test]
async fn preflight_reaches_handler_contexts_unless_turned_off() {
    use rda::event::{EventCtx, MessageCreate};
    use rda::ext::AsHttp as _;

    for on in [false, true] {
        let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<bool>();
        let mut builder = Client::builder(Token::new("test.token").unwrap());
        if !on {
            builder = builder.without_preflight();
        }
        let client = builder
            .on(move |_message: MessageCreate, ctx: EventCtx| {
                let seen = seen.clone();
                async move {
                    let _ = seen.send(ctx.preflighter().is_some());
                    Ok(())
                }
            })
            .dev_guild(GuildId::new(5).unwrap())
            .build()
            .unwrap();
        let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
        connection
            .dispatch("MESSAGE_CREATE", &message(100, 40, "hello"))
            .await
            .unwrap();
        let has = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
        assert_eq!(has, on);
        stop.send(()).unwrap();
        let result = timeout(LIMIT, running).await.unwrap().unwrap();
        assert!(result.is_ok());
    }
}

#[tokio::test]
async fn hidden_and_revealed_channels_replace_the_channel_update() {
    use rda::event::{ChannelHidden, ChannelRevealed, ChannelUpdate};

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (hidden, revealed, updated) = (seen.clone(), seen.clone(), seen);
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |event: ChannelHidden| {
            let hidden = hidden.clone();
            async move {
                let _ = hidden.send(format!("hidden {}", event.id.get()));
                Ok(())
            }
        })
        .on(move |event: ChannelRevealed| {
            let revealed = revealed.clone();
            async move {
                let _ = revealed.send(format!("revealed {}", event.channel.name));
                Ok(())
            }
        })
        .on(move |_event: ChannelUpdate| {
            let updated = updated.clone();
            async move {
                let _ = updated.send("updated".to_owned());
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    for (kind, data) in [
        ("GUILD_CREATE", r#"{"id":"1","unavailable":true}"#),
        (
            "CHANNEL_UPDATE",
            r#"{"id":"2","guild_id":"1","type":0,"name":"","position":0,"flags":131072}"#,
        ),
        (
            "CHANNEL_UPDATE",
            r#"{"id":"2","guild_id":"1","type":0,"name":"general","position":0,"flags":0}"#,
        ),
    ] {
        connection.dispatch(kind, data).await.unwrap();
    }
    let mut events = Vec::new();
    for _ in 0..2 {
        events.push(timeout(LIMIT, received.recv()).await.unwrap().unwrap());
    }
    assert_eq!(events, ["hidden 2", "revealed general"]);
    assert!(received.try_recv().is_err(), "no plain ChannelUpdate");
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn messages_reply_in_their_channel_without_pinging() {
    use rda::event::MessageCreate;

    let (sent, mut replied) = tokio::sync::mpsc::unbounded_channel::<u64>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |message: MessageCreate| {
            let sent = sent.clone();
            async move {
                if &*message.content == "!ping" {
                    let again = rda::builders::component::Button::primary("Again", "again");
                    let reply = message
                        .reply("Pong!")
                        .component(rda::builders::component::Component::row([again]))
                        .await?;
                    let _ = sent.send(reply.id.get());
                }
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, discord) = connected(&client).await;
    discord.respond_always(
        Method::Post,
        "/channels/{channel_id}/messages",
        MockResponse::json(200, message(900, 1, "Pong!")),
    );
    connection
        .dispatch("MESSAGE_CREATE", &message(100, 40, "!ping"))
        .await
        .unwrap();
    assert_eq!(timeout(LIMIT, replied.recv()).await.unwrap(), Some(900));
    let sent = discord.sent_messages();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].channel_id, Some(ChannelId::new(20).unwrap()));
    assert_eq!(sent[0].content.as_deref(), Some("Pong!"));
    assert_eq!(sent[0].custom_ids(), ["again"]);
    assert_eq!(sent[0].body["message_reference"]["message_id"], "100");
    assert_eq!(
        sent[0].body["allowed_mentions"],
        serde_json::json!({"parse": []})
    );
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn unknown_dispatches_reach_their_handler_and_errors_name_the_event() {
    use rda::event::UnknownEvent;

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let errors = seen.clone();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |event: UnknownEvent| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(format!("{} {}", event.name(), event.data()));
                Err(rda::Error::internal("handler failed"))
            }
        })
        .on_event_error(move |failed: EventErrorCtx| {
            let _ = errors.send(format!("error in {}", failed.event()));
            async { Ok(()) }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    connection
        .dispatch("NEW_THING_CREATE", r#"{"id":"1"}"#)
        .await
        .unwrap();
    let mut next = async || timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(next().await, r#"NEW_THING_CREATE {"id":"1"}"#);
    assert_eq!(next().await, "error in NEW_THING_CREATE");
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn streams_of_unknown_dispatches_receive_them() {
    use rda::event::UnknownEvent;

    // No handler for the event: only the stream listens.
    let client = Client::builder(Token::new("test.token").unwrap())
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let mut unknown = client.events::<UnknownEvent>();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    connection
        .dispatch("NEW_THING_CREATE", r#"{"id":"1"}"#)
        .await
        .unwrap();
    let event = timeout(LIMIT, unknown.next())
        .await
        .expect("the stream receives the unknown dispatch")
        .expect("the stream is open");
    assert_eq!(event.name(), "NEW_THING_CREATE");
    assert_eq!(event.data(), r#"{"id":"1"}"#);
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn events_that_fail_to_parse_are_delivered_and_counted() {
    use rda::event::{EventParseError, MessageCreate};

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |failed: EventParseError| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(format!("{} {}", failed.name(), failed.raw()));
                Ok(())
            }
        })
        .listen::<MessageCreate>()
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let mut stream = client.events::<EventParseError>();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    assert_eq!(client.parse_failures(), 0);
    // A known event with an unusable ID.
    connection
        .dispatch("MESSAGE_CREATE", r#"{"id":"not a snowflake"}"#)
        .await
        .unwrap();
    let handled = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert!(
        handled.starts_with("MESSAGE_CREATE ") && handled.contains("not a snowflake"),
        "{handled}"
    );
    let streamed = timeout(LIMIT, stream.next()).await.unwrap().unwrap();
    assert_eq!(
        streamed.kind(),
        rda_model::gateway::EventKind::MessageCreate
    );
    assert!(!streamed.error().is_empty());
    assert_eq!(client.parse_failures(), 1);
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn messages_over_the_limit_reach_oversized_handlers_and_streams() {
    use rda::event::{MessageCreate, OversizedEvent};

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let errors = seen.clone();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |dropped: OversizedEvent| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(format!(
                    "{:?} {:?} {}",
                    dropped.name(),
                    dropped.guild_id().map(|id| id.get()),
                    dropped.bytes() > rda_gateway::shard::task::DEFAULT_MAX_MESSAGE,
                ));
                Err(rda::Error::internal("handler failed"))
            }
        })
        .on_event_error(move |failed: EventErrorCtx| {
            let _ = errors.send(format!("error in {}", failed.event()));
            async { Ok(()) }
        })
        .listen::<MessageCreate>()
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let mut stream = client.events::<OversizedEvent>();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    // A guild larger than the default limit; the shard reads its name and
    // ID, then drops it.
    let padding = "a".repeat(rda_gateway::shard::task::DEFAULT_MAX_MESSAGE);
    connection
        .dispatch(
            "GUILD_CREATE",
            &format!(r#"{{"id":"7","padding":"{padding}"}}"#),
        )
        .await
        .unwrap();
    drop(padding);
    let mut next = async || timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(next().await, r#"Some("GUILD_CREATE") Some(7) true"#);
    assert_eq!(next().await, "error in GUILD_CREATE");
    let streamed = timeout(LIMIT, stream.next()).await.unwrap().unwrap();
    assert_eq!(
        streamed.kind(),
        Some(rda_model::gateway::EventKind::GuildCreate)
    );
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn a_handler_can_collect_several_messages() {
    use rda::event::{EventCtx, MessageCreate};
    use rda_base::time::secs;

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |message: MessageCreate, ctx: EventCtx| {
            let seen = seen.clone();
            async move {
                if &*message.content != "vote" {
                    return Ok(());
                }
                let votes = ctx
                    .collect(|next: &MessageCreate| next.content.starts_with("option"))
                    .max(2)
                    .idle(secs(5))
                    .timeout(secs(30));
                let _ = seen.send("collecting".to_owned());
                let votes = votes.await?;
                let contents: Vec<_> = votes.iter().map(|vote| vote.content.to_string()).collect();
                let _ = seen.send(contents.join(","));
                // The same, one at a time.
                let mut stream = ctx
                    .collect(|next: &MessageCreate| next.content.starts_with("again"))
                    .max(1)
                    .stream()?;
                let _ = seen.send("streaming".to_owned());
                while let Some(next) = stream.next().await {
                    let _ = seen.send(next.content.to_string());
                }
                let _ = seen.send("stream ended".to_owned());
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    connection
        .dispatch("MESSAGE_CREATE", &message(100, 40, "vote"))
        .await
        .unwrap();
    let mut next = async || timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(next().await, "collecting");
    for (id, content) in [
        (101, "option a"),
        (102, "chatter"),
        (103, "option b"),
        (104, "option c"),
    ] {
        connection
            .dispatch("MESSAGE_CREATE", &message(id, 41, content))
            .await
            .unwrap();
    }
    assert_eq!(next().await, "option a,option b");
    assert_eq!(next().await, "streaming");
    for (id, content) in [(105, "again 1"), (106, "again 2")] {
        connection
            .dispatch("MESSAGE_CREATE", &message(id, 41, content))
            .await
            .unwrap();
    }
    assert_eq!(next().await, "again 1");
    assert_eq!(next().await, "stream ended", "max(1) ends the stream");
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn ids_send_to_channels_and_open_dms() {
    use rda::prelude::*;

    let (sent, mut done) = tokio::sync::mpsc::unbounded_channel::<()>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |message: MessageCreate, ctx: EventCtx| {
            let sent = sent.clone();
            async move {
                ChannelId::new(21).unwrap().send(&ctx, "Logged").await?;
                message.author.id.send(&ctx, "Welcome!").await?;
                let _ = sent.send(());
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, discord) = connected(&client).await;
    discord.respond_always(
        Method::Post,
        "/channels/{channel_id}/messages",
        MockResponse::json(200, message(900, 1, "sent")),
    );
    discord.respond_always(
        Method::Post,
        "/users/@me/channels",
        MockResponse::json(
            200,
            r#"{"id":"77","type":1,"flags":0,"last_message_id":null,"recipients":[]}"#,
        ),
    );
    connection
        .dispatch("MESSAGE_CREATE", &message(100, 40, "hi"))
        .await
        .unwrap();
    timeout(LIMIT, done.recv()).await.unwrap().unwrap();
    let dm: serde_json::Value =
        serde_json::from_slice(&discord.calls_to(Method::Post, "/users/@me/channels")[0].body)
            .unwrap();
    assert_eq!(dm["recipient_id"], "40");
    let paths: Vec<_> = discord
        .calls_to(Method::Post, "/channels/{channel_id}/messages")
        .into_iter()
        .map(|call| call.path_and_query)
        .collect();
    assert!(paths[0].ends_with("/channels/21/messages"), "{paths:?}");
    assert!(paths[1].ends_with("/channels/77/messages"), "{paths:?}");
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn update_handlers_get_the_old_value_from_the_cache() {
    use rda::event::ChannelUpdate;

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |update: ChannelUpdate| {
            let seen = seen.clone();
            async move {
                let old = update.old.as_ref().map(|old| old.name.to_string());
                let _ = seen.send(format!("{old:?}"));
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    let channel = |name: &str| {
        format!(r#"{{"id":"2","guild_id":"1","type":0,"name":"{name}","position":0,"flags":0}}"#)
    };
    for (kind, data) in [
        (
            "GUILD_CREATE",
            r#"{"id":"1","unavailable":true}"#.to_owned(),
        ),
        ("CHANNEL_CREATE", channel("first")),
        ("CHANNEL_UPDATE", channel("second")),
        ("CHANNEL_UPDATE", channel("third")),
    ] {
        connection.dispatch(kind, &data).await.unwrap();
    }
    let mut next = async || timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(next().await, r#"Some("first")"#);
    assert_eq!(next().await, r#"Some("second")"#);
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn messages_can_be_reacted_to_edited_and_deleted() {
    use rda::prelude::*;

    let (sent, mut done) = tokio::sync::mpsc::unbounded_channel::<()>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |message: MessageCreate, ctx: EventCtx| {
            let sent = sent.clone();
            async move {
                message.react(&ctx, "👍").await?;
                let notice = message.channel_id.send(&ctx, "Working").await?;
                notice.edit(&ctx, "Done").await?;
                notice.delete(&ctx).await?;
                message.delete(&ctx).await?;
                let _ = sent.send(());
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, discord) = connected(&client).await;
    let reaction = "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}/@me";
    let one = "/channels/{channel_id}/messages/{message_id}";
    discord.respond_always(Method::Put, reaction, MockResponse::no_content());
    discord.respond_always(
        Method::Post,
        "/channels/{channel_id}/messages",
        MockResponse::json(200, message(900, 1, "Working")),
    );
    discord.respond_always(
        Method::Patch,
        one,
        MockResponse::json(200, message(900, 1, "Done")),
    );
    discord.respond_always(Method::Delete, one, MockResponse::no_content());
    connection
        .dispatch("MESSAGE_CREATE", &message(100, 40, "hi"))
        .await
        .unwrap();
    timeout(LIMIT, done.recv()).await.unwrap().unwrap();
    let path = |method, template| {
        discord
            .calls_to(method, template)
            .into_iter()
            .map(|call| call.path_and_query)
            .collect::<Vec<_>>()
    };
    let reacted = path(Method::Put, reaction);
    assert!(
        reacted[0].ends_with("/channels/20/messages/100/reactions/%F0%9F%91%8D/@me"),
        "{reacted:?}"
    );
    let edited = discord.calls_to(Method::Patch, one);
    assert!(
        edited[0]
            .path_and_query
            .ends_with("/channels/20/messages/900")
    );
    let body: serde_json::Value = serde_json::from_slice(&edited[0].body).unwrap();
    assert_eq!(body["content"], "Done");
    let deleted = path(Method::Delete, one);
    assert!(
        deleted[0].ends_with("/messages/900") && deleted[1].ends_with("/messages/100"),
        "{deleted:?}"
    );
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn messages_carry_files_as_multipart() {
    use rda::builders::upload::Upload;
    use rda::prelude::*;

    let (sent, mut done) = tokio::sync::mpsc::unbounded_channel::<()>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |message: MessageCreate| {
            let sent = sent.clone();
            async move {
                let log = Upload::bytes("report.txt", "all green").description("The report");
                message
                    .reply(Reply::new().content("Here it is").file(log))
                    .await?;
                let _ = sent.send(());
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, discord) = connected(&client).await;
    discord.respond_always(
        Method::Post,
        "/channels/{channel_id}/messages",
        MockResponse::json(200, message(900, 1, "Here it is")),
    );
    connection
        .dispatch("MESSAGE_CREATE", &message(100, 40, "report"))
        .await
        .unwrap();
    timeout(LIMIT, done.recv()).await.unwrap().unwrap();
    let call = discord
        .calls_to(Method::Post, "/channels/{channel_id}/messages")
        .remove(0);
    let content_type = call.headers["content-type"].to_str().unwrap();
    assert!(
        content_type.starts_with("multipart/form-data; boundary="),
        "{content_type}"
    );
    let body = String::from_utf8(call.body.to_vec()).unwrap();
    assert!(body.contains(r#"name="payload_json""#));
    assert!(
        body.contains(
            r#""attachments":[{"description":"The report","filename":"report.txt","id":0}]"#
        ),
        "{body}"
    );
    assert!(body.contains(r#""message_reference":{"#));
    assert!(body.contains("name=\"files[0]\"; filename=\"report.txt\"\r\nContent-Type: application/octet-stream\r\n\r\nall green\r\n"));
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn message_helpers_pin_crosspost_clear_and_bulk_delete() {
    use rda::prelude::*;

    let (sent, mut done) = tokio::sync::mpsc::unbounded_channel::<()>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |_: MessageCreate, ctx: EventCtx| {
            let sent = sent.clone();
            async move {
                let notice = ChannelId::new(20).unwrap().send(&ctx, "News").await?;
                notice.pin(&ctx).await?;
                notice.unpin(&ctx).await?;
                notice.crosspost(&ctx).await?;
                notice.unreact(&ctx, "👍").await?;
                notice.clear_reaction(&ctx, "party:42").await?;
                notice.clear_reactions(&ctx).await?;
                notice.create_thread(&ctx, "Discussion").await?;
                notice.suppress_embeds(&ctx, true).await?;
                let ids = (1..=102).chain([5]).map(|id| MessageId::new(id).unwrap());
                ChannelId::new(20).unwrap().bulk_delete(&ctx, ids).await?;
                let _ = sent.send(());
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, discord) = connected(&client).await;
    let pin = "/channels/{channel_id}/messages/pins/{message_id}";
    let own = "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}/@me";
    let all = "/channels/{channel_id}/messages/{message_id}/reactions";
    let by_emoji = "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}";
    let crosspost = "/channels/{channel_id}/messages/{message_id}/crosspost";
    let bulk = "/channels/{channel_id}/messages/bulk-delete";
    let one = "/channels/{channel_id}/messages/{message_id}";
    discord.respond_always(
        Method::Post,
        "/channels/{channel_id}/messages",
        MockResponse::json(200, message(900, 1, "News")),
    );
    discord.respond_always(Method::Put, pin, MockResponse::no_content());
    discord.respond_always(Method::Delete, pin, MockResponse::no_content());
    discord.respond_always(
        Method::Post,
        crosspost,
        MockResponse::json(200, message(900, 1, "News")),
    );
    discord.respond_always(Method::Delete, own, MockResponse::no_content());
    discord.respond_always(Method::Delete, all, MockResponse::no_content());
    discord.respond_always(Method::Delete, by_emoji, MockResponse::no_content());
    discord.respond_always(Method::Post, bulk, MockResponse::no_content());
    let thread = "/channels/{channel_id}/messages/{message_id}/threads";
    discord.respond_always(
        Method::Post,
        thread,
        MockResponse::json(
            201,
            serde_json::json!({
                "id": "950", "type": 11, "guild_id": "5", "parent_id": "20",
                "name": "Discussion", "owner_id": "1",
                "thread_metadata": {
                    "archived": false, "auto_archive_duration": 1440,
                    "archive_timestamp": "2026-01-01T00:00:00.000000+00:00", "locked": false
                }
            })
            .to_string(),
        ),
    );
    discord.respond_always(
        Method::Patch,
        one,
        MockResponse::json(200, message(900, 1, "News")),
    );
    discord.respond_always(Method::Delete, one, MockResponse::no_content());
    connection
        .dispatch("MESSAGE_CREATE", &message(100, 40, "hi"))
        .await
        .unwrap();
    timeout(LIMIT, done.recv()).await.unwrap().unwrap();
    for (method, template) in [
        (Method::Put, pin),
        (Method::Delete, pin),
        (Method::Post, crosspost),
        (Method::Delete, own),
        (Method::Delete, all),
        (Method::Delete, by_emoji),
    ] {
        assert_eq!(discord.calls_to(method, template).len(), 1, "{template}");
    }
    let batches = discord.calls_to(Method::Post, bulk);
    assert_eq!(batches.len(), 2, "102 unique IDs make two requests");
    let first: serde_json::Value = serde_json::from_slice(&batches[0].body).unwrap();
    assert_eq!(first["messages"].as_array().unwrap().len(), 100);
    let second: serde_json::Value = serde_json::from_slice(&batches[1].body).unwrap();
    assert_eq!(second["messages"], serde_json::json!(["101", "102"]));
    assert!(discord.calls_to(Method::Delete, one).is_empty());
    let cleared = &discord.calls_to(Method::Delete, by_emoji)[0];
    assert!(
        cleared.path_and_query.ends_with("/reactions/party%3A42"),
        "{}",
        cleared.path_and_query
    );
    let started: serde_json::Value =
        serde_json::from_slice(&discord.calls_to(Method::Post, thread)[0].body).unwrap();
    assert_eq!(started["name"], "Discussion");
    let edited: serde_json::Value =
        serde_json::from_slice(&discord.calls_to(Method::Patch, one)[0].body).unwrap();
    assert_eq!(edited, serde_json::json!({"flags": 4}));
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn event_middleware_run_in_order_and_can_stop_an_event() {
    use rda::event::{AnyEvent, EventCtx, MessageCreate};
    use rda::middleware::{self, Next, point};
    use rda_model::gateway::DispatchEvent;

    fn text(event: &AnyEvent) -> String {
        match &**event {
            DispatchEvent::MessageCreate(message) => message.content.to_string(),
            other => other.kind().name().to_owned(),
        }
    }

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let (first, second, errors) = (seen.clone(), seen.clone(), seen.clone());
    let client = Client::builder(Token::new("test.token").unwrap())
        .middleware(middleware::event(
            move |event: AnyEvent, ctx: EventCtx, next: Next<point::Event>| {
                let _ = first.send(format!("first {}", text(&event)));
                next.run((event, ctx))
            },
        ))
        .middleware(middleware::event(
            move |event: AnyEvent, ctx: EventCtx, next: Next<point::Event>| {
                let second = second.clone();
                async move {
                    match text(&event).as_str() {
                        "skip" => return Ok(()),
                        "blocked" => return Err(rda::Error::internal("blocked")),
                        other => {
                            let _ = second.send(format!("second {other}"));
                        }
                    }
                    next.run((event, ctx)).await
                }
            },
        ))
        .on(move |message: MessageCreate| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(format!("handler {}", message.content));
                Ok(())
            }
        })
        .on_event_error(move |failed: EventErrorCtx| {
            let _ = errors.send(format!("error in {}", failed.event()));
            async { Ok(()) }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    for (id, content) in [
        (100, "hello"),
        (101, "skip"),
        (102, "blocked"),
        (103, "again"),
    ] {
        connection
            .dispatch("MESSAGE_CREATE", &message(id, 40, content))
            .await
            .unwrap();
    }
    let mut next = async || timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    // READY has no handler, so no middleware ran for it; the messages of
    // one channel are handled in order.
    for expected in [
        "first hello",
        "second hello",
        "handler hello",
        "first skip",
        "first blocked",
        "error in MESSAGE_CREATE",
        "first again",
        "second again",
        "handler again",
    ] {
        assert_eq!(next().await, expected);
    }
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn ignore_bots_skips_messages_from_bots() {
    use rda::event::MessageCreate;
    use rda::middleware::IgnoreBots;

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .middleware(IgnoreBots)
        .on(move |message: MessageCreate| {
            let seen = seen.clone();
            async move {
                let _ = seen.send(message.content.to_string());
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    let from_bot =
        message(100, 41, "beep").replace(r#""username": "a","#, r#""username": "a", "bot": true,"#);
    connection
        .dispatch("MESSAGE_CREATE", &from_bot)
        .await
        .unwrap();
    connection
        .dispatch("MESSAGE_CREATE", &message(101, 40, "hello"))
        .await
        .unwrap();
    // Same channel, so in order: the bot's message was skipped.
    assert_eq!(
        timeout(LIMIT, received.recv()).await.unwrap().unwrap(),
        "hello"
    );
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(result.is_ok());
}

#[tokio::test]
async fn removing_most_commands_needs_the_mass_delete_opt_in() {
    let remote: Vec<String> = ["a", "b", "c", "d", "e"]
        .iter()
        .enumerate()
        .map(|(index, name)| {
            format!(
                r#"{{"id": "{}", "application_id": "3", "version": "1", "type": 1,
                    "name": "{name}", "description": "Old", "nsfw": false}}"#,
                index + 100
            )
        })
        .collect();
    let remote = format!("[{}]", remote.join(","));
    for allow in [false, true] {
        let discord = MockDiscord::new();
        discord.respond_always(
            Method::Get,
            "/applications/@me",
            MockResponse::json(200, APPLICATION),
        );
        discord.respond_always(
            Method::Get,
            GUILD_COMMANDS,
            MockResponse::json(200, remote.clone()),
        );
        discord.respond_always(Method::Put, GUILD_COMMANDS, MockResponse::json(200, "[]"));
        let mut builder = Client::builder(Token::new("test.token").unwrap())
            .commands(ping)
            .dev_guild(GuildId::new(5).unwrap());
        if allow {
            builder = builder.allow_command_mass_delete();
        }
        let client = builder.build().unwrap();
        let tracker = TaskTracker::new();
        let runtime = TokioRuntime::new(tracker.clone());
        let (http, _task) = Http::builder(Token::new("test.token").unwrap())
            .transport(discord.transport())
            .build(
                &runtime,
                Arc::new(TestClock::new(Wall::from_unix_millis(0))),
            )
            .unwrap();
        // Startup stops after the sync either way: the gateway URL is not mocked.
        let result = timeout(
            LIMIT,
            rda::__private::serve_client(&client, http, tracker, std::future::pending()),
        )
        .await
        .unwrap();
        // The refused sync keeps the registered commands and lets the bot
        // start with them: it stops at the missing gateway address only.
        let error = result.unwrap_err().to_string();
        assert!(!error.contains("syncing the commands"), "{error}");
        let overwritten = discord.calls_to(Method::Put, GUILD_COMMANDS).len();
        assert_eq!(overwritten, usize::from(allow), "allow = {allow}");
    }
}

#[tokio::test]
async fn a_client_without_commands_leaves_registered_ones_alone_unless_told() {
    let remote = r#"[{"id": "100", "application_id": "3", "version": "1", "type": 1,
        "name": "old", "description": "Old", "nsfw": false}]"#;
    for clear in [false, true] {
        let discord = MockDiscord::new();
        discord.respond_always(
            Method::Get,
            "/applications/@me",
            MockResponse::json(200, APPLICATION),
        );
        discord.respond_always(Method::Get, GUILD_COMMANDS, MockResponse::json(200, remote));
        discord.respond_always(Method::Put, GUILD_COMMANDS, MockResponse::json(200, "[]"));
        let mut builder =
            Client::builder(Token::new("test.token").unwrap()).dev_guild(GuildId::new(5).unwrap());
        if clear {
            builder = builder.clear_commands_if_none();
        }
        let client = builder.build().unwrap();
        let tracker = TaskTracker::new();
        let runtime = TokioRuntime::new(tracker.clone());
        let (http, _task) = Http::builder(Token::new("test.token").unwrap())
            .transport(discord.transport())
            .build(
                &runtime,
                Arc::new(TestClock::new(Wall::from_unix_millis(0))),
            )
            .unwrap();
        // Startup stops after the sync step either way: the gateway URL is
        // not mocked.
        let result = timeout(
            LIMIT,
            rda::__private::serve_client(&client, http, tracker, std::future::pending()),
        )
        .await
        .unwrap();
        let error = result.unwrap_err().to_string();
        assert!(!error.contains("syncing the commands"), "{error}");
        let fetched = discord.calls_to(Method::Get, GUILD_COMMANDS).len();
        let puts = discord.calls_to(Method::Put, GUILD_COMMANDS);
        assert_eq!(fetched, usize::from(clear), "clear = {clear}");
        assert_eq!(puts.len(), usize::from(clear), "clear = {clear}");
        if clear {
            assert_eq!(&puts[0].body[..], b"[]");
        }
    }
}

#[tokio::test]
async fn run_with_http_sends_the_clients_requests_through_the_given_client() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
    );
    let client = Client::builder(Token::new("test.token").unwrap())
        .build()
        .unwrap();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("test.token").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    // Startup stops at the gateway URL, which is not mocked.
    let result = timeout(LIMIT, client.run_with_http(http, std::future::pending()))
        .await
        .unwrap();
    assert!(result.is_err());
    assert_eq!(discord.calls_to(Method::Get, "/applications/@me").len(), 1);
    assert!(client.capabilities().is_some());
}

#[tokio::test]
async fn run_with_http_refuses_a_client_with_a_rest_proxy() {
    use rda_http::proxy::RestProxy;

    let discord = MockDiscord::new();
    let client = Client::builder(Token::new("test.token").unwrap())
        .rest_proxy(RestProxy::new("http://rest-proxy:8080/api/v10"))
        .build()
        .unwrap();
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("test.token").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let error = timeout(LIMIT, client.run_with_http(http, std::future::pending()))
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        error.to_string().contains("HttpBuilder::rest_proxy"),
        "{error}"
    );
    // Refused before the client sent anything.
    assert!(
        discord
            .calls_to(Method::Get, "/applications/@me")
            .is_empty()
    );
}

#[test]
fn listening_adds_the_intents_of_an_event_without_a_handler() {
    use rda::event::GuildMemberAdd;
    use rda_model::gateway::Intents;

    let client = Client::builder(Token::new("test.token").unwrap())
        .listen::<GuildMemberAdd>()
        .intents(Intents::GUILDS)
        .build()
        .unwrap();
    assert!(client.intents().contains(Intents::GUILD_MEMBERS));
    let plain = Client::builder(Token::new("test.token").unwrap())
        .build()
        .unwrap();
    assert!(!plain.intents().contains(Intents::GUILD_MEMBERS));
}

#[tokio::test]
async fn dev_mode_clear_global_removes_the_global_commands() {
    use rda::client::DevMode;

    const GLOBAL: &str = "/applications/{application_id}/commands";
    let run = async |mode: Option<DevMode>| {
        let discord = MockDiscord::new();
        discord.respond_always(
            Method::Get,
            "/applications/@me",
            MockResponse::json(200, APPLICATION),
        );
        discord.respond_always(Method::Get, GUILD_COMMANDS, MockResponse::json(200, "[]"));
        discord.respond_always(Method::Put, GUILD_COMMANDS, MockResponse::json(200, "[]"));
        let old = r#"[{"id": "12", "application_id": "3", "version": "1", "type": 1,
            "name": "old", "description": "An old command"}]"#;
        discord.respond_always(Method::Get, GLOBAL, MockResponse::json(200, old));
        discord.respond_always(Method::Put, GLOBAL, MockResponse::json(200, "[]"));
        let mut builder = Client::builder(Token::new("test.token").unwrap())
            .commands(ping)
            .dev_guild(GuildId::new(5).unwrap());
        if let Some(mode) = mode {
            builder = builder.dev_mode(mode);
        }
        let client = builder.build().unwrap();
        let runtime = TokioRuntime::new(TaskTracker::new());
        let (http, _task) = Http::builder(Token::new("test.token").unwrap())
            .transport(discord.transport())
            .build(
                &runtime,
                Arc::new(TestClock::new(Wall::from_unix_millis(0))),
            )
            .unwrap();
        // Startup stops at the gateway URL, which is not mocked.
        let _ = timeout(LIMIT, client.run_with_http(http, std::future::pending()))
            .await
            .unwrap();
        discord
            .calls_to(Method::Put, GLOBAL)
            .iter()
            .map(|call| String::from_utf8_lossy(&call.body).into_owned())
            .collect::<Vec<_>>()
    };
    assert!(run(None).await.is_empty(), "the default leaves them alone");
    assert_eq!(run(Some(DevMode::ClearGlobal)).await, ["[]"]);
}

#[tokio::test]
async fn message_update_handlers_get_the_message_before_the_edit() {
    use rda::cache::{CachePolicy, Lru};
    use rda::event::MessageUpdate;

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .cache(CachePolicy::default().messages(Lru(10)))
        .on(move |update: MessageUpdate| {
            let old = update.old.as_ref().map(|old| old.content.to_string());
            let _ = seen.send(format!("{} {old:?} -> {}", update.id, update.content));
            async { Ok(()) }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    let channel = r#"{"id": "20", "guild_id": "30", "type": 0, "name": "general", "position": 0, "flags": 0}"#;
    for (kind, data) in [
        (
            "GUILD_CREATE",
            r#"{"id": "30", "unavailable": true}"#.to_owned(),
        ),
        ("CHANNEL_CREATE", channel.to_owned()),
        ("MESSAGE_CREATE", message(1, 41, "first")),
        ("MESSAGE_UPDATE", message(1, 41, "edited")),
        ("MESSAGE_UPDATE", message(1, 41, "again")),
        ("MESSAGE_UPDATE", message(8, 41, "unknown")),
    ] {
        connection.dispatch(kind, &data).await.unwrap();
    }
    let mut seen = Vec::new();
    for _ in 0..3 {
        seen.push(timeout(LIMIT, received.recv()).await.unwrap().unwrap());
    }
    assert_eq!(
        seen,
        [
            r#"1 Some("first") -> edited"#,
            r#"1 Some("edited") -> again"#,
            "8 None -> unknown",
        ]
    );
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn delete_handlers_get_the_deleted_value_from_the_cache() {
    use rda::cache::{CachePolicy, Lru, MemberPolicy};
    use rda::event::{ChannelDelete, GuildMemberRemove, MessageDelete, MessageDeleteBulk};

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .cache(
            CachePolicy::default()
                .messages(Lru(10))
                .members(MemberPolicy::all()),
        )
        .on({
            let seen = seen.clone();
            move |delete: MessageDelete| {
                let old = delete.old.as_ref().map(|old| old.content.to_string());
                let _ = seen.send(format!("message {} {old:?}", delete.id));
                async { Ok(()) }
            }
        })
        .on({
            let seen = seen.clone();
            move |bulk: MessageDeleteBulk| {
                let old: Vec<_> = bulk.old.iter().map(|old| old.content.to_string()).collect();
                let _ = seen.send(format!("bulk {} {old:?}", bulk.ids.len()));
                async { Ok(()) }
            }
        })
        .on({
            let seen = seen.clone();
            move |remove: GuildMemberRemove| {
                let old = remove
                    .old
                    .as_ref()
                    .map(|old| old.nick.as_deref().map(str::to_owned));
                let _ = seen.send(format!("member {} {old:?}", remove.user.id));
                async { Ok(()) }
            }
        })
        .on(move |delete: ChannelDelete| {
            let old = delete.old.as_ref().map(|old| old.name.to_string());
            let _ = seen.send(format!("channel {old:?}"));
            async { Ok(()) }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    let member = r#"{"guild_id": "30", "roles": [], "nick": "Mia", "avatar": null,
        "user": {"id": "41", "username": "mia", "discriminator": "0", "avatar": null, "global_name": null},
        "joined_at": "2026-01-02T03:04:05.678+00:00", "premium_since": null, "pending": false,
        "deaf": false, "mute": false, "flags": 0}"#;
    let removed = r#"{"guild_id": "30", "user": {"id": "41", "username": "mia",
        "discriminator": "0", "avatar": null, "global_name": null}}"#;
    let channel = r#"{"id": "20", "guild_id": "30", "type": 0, "name": "general", "position": 0, "flags": 0}"#;
    for (kind, data) in [
        (
            "GUILD_CREATE",
            r#"{"id": "30", "unavailable": true}"#.to_owned(),
        ),
        ("CHANNEL_CREATE", channel.to_owned()),
        ("MESSAGE_CREATE", message(1, 41, "first")),
        ("MESSAGE_CREATE", message(2, 41, "second")),
        ("MESSAGE_CREATE", message(3, 41, "third")),
        (
            "MESSAGE_DELETE",
            r#"{"id": "1", "channel_id": "20", "guild_id": "30"}"#.to_owned(),
        ),
        (
            "MESSAGE_DELETE_BULK",
            r#"{"ids": ["3", "9", "2"], "channel_id": "20", "guild_id": "30"}"#.to_owned(),
        ),
        (
            "MESSAGE_DELETE",
            r#"{"id": "8", "channel_id": "20", "guild_id": "30"}"#.to_owned(),
        ),
        ("GUILD_MEMBER_ADD", member.to_owned()),
        ("GUILD_MEMBER_REMOVE", removed.to_owned()),
        ("GUILD_MEMBER_REMOVE", removed.to_owned()),
        ("CHANNEL_DELETE", channel.to_owned()),
    ] {
        connection.dispatch(kind, &data).await.unwrap();
    }
    let mut seen = Vec::new();
    for _ in 0..6 {
        seen.push(timeout(LIMIT, received.recv()).await.unwrap().unwrap());
    }
    seen.sort();
    assert_eq!(
        seen,
        [
            r#"bulk 3 ["third", "second"]"#,
            r#"channel Some("general")"#,
            r#"member 41 None"#,
            r#"member 41 Some(Some("Mia"))"#,
            r#"message 1 Some("first")"#,
            r#"message 8 None"#,
        ]
    );
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn member_role_and_voice_updates_get_the_old_value_from_the_cache() {
    use rda::cache::{CachePolicy, MemberPolicy};
    use rda::event::{GuildMemberUpdate, GuildRoleUpdate, VoiceStateUpdate};
    use rda_base::time::Wall;

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .cache(
            CachePolicy::default()
                .members(MemberPolicy::all())
                .voice_states(true),
        )
        .on({
            let seen = seen.clone();
            move |update: GuildMemberUpdate| {
                let now = Wall::from_unix_millis(1_767_225_600_000); // 2026-01-01
                let old = update
                    .old
                    .as_ref()
                    .map(|old| old.nick.as_deref().map(str::to_owned));
                let _ = seen.send(format!(
                    "member {} {old:?} +{:?} -{:?} nick:{} user:{:?} timeout:{:?}/{}",
                    update.user.id,
                    update
                        .added_roles()
                        .iter()
                        .map(|id| id.get())
                        .collect::<Vec<_>>(),
                    update
                        .removed_roles()
                        .iter()
                        .map(|id| id.get())
                        .collect::<Vec<_>>(),
                    update.nick_changed(),
                    update
                        .user_changed()
                        .then(|| update
                            .old
                            .as_ref()
                            .map(|old| old.user().username.to_string()))
                        .flatten(),
                    update.timeout_started(now).map(|until| until.to_string()),
                    update.timeout_ended(now),
                ));
                async { Ok(()) }
            }
        })
        .on({
            let seen = seen.clone();
            move |update: GuildRoleUpdate| {
                let old = update.old.as_ref().map(|old| old.name.to_string());
                let _ = seen.send(format!("role {old:?} -> {}", update.role.name));
                async { Ok(()) }
            }
        })
        .on(move |voice: VoiceStateUpdate| {
            let _ = seen.send(format!(
                "voice {} joined:{:?} left:{:?} moved:{:?}",
                voice.user_id,
                voice.joined().map(|id| id.get()),
                voice.left().map(|id| id.get()),
                voice
                    .moved()
                    .map(|moved| (moved.from.get(), moved.to.get())),
            ));
            async { Ok(()) }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    let user = |id: u64| {
        format!(
            r#"{{"id": "{id}", "username": "u{id}", "discriminator": "0", "avatar": null, "global_name": null}}"#
        )
    };
    let member = |id: u64, nick: &str, roles: &str, until: &str| {
        format!(
            r#"{{"guild_id": "30", "roles": [{roles}], "nick": {nick}, "avatar": null,
            "user": {}, "joined_at": "2025-01-02T03:04:05.678+00:00", "premium_since": null,
            "pending": false, "deaf": false, "mute": false, "flags": 0,
            "communication_disabled_until": {until}}}"#,
            user(id)
        )
    };
    let role = |name: &str| {
        format!(
            r#"{{"guild_id": "30", "role": {{"id": "7", "name": "{name}", "color": 0,
            "colors": {{"primary_color": 0, "secondary_color": null, "tertiary_color": null}},
            "hoist": false, "position": 1, "permissions": "0", "managed": false,
            "mentionable": false, "flags": 0}}}}"#
        )
    };
    let voice = |id: u64, channel: &str| {
        format!(
            r#"{{"guild_id": "30", "channel_id": {channel}, "user_id": "{id}", "session_id": "s",
            "deaf": false, "mute": false, "self_deaf": false, "self_mute": false,
            "self_video": false, "suppress": false}}"#
        )
    };
    let until = r#""2026-01-02T00:00:00+00:00""#;
    for (kind, data) in [
        (
            "GUILD_CREATE",
            r#"{"id": "30", "unavailable": true}"#.to_owned(),
        ),
        ("GUILD_MEMBER_ADD", member(41, r#""Mia""#, r#""7""#, "null")),
        (
            "GUILD_MEMBER_UPDATE",
            member(41, r#""Mia""#, r#""8""#, "null"),
        ),
        ("GUILD_MEMBER_UPDATE", member(41, "null", r#""8""#, until)),
        ("GUILD_MEMBER_UPDATE", member(41, "null", r#""8""#, "null")),
        (
            "GUILD_MEMBER_UPDATE",
            member(41, "null", r#""8""#, "null").replace("u41", "mia"),
        ),
        // Never added, so not cached.
        (
            "GUILD_MEMBER_UPDATE",
            member(42, r#""Max""#, r#""8""#, until),
        ),
        ("GUILD_ROLE_UPDATE", role("unknown")),
        ("GUILD_ROLE_CREATE", role("first")),
        ("GUILD_ROLE_UPDATE", role("second")),
        ("VOICE_STATE_UPDATE", voice(41, r#""60""#)),
        ("VOICE_STATE_UPDATE", voice(41, r#""61""#)),
        ("VOICE_STATE_UPDATE", voice(41, "null")),
    ] {
        connection.dispatch(kind, &data).await.unwrap();
    }
    let mut seen = Vec::new();
    for _ in 0..10 {
        seen.push(timeout(LIMIT, received.recv()).await.unwrap().unwrap());
    }
    seen.sort();
    assert_eq!(
        seen,
        [
            "member 41 Some(None) +[] -[] nick:false user:None timeout:None/true",
            r#"member 41 Some(None) +[] -[] nick:false user:Some("u41") timeout:None/false"#,
            r#"member 41 Some(Some("Mia")) +[8] -[7] nick:false user:None timeout:None/false"#,
            r#"member 41 Some(Some("Mia")) +[] -[] nick:true user:None timeout:Some("2026-01-02T00:00:00.000+00:00")/false"#,
            "member 42 None +[] -[] nick:false user:None timeout:None/false",
            r#"role None -> unknown"#,
            r#"role Some("first") -> second"#,
            "voice 41 joined:None left:None moved:Some((60, 61))",
            "voice 41 joined:None left:Some(61) moved:None",
            "voice 41 joined:Some(60) left:None moved:None",
        ]
    );
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn ban_handlers_get_the_banned_member_from_the_cache() {
    use rda::cache::{CachePolicy, MemberPolicy};
    use rda::event::GuildBanAdd;

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .cache(CachePolicy::default().members(MemberPolicy::all()))
        .on(move |ban: GuildBanAdd| {
            let old = ban.old.as_ref().map(|old| {
                let roles: Vec<u64> = old.roles.iter().map(|role| role.get()).collect();
                (old.nick.as_deref().map(str::to_owned), roles)
            });
            let _ = seen.send(format!("ban {} {old:?}", ban.user.id));
            async { Ok(()) }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    let user = |id: u64| {
        format!(
            r#"{{"id": "{id}", "username": "u{id}", "discriminator": "0", "avatar": null, "global_name": null}}"#
        )
    };
    let member = format!(
        r#"{{"guild_id": "30", "roles": ["7"], "nick": "Mia", "avatar": null, "user": {},
        "joined_at": "2026-01-02T03:04:05.678+00:00", "premium_since": null, "pending": false,
        "deaf": false, "mute": false, "flags": 0}}"#,
        user(41)
    );
    let ban = |id: u64| format!(r#"{{"guild_id": "30", "user": {}}}"#, user(id));
    for (kind, data) in [
        (
            "GUILD_CREATE",
            r#"{"id": "30", "unavailable": true}"#.to_owned(),
        ),
        ("GUILD_MEMBER_ADD", member),
        ("GUILD_BAN_ADD", ban(41)),
        // Never a cached member.
        ("GUILD_BAN_ADD", ban(42)),
    ] {
        connection.dispatch(kind, &data).await.unwrap();
    }
    let mut seen = Vec::new();
    for _ in 0..2 {
        seen.push(timeout(LIMIT, received.recv()).await.unwrap().unwrap());
    }
    seen.sort();
    assert_eq!(seen, [r#"ban 41 Some((Some("Mia"), [7]))"#, "ban 42 None"]);
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn emoji_and_sticker_updates_name_what_changed() {
    use rda::event::{GuildEmojisUpdate, GuildStickersUpdate};

    const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on({
            let seen = seen.clone();
            move |update: GuildEmojisUpdate| {
                let added: Vec<_> = update.added().iter().map(|e| e.name.to_string()).collect();
                let removed: Vec<_> = update
                    .removed()
                    .iter()
                    .map(|e| e.name.to_string())
                    .collect();
                let changed: Vec<_> = update
                    .changed()
                    .iter()
                    .map(|(old, new)| format!("{}->{}", old.name, new.name))
                    .collect();
                let _ = seen.send(format!(
                    "emojis old:{:?} +{added:?} -{removed:?} ~{changed:?}",
                    update.old.as_ref().map(|old| old.len())
                ));
                async { Ok(()) }
            }
        })
        .on(move |update: GuildStickersUpdate| {
            let added: Vec<_> = update.added().iter().map(|s| s.id.get()).collect();
            let removed: Vec<_> = update.removed().iter().map(|s| s.id.get()).collect();
            let changed: Vec<_> = update.changed().iter().map(|(_, s)| s.id.get()).collect();
            let _ = seen.send(format!("stickers +{added:?} -{removed:?} ~{changed:?}"));
            async { Ok(()) }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    let guild = "197038439483310086";
    let emoji = |id: u64, name: &str| {
        format!(
            r#"{{"id": "{id}", "name": "{name}", "roles": [], "require_colons": true,
            "managed": false, "animated": false, "available": true}}"#
        )
    };
    let sticker = |id: u64, tags: &str| {
        format!(
            r#"{{"id": "{id}", "name": "s{id}", "tags": "{tags}", "type": 2, "format_type": 1,
            "description": null, "available": true, "guild_id": "{guild}"}}"#
        )
    };
    let emojis = |list: String| format!(r#"{{"guild_id": "{guild}", "emojis": [{list}]}}"#);
    let stickers = |list: String| format!(r#"{{"guild_id": "{guild}", "stickers": [{list}]}}"#);
    for (kind, data) in [
        ("GUILD_CREATE", FIXTURE.to_owned()),
        ("GUILD_EMOJIS_UPDATE", emojis(emoji(11, "wave"))),
        (
            "GUILD_EMOJIS_UPDATE",
            emojis(format!("{},{}", emoji(11, "hello"), emoji(12, "smile"))),
        ),
        ("GUILD_EMOJIS_UPDATE", emojis(emoji(12, "smile"))),
        (
            "GUILD_STICKERS_UPDATE",
            stickers(format!("{},{}", sticker(21, "a"), sticker(22, "b"))),
        ),
        (
            "GUILD_STICKERS_UPDATE",
            stickers(format!("{},{}", sticker(22, "c"), sticker(23, "d"))),
        ),
    ] {
        connection.dispatch(kind, &data).await.unwrap();
    }
    let mut seen = Vec::new();
    for _ in 0..5 {
        seen.push(timeout(LIMIT, received.recv()).await.unwrap().unwrap());
    }
    // Per guild in order: one key orders them.
    assert_eq!(
        seen,
        [
            r#"emojis old:Some(0) +["wave"] -[] ~[]"#,
            r#"emojis old:Some(1) +["smile"] -[] ~["wave->hello"]"#,
            r#"emojis old:Some(2) +[] -["hello"] ~[]"#,
            "stickers +[21, 22] -[] ~[]",
            "stickers +[23] -[21] ~[22]",
        ]
    );
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn reaction_removals_get_the_message_before_from_the_cache() {
    use rda::cache::{CachePolicy, Lru};
    use rda::event::{ReactionRemove, ReactionRemoveAll, ReactionRemoveEmoji};

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .cache(CachePolicy::default().messages(Lru(10)))
        .on({
            let seen = seen.clone();
            move |remove: ReactionRemove| {
                let before = remove.old_reaction().map(|reaction| reaction.count);
                let _ = seen.send(format!("remove {} {before:?}", remove.message_id));
                async { Ok(()) }
            }
        })
        .on({
            let seen = seen.clone();
            move |remove: ReactionRemoveEmoji| {
                let before = remove.removed().map(|reaction| reaction.count);
                let _ = seen.send(format!("emoji {} {before:?}", remove.message_id));
                async { Ok(()) }
            }
        })
        .on(move |remove: ReactionRemoveAll| {
            let before: Vec<_> = remove
                .removed()
                .iter()
                .map(|reaction| reaction.count)
                .collect();
            let _ = seen.send(format!("all {} {before:?}", remove.message_id));
            async { Ok(()) }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    let star = r#"{"id": null, "name": "star"}"#;
    let custom = r#"{"id": "77", "name": "blob", "animated": false}"#;
    let reaction = |message: u64, user: u64, emoji: &str| {
        format!(
            r#"{{"user_id": "{user}", "channel_id": "20", "message_id": "{message}",
            "guild_id": "30", "emoji": {emoji}, "burst": false, "type": 0}}"#
        )
    };
    let on_message = |message: u64, extra: &str| {
        format!(r#"{{"channel_id": "20", "message_id": "{message}", "guild_id": "30"{extra}}}"#)
    };
    for (kind, data) in [
        (
            "GUILD_CREATE",
            r#"{"id": "30", "unavailable": true}"#.to_owned(),
        ),
        ("MESSAGE_CREATE", message(1, 41, "first")),
        ("MESSAGE_REACTION_ADD", reaction(1, 41, star)),
        ("MESSAGE_REACTION_ADD", reaction(1, 42, star)),
        ("MESSAGE_REACTION_ADD", reaction(1, 41, custom)),
        ("MESSAGE_REACTION_REMOVE", reaction(1, 41, star)),
        (
            "MESSAGE_REACTION_REMOVE_EMOJI",
            on_message(1, &format!(r#", "emoji": {star}"#)),
        ),
        ("MESSAGE_REACTION_REMOVE_ALL", on_message(1, "")),
        // Never cached.
        ("MESSAGE_REACTION_REMOVE", reaction(2, 41, star)),
    ] {
        connection.dispatch(kind, &data).await.unwrap();
    }
    let mut seen = Vec::new();
    for _ in 0..4 {
        seen.push(timeout(LIMIT, received.recv()).await.unwrap().unwrap());
    }
    // One channel, so the handlers run in order.
    assert_eq!(
        seen,
        [
            "remove 1 Some(2)",
            "emoji 1 Some(1)",
            "all 1 [1]",
            "remove 2 None"
        ]
    );
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

#[tokio::test]
async fn deleting_a_hidden_channel_gives_its_obfuscated_record() {
    use rda::event::ChannelDelete;

    let (seen, mut received) = tokio::sync::mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |delete: ChannelDelete| {
            let visible = delete.old.as_ref().map(|old| old.name.to_string());
            let hidden = delete
                .old_obfuscated
                .map(|old| (old.id.get(), old.position));
            let _ = seen.send(format!("channel {visible:?} {hidden:?}"));
            async { Ok(()) }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let (mut connection, running, stop, _gateway, _discord) = connected(&client).await;
    // discord: developers/resources/channel.mdx, "Channel Flags":
    // CHANNEL_OBFUSCATED is 1 << 17.
    let channel = |id: u64, flags: u32| {
        format!(
            r#"{{"id": "{id}", "guild_id": "30", "type": 0, "name": "general", "position": 3,
            "flags": {flags}}}"#
        )
    };
    for (kind, data) in [
        (
            "GUILD_CREATE",
            r#"{"id": "30", "unavailable": true}"#.to_owned(),
        ),
        ("CHANNEL_CREATE", channel(20, 0)),
        ("CHANNEL_UPDATE", channel(20, 1 << 17)),
        ("CHANNEL_DELETE", channel(20, 1 << 17)),
        ("CHANNEL_CREATE", channel(21, 0)),
        ("CHANNEL_DELETE", channel(21, 0)),
    ] {
        connection.dispatch(kind, &data).await.unwrap();
    }
    let mut seen = Vec::new();
    for _ in 0..2 {
        seen.push(timeout(LIMIT, received.recv()).await.unwrap().unwrap());
    }
    seen.sort();
    assert_eq!(
        seen,
        [
            r#"channel None Some((20, 3))"#,
            r#"channel Some("general") None"#
        ]
    );
    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(
        result.is_ok(),
        "{:?}",
        result.err().map(|error| error.to_string())
    );
}

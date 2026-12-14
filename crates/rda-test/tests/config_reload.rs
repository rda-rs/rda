//! A client given a `Config` re-reads it on `Reload`: the bot's sections
//! change live, the token and RDA's own settings do not.

#![cfg(feature = "gateway")]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda::client::Client;
use rda::config::{Config, ConfigWatch, ShardRange};
use rda::event::Reload;
use rda::interaction::ctx::State;
use rda_base::time::{Clock, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::gateway::FakeGateway;
use rda_test::mock::{MockDiscord, MockResponse};
use tokio::sync::oneshot;
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(10);
const APPLICATION: &str = r#"{"id": "3", "name": "Bot", "description": "", "flags": 0,
    "flags_new": "0", "interactions_endpoint_url": "", "verify_key": "k", "redirect_uris": [],
    "owner": {"id": "1", "username": "o", "discriminator": "0"},
    "approximate_guild_count": 1, "approximate_user_install_count": 0,
    "approximate_user_authorization_count": 0, "explicit_content_filter": 0,
    "eligible_oauth2_scopes": [], "integration_types_config": {"0": {}},
    "event_webhooks_status": 1}"#;

#[derive(Debug, PartialEq, serde::Deserialize)]
struct Music {
    volume: usize,
}

/// A new directory holding `rda.toml` with `text`.
fn file(text: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("rda-config-reload-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("rda.toml");
    std::fs::write(&path, text).unwrap();
    path
}

/// Waits until `counter` reaches `value`.
async fn reaches(counter: &AtomicUsize, value: usize) {
    let clock = RealClock::new();
    timeout(LIMIT, async {
        while counter.load(Ordering::SeqCst) != value {
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the counter reaches {value}"));
}

/// What the `Reload` handler saw.
#[derive(Clone, Default)]
struct Seen {
    reloads: Arc<AtomicUsize>,
    volume: Arc<AtomicUsize>,
}

#[tokio::test]
async fn a_reload_delivers_changed_sections_and_keeps_the_token_and_shards() {
    let path = file("dev_guild = 1\nshards = \"0..1/1\"\n\n[music]\nvolume = 10\n");
    let env = Arc::new(Mutex::new(vec![(
        "RDA_TOKEN".to_owned(),
        "test.token".to_owned(),
    )]));
    let source = Arc::clone(&env);
    let config = Config::loader()
        .file(&path)
        .env_source(move || source.lock().unwrap().clone())
        .args(Vec::<String>::new())
        .load()
        .unwrap();

    let seen = Seen::default();
    let client = Client::builder(config.token().unwrap())
        .config(config)
        .state(seen.clone())
        .on(
            async |_: Reload, State(config): State<ConfigWatch>, State(seen): State<Seen>| {
                // The configuration is read again before the handlers run.
                let music: Music = config.section("music")?;
                seen.volume.store(music.volume, Ordering::SeqCst);
                seen.reloads.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .build()
        .unwrap();
    let mut music = client
        .config_watch()
        .unwrap()
        .watch_section::<Music>("music")
        .unwrap();
    assert_eq!(music.get().volume, 10);

    let gateway = FakeGateway::start().await.unwrap();
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        "/applications/@me",
        MockResponse::json(200, APPLICATION),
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
            client
                .serve(http, tracker, async {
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

    // The section, the dev guild, the shards and the token all change.
    std::fs::write(
        &path,
        "dev_guild = 2\nshards = \"0..2/2\"\n\n[music]\nvolume = 20\n",
    )
    .unwrap();
    *env.lock().unwrap() = vec![("RDA_TOKEN".to_owned(), "other.token".to_owned())];
    client.reload();
    reaches(&seen.reloads, 1).await;
    assert_eq!(seen.volume.load(Ordering::SeqCst), 20, "the handler saw it");
    let changed = timeout(LIMIT, music.changed()).await.unwrap();
    assert_eq!(changed.unwrap().unwrap().volume, 20);

    let current = client.config().unwrap();
    assert_eq!(current.section::<Music>("music").unwrap().volume, 20);
    assert_eq!(current.dev_guild().map(|guild| guild.get()), Some(1));
    assert_eq!(current.shards(), ShardRange::full(1));
    assert_eq!(current.token().unwrap().expose_secret(), "test.token");

    // A file that no longer parses keeps the previous configuration.
    std::fs::write(&path, "[music\nvolume = 30\n").unwrap();
    client.reload();
    reaches(&seen.reloads, 2).await;
    assert_eq!(seen.volume.load(Ordering::SeqCst), 20);

    stop.send(()).unwrap();
    let result = timeout(LIMIT, running).await.unwrap().unwrap();
    assert!(result.is_ok(), "{:?}", result.err().map(|e| e.to_string()));
}

#[test]
fn part_of_the_shards_is_refused_at_build() {
    let config = Config::loader()
        .without_file()
        .env([("RDA_SHARDS", "0..2/4")])
        .args(Vec::<String>::new())
        .load()
        .unwrap();
    let error = Client::builder(Token::new("test.token").unwrap())
        .config(config)
        .build()
        .unwrap_err();
    assert!(
        error.problems()[0].contains("0..4/4"),
        "{:?}",
        error.problems()
    );
}

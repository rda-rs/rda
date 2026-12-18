//! Fetch helpers of `rda::ext` and the resolver against a mock Discord:
//! users and invites.
#![cfg(feature = "cache")]

use std::sync::Arc;

use rda::cache::{Cache, CachePolicy, MemberPolicy};
use rda::ext::{UserIdExt as _, fetch_invite};
use rda::resolve::Resolver;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::id::{ScheduledEventId, UserId};
use rda_model::invite::Invite;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const BOT: u64 = 80_351_110_224_678_912;
const USER: &str = "/users/{user_id}";
const INVITE: &str = "/invites/{code}";
const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
const INVITE_JSON: &str = r#"{"type": 0, "code": "abc", "expires_at": null, "guild_id": "9",
    "guild": {"id": "9", "name": "Lounge", "splash": null, "banner": null, "description": null,
        "icon": null, "features": []},
    "channel": null, "approximate_member_count": 42}"#;

fn client(discord: &MockDiscord) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    http
}

fn user_json(id: u64, name: &str) -> String {
    format!(r#"{{"id": "{id}", "username": "{name}", "discriminator": "0"}}"#)
}

#[tokio::test(start_paused = true)]
async fn users_come_from_the_cache_or_discord() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        USER,
        MockResponse::json(200, user_json(7, "fetched")),
    );
    let http = client(&discord);
    let cache = Cache::with_policy(CachePolicy::default().members(MemberPolicy::all()));
    cache.apply(
        &DispatchEvent::from_json(EventKind::GuildCreate, &mut FIXTURE.as_bytes().to_vec())
            .unwrap(),
    );
    let resolver = Resolver::new(http.clone()).cache(Arc::new(cache));

    let cached = resolver.user(UserId::new(BOT).unwrap()).await.unwrap();
    assert_eq!(cached.username.as_ref(), "nelly");
    assert!(discord.calls().is_empty(), "answered by the cache");
    let fetched = resolver.user(UserId::new(7).unwrap()).await.unwrap();
    assert_eq!(fetched.username.as_ref(), "fetched");

    // `fetch` always asks Discord.
    let user = UserId::new(7).unwrap().fetch(&http).await.unwrap();
    assert_eq!(user.id.get(), 7);
    assert_eq!(discord.calls_to(Method::Get, USER).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn invites_are_fetched_by_code_or_link() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, INVITE, MockResponse::json(200, INVITE_JSON));
    let http = client(&discord);

    let invite = fetch_invite(&http, "https://discord.gg/abc?event=1")
        .with_counts()
        .scheduled_event(ScheduledEventId::new(5).unwrap())
        .await
        .unwrap();
    let Invite::Guild(invite) = invite else {
        panic!("a guild invite");
    };
    assert_eq!(invite.approximate_member_count, Some(42));
    fetch_invite(&http, "abc").await.unwrap();
    let paths: Vec<String> = discord
        .calls()
        .iter()
        .map(|call| call.path_and_query.clone())
        .collect();
    assert!(
        paths[0].ends_with("/invites/abc?with_counts=true&guild_scheduled_event_id=5"),
        "{paths:?}"
    );
    assert!(paths[1].ends_with("/invites/abc"));

    let empty = fetch_invite(&http, "https://discord.gg/")
        .await
        .unwrap_err();
    assert!(empty.is_user());
    assert_eq!(discord.calls().len(), 2);
}

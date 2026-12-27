//! Fetch helpers of `rda::ext` and the resolver against a mock Discord:
//! users, the message a message refers to, and invites.
#![cfg(feature = "cache")]

use std::sync::Arc;

use rda::cache::{Cache, CachePolicy, MemberPolicy};
use rda::ext::{
    ChannelIdExt as _, GuildIdExt as _, MessageExt as _, MessageRef, UserIdExt as _, fetch_invite,
};
use rda::resolve::Resolver;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::id::{ChannelId, GuildId, MessageId, RoleId, ScheduledEventId, UserId};
use rda_model::invite::Invite;
use rda_model::json::FromJson as _;
use rda_model::message::Message;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const BOT: u64 = 80_351_110_224_678_912;
const USER: &str = "/users/{user_id}";
const MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";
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

/// A message `id` in channel 10; `extra` adds fields (with a leading
/// comma).
fn message_json(id: u64, extra: &str) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "10", "author": {}, "content": "text {id}",
        "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null, "tts": false,
        "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
        "embeds": [], "pinned": false, "type": 0{extra}}}"#,
        user_json(2, "a")
    )
}

fn message(id: u64, extra: &str) -> Message {
    Message::from_json(&mut message_json(id, extra).into_bytes()).unwrap()
}

fn reply_to(id: u64) -> String {
    format!(r#", "message_reference": {{"channel_id": "10", "message_id": "{id}"}}"#)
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
async fn an_included_reference_costs_no_request() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let included = format!(
        r#"{}, "referenced_message": {}"#,
        reply_to(4),
        message_json(4, "")
    );

    let original = message(5, &included)
        .fetch_reference(&http)
        .await
        .unwrap()
        .expect("a reply has its original");
    assert_eq!(original.id.get(), 4);
    assert_eq!(original.content.as_ref(), "text 4");
    assert!(
        message(6, "")
            .fetch_reference(&http)
            .await
            .unwrap()
            .is_none()
    );
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_missing_reference_is_fetched_and_a_deleted_one_is_none() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        MESSAGE,
        MockResponse::json(200, message_json(4, "")),
    );
    discord.respond(
        Method::Get,
        MESSAGE,
        MockResponse::error(404, 10008, "Unknown Message"),
    );
    let http = client(&discord);

    let found = message(5, &reply_to(4))
        .fetch_reference(&http)
        .await
        .unwrap();
    assert_eq!(found.map(|found| found.id.get()), Some(4));
    let deleted = message(5, &reply_to(3))
        .fetch_reference(&http)
        .await
        .unwrap();
    assert!(deleted.is_none(), "a deleted original is no error");
    let paths: Vec<String> = discord
        .calls()
        .iter()
        .map(|call| call.path_and_query.clone())
        .collect();
    assert!(paths[0].ends_with("/channels/10/messages/4"));
    assert!(paths[1].ends_with("/channels/10/messages/3"));
}

#[tokio::test(start_paused = true)]
async fn a_message_known_by_its_ids_is_fetched_first() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        MESSAGE,
        MockResponse::json(200, message_json(5, &reply_to(4))),
    );
    discord.respond(
        Method::Get,
        MESSAGE,
        MockResponse::json(200, message_json(4, "")),
    );
    let http = client(&discord);
    let reference = MessageRef::new(ChannelId::new(10).unwrap(), MessageId::new(5).unwrap());

    let found = reference.fetch_reference(&http).await.unwrap().unwrap();
    assert_eq!(found.id.get(), 4);
    assert_eq!(discord.calls_to(Method::Get, MESSAGE).len(), 2);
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
    assert_eq!(invite.url(), "https://discord.gg/abc");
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

#[tokio::test(start_paused = true)]
async fn channels_and_roles_come_from_discord() {
    let discord = MockDiscord::new();
    let (text, roles) = (
        include_str!("../../rda-model/tests/fixtures/channel_text.json"),
        include_str!("../../rda-model/tests/fixtures/roles.json"),
    );
    let get = |route, body: String| {
        discord.respond(Method::Get, route, MockResponse::json(200, body));
    };
    get("/channels/{channel_id}", text.to_owned());
    get("/guilds/{guild_id}/channels", format!("[{text}]"));
    get("/guilds/{guild_id}/roles", roles.to_owned());
    let first = serde_json::from_str::<serde_json::Value>(roles).unwrap()[0].to_string();
    get("/guilds/{guild_id}/roles/{role_id}", first);
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();

    let channel = ChannelId::new(10).unwrap().fetch(&http).await.unwrap();
    let channels = guild.fetch_channels(&http).await.unwrap();
    assert_eq!(channel.id(), Some(channels[0].id));
    let roles = guild.fetch_roles(&http).await.unwrap();
    let role = guild.fetch_role(&http, RoleId::new(7).unwrap()).await;
    assert_eq!(role.unwrap(), roles[0]);
}

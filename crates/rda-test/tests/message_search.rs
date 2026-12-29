//! `GuildIdExt::search_messages` against a mock Discord.

use std::sync::Arc;
use std::time::Duration;

use rda::ext::GuildIdExt as _;
use rda::model::message::SearchHasOption;
use rda_base::time::{Clock as _, Wall};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId, MessageId, UserId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const SEARCH: &str = "/guilds/{guild_id}/messages/search";
const NOT_READY: &str = r#"{"message": "Index not yet available. Try again later",
    "code": 110000, "documents_indexed": 0, "retry_after": 2}"#;
const FOUND: &str = r#"{"doing_deep_historical_index": true, "total_results": 40, "messages": [[{
    "id": "7", "channel_id": "10", "content": "hello", "hit": true, "type": 0, "flags": 0,
    "author": {"id": "2", "username": "alex", "discriminator": "0", "global_name": null, "avatar": null},
    "timestamp": "2026-12-22T10:00:00+00:00", "edited_timestamp": null, "tts": false,
    "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
    "embeds": [], "components": [], "pinned": false}]]}"#;

fn client(discord: &MockDiscord) -> (Http, TestClock) {
    let clock = TestClock::new(Wall::from_unix_millis(0));
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &TokioRuntime::new(TaskTracker::new()),
            Arc::new(clock.clone()),
        )
        .unwrap();
    (http, clock)
}

#[tokio::test(start_paused = true)]
async fn a_search_waits_for_the_index_and_returns_the_messages() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, SEARCH, MockResponse::json(202, NOT_READY));
    discord.respond(Method::Get, SEARCH, MockResponse::json(200, FOUND));
    let (http, clock) = client(&discord);
    let start = clock.mono();
    let found = GuildId::new(9)
        .unwrap()
        .search_messages(&http)
        .content("hello")
        .authors([UserId::new(2).unwrap()])
        .channels([ChannelId::new(10).unwrap()])
        .has([SearchHasOption::NoLink])
        .before(MessageId::new(50).unwrap())
        .oldest_first()
        .limit(5)
        .offset(10)
        .await
        .unwrap();
    assert!(clock.mono().saturating_duration_since(start) >= Duration::from_secs(2));
    assert_eq!(found.total, 40);
    assert!(found.still_indexing);
    assert_eq!(&*found.messages[0].content, "hello");

    let calls = discord.calls_to(Method::Get, SEARCH);
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[1].path_and_query,
        "/api/v10/guilds/9/messages/search?author_id=2&channel_id=10&has=-link&limit=5\
         &content=hello&max_id=50&sort_by=timestamp&sort_order=asc&offset=10"
    );
}

#[tokio::test(start_paused = true)]
async fn a_search_gives_up_when_the_index_takes_too_long() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, SEARCH, MockResponse::json(202, NOT_READY));
    let (http, _clock) = client(&discord);
    let error = GuildId::new(9)
        .unwrap()
        .search_messages(&http)
        .index_wait(Duration::from_secs(5))
        .await
        .unwrap_err();
    assert!(error.is_user(), "{error}");
    // At 0, 2 and 4 seconds; a fourth try would come after the 5 allowed.
    assert_eq!(discord.calls().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn values_out_of_range_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let (http, _clock) = client(&discord);
    let search = || GuildId::new(9).unwrap().search_messages(&http);
    for request in [
        search().limit(0),
        search().limit(26),
        search().offset(9976),
        search().content("x".repeat(1025)),
        search().authors((1..=101).map(|id| UserId::new(id).unwrap())),
    ] {
        let error = request.await.unwrap_err();
        assert!(error.is_user(), "{error}");
    }
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_search_can_rank_and_include_age_restricted_channels() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, SEARCH, MockResponse::json(200, FOUND));
    let (http, _clock) = client(&discord);
    GuildId::new(9)
        .unwrap()
        .search_messages(&http)
        .content("hello")
        .oldest_first()
        .most_relevant_first()
        .include_age_restricted()
        .await
        .unwrap();
    let path = &discord.calls_to(Method::Get, SEARCH)[0].path_and_query;
    assert!(
        path.contains("sort_by=relevance&sort_order=desc"),
        "the later order wins: {path}"
    );
    assert!(path.contains("include_nsfw=true"), "{path}");
}

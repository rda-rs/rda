//! The member, ban, message, archived thread, thread member, subscription
//! and scheduled event user pagers against a mock Discord.

use std::sync::Arc;

use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId, MessageId, ScheduledEventId, SkuId, UserId};
use rda_model::secret::Token;
use rda_model::timestamp::Timestamp;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const MEMBERS: &str = "/guilds/{guild_id}/members";
const BANS: &str = "/guilds/{guild_id}/bans";
const MESSAGES: &str = "/channels/{channel_id}/messages";
const PUBLIC_ARCHIVED: &str = "/channels/{channel_id}/threads/archived/public";
const JOINED_PRIVATE_ARCHIVED: &str = "/channels/{channel_id}/users/@me/threads/archived/private";
const EVENT_USERS: &str = "/guilds/{guild_id}/scheduled-events/{guild_scheduled_event_id}/users";
const THREAD_MEMBERS: &str = "/channels/{channel_id}/thread-members";
const SUBSCRIPTIONS: &str = "/skus/{sku_id}/subscriptions";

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

fn user(id: u64) -> String {
    format!(r#"{{"id": "{id}", "username": "u{id}", "discriminator": "0"}}"#)
}

fn list(items: impl IntoIterator<Item = String>) -> MockResponse {
    MockResponse::json(
        200,
        format!("[{}]", items.into_iter().collect::<Vec<_>>().join(",")),
    )
}

fn members(ids: impl IntoIterator<Item = u64>) -> MockResponse {
    list(ids.into_iter().map(|id| {
        format!(
            r#"{{"user": {}, "roles": [], "joined_at": "2026-01-01T00:00:00Z", "deaf": false,
            "mute": false, "flags": 0, "pending": false}}"#,
            user(id)
        )
    }))
}

fn bans(ids: impl IntoIterator<Item = u64>) -> MockResponse {
    list(
        ids.into_iter()
            .map(|id| format!(r#"{{"reason": null, "user": {}}}"#, user(id))),
    )
}

fn messages(ids: impl IntoIterator<Item = u64>) -> MockResponse {
    list(ids.into_iter().map(|id| {
        format!(
            r#"{{"id": "{id}", "channel_id": "10", "author": {}, "content": "", "timestamp":
            "2026-01-01T00:00:00Z", "edited_timestamp": null, "tts": false,
            "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
            "embeds": [], "pinned": false, "type": 0}}"#,
            user(2)
        )
    }))
}

fn threads(days: impl IntoIterator<Item = u64>, has_more: bool) -> MockResponse {
    let threads: Vec<String> = days
        .into_iter()
        .map(|day| {
            format!(
                r#"{{"id": "{id}", "type": 11, "guild_id": "1", "parent_id": "10",
                "owner_id": "2", "name": "t{day}", "flags": 0, "member_count": 1,
                "message_count": 0, "total_message_sent": 0, "rate_limit_per_user": 0,
                "thread_metadata": {{"archived": true, "auto_archive_duration": 60,
                "archive_timestamp": "2026-01-{day:02}T00:00:00+00:00", "locked": false}}}}"#,
                id = 1000 + day
            )
        })
        .collect();
    MockResponse::json(
        200,
        format!(
            r#"{{"threads": [{}], "members": [], "has_more": {has_more}}}"#,
            threads.join(",")
        ),
    )
}

#[tokio::test(start_paused = true)]
async fn members_are_walked_by_user_id() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, MEMBERS, members(1..=3));
    discord.respond(Method::Get, MEMBERS, members(3..=4));
    let http = client(&discord);

    let all = http
        .guild_members(GuildId::new(1).unwrap())
        .page_size(3)
        .collect()
        .await
        .unwrap();
    let ids: Vec<u64> = all.iter().map(|member| member.user.id.get()).collect();
    assert_eq!(ids, [1, 2, 3, 4], "the repeated member is given once");

    let calls = discord.calls_to(Method::Get, MEMBERS);
    assert_eq!(calls[0].path_and_query, "/api/v10/guilds/1/members?limit=3");
    assert_eq!(
        calls[1].path_and_query,
        "/api/v10/guilds/1/members?limit=3&after=3"
    );
    assert_eq!(calls.len(), 2, "the short page ends the walk");
}

#[tokio::test(start_paused = true)]
async fn bans_resume_from_a_checkpoint() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, BANS, bans(5..=6));
    discord.respond(Method::Get, BANS, bans(7..=7));
    let http = client(&discord);

    let mut first = http.guild_bans(GuildId::new(1).unwrap()).page_size(2);
    assert_eq!(first.next().await.unwrap().unwrap().user.id.get(), 5);
    let cursor = first.checkpoint();

    let rest = http
        .guild_bans(GuildId::new(1).unwrap())
        .page_size(2)
        .resume(cursor)
        .unwrap()
        .collect()
        .await
        .unwrap();
    let ids: Vec<u64> = rest.iter().map(|ban| ban.user.id.get()).collect();
    assert_eq!(ids, [7]);
    let calls = discord.calls_to(Method::Get, BANS);
    assert!(
        calls[1].path_and_query.ends_with("after=5"),
        "{}",
        calls[1].path_and_query
    );
}

#[tokio::test(start_paused = true)]
async fn messages_go_newest_first_or_oldest_first() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, MESSAGES, messages([30, 20]));
    discord.respond(Method::Get, MESSAGES, messages([10]));
    let http = client(&discord);
    let channel = ChannelId::new(10).unwrap();

    let newest: Vec<u64> = http
        .channel_messages(channel)
        .page_size(2)
        .collect()
        .await
        .unwrap()
        .iter()
        .map(|message| message.id.get())
        .collect();
    assert_eq!(newest, [30, 20, 10]);
    let calls = discord.calls_to(Method::Get, MESSAGES);
    assert_eq!(
        calls[1].path_and_query,
        "/api/v10/channels/10/messages?limit=2&before=20"
    );

    // Discord sends each page newest first; the pager still gives the
    // oldest first.
    discord.respond(Method::Get, MESSAGES, messages([20, 10]));
    discord.respond(Method::Get, MESSAGES, messages([30]));
    let oldest: Vec<u64> = http
        .channel_messages(channel)
        .oldest_first()
        .page_size(2)
        .collect()
        .await
        .unwrap()
        .iter()
        .map(|message| message.id.get())
        .collect();
    assert_eq!(oldest, [10, 20, 30]);
    let calls = discord.calls_to(Method::Get, MESSAGES);
    assert_eq!(
        calls[2].path_and_query,
        "/api/v10/channels/10/messages?limit=2&after=1"
    );
    assert_eq!(
        calls[3].path_and_query,
        "/api/v10/channels/10/messages?limit=2&after=20"
    );

    let from = http
        .channel_messages(channel)
        .from(MessageId::new(25).unwrap())
        .limit(1);
    discord.respond(Method::Get, MESSAGES, messages([20]));
    assert_eq!(from.collect().await.unwrap()[0].id.get(), 20);
}

#[tokio::test(start_paused = true)]
async fn messages_between_two_bounds_in_either_order() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let channel = ChannelId::new(10).unwrap();
    let ids = |found: Vec<rda_model::message::Message>| -> Vec<u64> {
        found.iter().map(|message| message.id.get()).collect()
    };

    // Newest first: start before 40, stop at 20 (exclusive).
    discord.respond(Method::Get, MESSAGES, messages([35, 30, 20, 15]));
    let newest = http
        .channel_messages(channel)
        .after(MessageId::new(20).unwrap())
        .before(MessageId::new(40).unwrap())
        .collect()
        .await
        .unwrap();
    assert_eq!(ids(newest), [35, 30]);
    let calls = discord.calls_to(Method::Get, MESSAGES);
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/channels/10/messages?limit=100&before=40"
    );

    // Oldest first, bounds set before the order and a limit kept.
    discord.respond(Method::Get, MESSAGES, messages([40, 35, 30, 25]));
    let oldest = http
        .channel_messages(channel)
        .limit(3)
        .before(MessageId::new(35).unwrap())
        .after(MessageId::new(20).unwrap())
        .oldest_first()
        .collect()
        .await
        .unwrap();
    assert_eq!(ids(oldest), [25, 30]);
    let calls = discord.calls_to(Method::Get, MESSAGES);
    assert_eq!(
        calls[1].path_and_query,
        "/api/v10/channels/10/messages?limit=3&after=20"
    );
}

#[tokio::test(start_paused = true)]
async fn archived_threads_page_by_archive_time_until_has_more_is_false() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, PUBLIC_ARCHIVED, threads([9, 8], true));
    discord.respond(Method::Get, PUBLIC_ARCHIVED, threads([7], false));
    let http = client(&discord);
    let metrics = Arc::new(rda_base::metrics::Registry::new());
    assert!(http.attach_metrics(metrics.clone()));

    let names: Vec<String> = http
        .public_archived_threads(ChannelId::new(10).unwrap())
        .page_size(2)
        .collect()
        .await
        .unwrap()
        .iter()
        .map(|thread| thread.name.to_string())
        .collect();
    assert_eq!(names, ["t9", "t8", "t7"]);
    let pages = rda_base::metrics::REST_PAGINATION_PAGES_TOTAL;
    assert_eq!(metrics.value(pages, &[PUBLIC_ARCHIVED]), Some(2.0));
    let calls = discord.calls_to(Method::Get, PUBLIC_ARCHIVED);
    assert_eq!(calls.len(), 2);
    let expected = Timestamp::parse("2026-01-08T00:00:00+00:00").unwrap();
    let query = calls[1].path_and_query.clone();
    assert!(query.starts_with("/api/v10/channels/10/threads/archived/public?limit=2&before="));
    assert!(query.ends_with(&percent(&expected.to_string())), "{query}");
}

#[tokio::test(start_paused = true)]
async fn one_archived_thread_is_asked_for_with_the_smallest_page_discord_takes() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, PUBLIC_ARCHIVED, threads([9, 8], true));
    let http = client(&discord);
    let found = http
        .public_archived_threads(ChannelId::new(10).unwrap())
        .limit(1)
        .collect()
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    let calls = discord.calls_to(Method::Get, PUBLIC_ARCHIVED);
    assert_eq!(calls.len(), 1);
    let query = &calls[0].path_and_query;
    assert!(query.ends_with("?limit=2"), "{query}");
}

#[tokio::test(start_paused = true)]
async fn joined_private_archived_threads_page_by_thread_id() {
    let discord = MockDiscord::new();
    // Out of order on purpose: the pager sorts each page by descending ID.
    discord.respond(Method::Get, JOINED_PRIVATE_ARCHIVED, threads([8, 9], true));
    discord.respond(Method::Get, JOINED_PRIVATE_ARCHIVED, threads([7], false));
    let http = client(&discord);

    let mut pager = http
        .joined_private_archived_threads(ChannelId::new(10).unwrap())
        .page_size(2);
    let mut names = Vec::new();
    while let Some(thread) = pager.next().await {
        names.push(thread.unwrap().name.to_string());
    }
    assert_eq!(names, ["t9", "t8", "t7"]);
    assert!(pager.checkpoint().is_finished());
    let calls = discord.calls_to(Method::Get, JOINED_PRIVATE_ARCHIVED);
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/channels/10/users/@me/threads/archived/private?limit=2"
    );
    // `before` is the ID of the last thread given, not a timestamp.
    assert_eq!(
        calls[1].path_and_query,
        "/api/v10/channels/10/users/@me/threads/archived/private?limit=2&before=1008"
    );
}

#[tokio::test(start_paused = true)]
async fn joined_private_archived_threads_start_before_a_thread() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, JOINED_PRIVATE_ARCHIVED, threads([3], false));
    let http = client(&discord);

    let threads = http
        .joined_private_archived_threads(ChannelId::new(10).unwrap())
        .before(ChannelId::new(1005).unwrap())
        .collect()
        .await
        .unwrap();
    assert_eq!(threads.len(), 1);
    let calls = discord.calls_to(Method::Get, JOINED_PRIVATE_ARCHIVED);
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/channels/10/users/@me/threads/archived/private?limit=100&before=1005"
    );
}

fn percent(text: &str) -> String {
    text.replace(':', "%3A").replace('+', "%2B")
}

fn event_users(ids: impl IntoIterator<Item = u64>) -> MockResponse {
    list(ids.into_iter().map(|id| {
        format!(
            r#"{{"guild_scheduled_event_id": "9", "user_id": "{id}", "response": 1,
            "user": {}}}"#,
            user(id)
        )
    }))
}

#[tokio::test(start_paused = true)]
async fn scheduled_event_users_are_walked_by_user_id() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, EVENT_USERS, event_users(1..=2));
    discord.respond(Method::Get, EVENT_USERS, event_users([2, 5]));
    discord.respond(Method::Get, EVENT_USERS, event_users([]));
    let http = client(&discord);

    let all = http
        .scheduled_event_users(GuildId::new(1).unwrap(), ScheduledEventId::new(9).unwrap())
        .with_member()
        .page_size(2)
        .collect()
        .await
        .unwrap();
    let ids: Vec<u64> = all.iter().map(|user| user.user_id.get()).collect();
    assert_eq!(ids, [1, 2, 5], "the repeated user is given once");

    let calls = discord.calls_to(Method::Get, EVENT_USERS);
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/guilds/1/scheduled-events/9/users?after=1&limit=2&with_member=true"
    );
    assert_eq!(
        calls[2].path_and_query,
        "/api/v10/guilds/1/scheduled-events/9/users?after=5&limit=2&with_member=true"
    );
    assert_eq!(calls.len(), 3, "the empty page ends the walk");
}

fn thread_members(ids: impl IntoIterator<Item = u64>) -> MockResponse {
    list(ids.into_iter().map(|id| {
        format!(
            r#"{{"id": "10", "user_id": "{id}", "join_timestamp": "2026-01-01T00:00:00Z",
            "flags": 0, "member": {{"user": {}, "roles": [], "joined_at": "2026-01-01T00:00:00Z",
            "deaf": false, "mute": false, "flags": 0, "pending": false}}}}"#,
            user(id)
        )
    }))
}

#[tokio::test(start_paused = true)]
async fn thread_members_are_walked_by_user_id() {
    let discord = MockDiscord::new();
    // Within a page Discord promises no order.
    discord.respond(Method::Get, THREAD_MEMBERS, thread_members([3, 1]));
    discord.respond(Method::Get, THREAD_MEMBERS, thread_members([5]));
    let http = client(&discord);

    let all = http
        .thread_members(ChannelId::new(10).unwrap())
        .page_size(2)
        .collect()
        .await
        .unwrap();
    let ids: Vec<u64> = all
        .iter()
        .map(|member| member.user_id.unwrap().get())
        .collect();
    assert_eq!(ids, [1, 3, 5]);
    assert!(all.iter().all(|member| member.member.is_some()));

    let calls = discord.calls_to(Method::Get, THREAD_MEMBERS);
    let paths: Vec<&str> = calls
        .iter()
        .map(|call| call.path_and_query.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "/api/v10/channels/10/thread-members?with_member=true&limit=2",
            "/api/v10/channels/10/thread-members?with_member=true&limit=2&after=3",
        ]
    );
}

fn subscriptions(ids: impl IntoIterator<Item = u64>) -> MockResponse {
    list(ids.into_iter().map(|id| {
        format!(
            r#"{{"id": "{id}", "user_id": "4", "sku_ids": ["7"], "entitlement_ids": [],
            "renewal_sku_ids": null, "current_period_start": "2026-01-01T00:00:00Z",
            "current_period_end": "2026-02-01T00:00:00Z", "status": 0, "canceled_at": null}}"#
        )
    }))
}

#[tokio::test(start_paused = true)]
async fn subscriptions_are_walked_for_one_user() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, SUBSCRIPTIONS, subscriptions([20, 21]));
    discord.respond(Method::Get, SUBSCRIPTIONS, subscriptions([30]));
    let http = client(&discord);

    let all = http
        .subscriptions(SkuId::new(7).unwrap(), UserId::new(4).unwrap())
        .page_size(2)
        .collect()
        .await
        .unwrap();
    let ids: Vec<u64> = all.iter().map(|item| item.id.get()).collect();
    assert_eq!(ids, [20, 21, 30]);

    let calls = discord.calls_to(Method::Get, SUBSCRIPTIONS);
    let paths: Vec<&str> = calls
        .iter()
        .map(|call| call.path_and_query.as_str())
        .collect();
    assert_eq!(
        paths,
        [
            "/api/v10/skus/7/subscriptions?user_id=4&after=1&limit=2",
            "/api/v10/skus/7/subscriptions?user_id=4&after=21&limit=2",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn page_bounds_end_a_walk_resumably_and_later_pages_go_in_the_background() {
    use rda_http::client::Priority;
    use rda_http::proxy::{PRIORITY_HEADER, RestProxy};

    let discord = MockDiscord::new();
    discord.respond(Method::Get, MEMBERS, members(1..=2));
    discord.respond(Method::Get, MEMBERS, members(3..=4));
    discord.respond(Method::Get, MEMBERS, members(5..=5));
    discord.respond(Method::Get, MEMBERS, members(6..=6));
    // Through a REST proxy, which is told each request's priority.
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .rest_proxy(RestProxy::new("http://127.0.0.1:9/api/v10/"))
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let guild = GuildId::new(1).unwrap();

    let mut first = http.guild_members(guild).page_size(2).max_pages(2);
    let mut ids = Vec::new();
    while let Some(member) = first.next().await {
        ids.push(member.unwrap().user.id.get());
    }
    assert_eq!(ids, [1, 2, 3, 4], "the last allowed page is still given");
    let cursor = first.checkpoint();
    assert!(!cursor.is_finished(), "{cursor}");

    let rest = http
        .guild_members(guild)
        .page_size(2)
        .resume(cursor)
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(rest.len(), 1);
    let realtime = http
        .guild_members(guild)
        .priority(Priority::Realtime)
        .collect()
        .await
        .unwrap();
    assert_eq!(realtime.len(), 1);

    let calls = discord.calls_to(Method::Get, MEMBERS);
    let priorities: Vec<&str> = calls
        .iter()
        .map(|call| call.headers[PRIORITY_HEADER].to_str().unwrap())
        .collect();
    assert_eq!(
        priorities,
        ["realtime", "background", "realtime", "realtime"],
        "only a pager's later pages go in the background by default"
    );
    assert_eq!(
        calls[2].path_and_query,
        "/api/v10/guilds/1/members?limit=2&after=4"
    );
}

//! Channel and thread helpers of `rda::ext` (purging, creating, editing
//! and deleting channels, threads and forum posts) against a mock Discord.

use std::sync::Arc;
use std::time::Duration;

use rda::ext::{ChannelIdExt as _, GuildIdExt as _};
use rda::model::permissions::Permissions;
use rda_base::time::Wall;
use rda_http::builders::poll::Poll;
use rda_http::builders::upload::Upload;
use rda_http::builders::{Embed, Reply};
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::channel::ThreadAutoArchiveDuration;
use rda_model::id::{ChannelId, GuildId, MessageId, RoleId, TagId, UserId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};
use serde_json::json;

const MESSAGES: &str = "/channels/{channel_id}/messages";
const BULK: &str = "/channels/{channel_id}/messages/bulk-delete";
const ONE: &str = "/channels/{channel_id}/messages/{message_id}";
const THREADS: &str = "/channels/{channel_id}/threads";
const CHANNEL: &str = "/channels/{channel_id}";
const GUILD_CHANNELS: &str = "/guilds/{guild_id}/channels";
const THREAD_MEMBER: &str = "/channels/{channel_id}/thread-members/{user_id}";
const TYPING: &str = "/channels/{channel_id}/typing";

/// 2026-06-01T00:00:00Z.
const NOW_MILLIS: i64 = 1_780_272_000_000;

fn client(discord: &MockDiscord) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(NOW_MILLIS))),
        )
        .unwrap();
    http
}

/// A message ID created `hours_ago` hours before [`NOW_MILLIS`].
fn snowflake(hours_ago: i64) -> MessageId {
    let millis = NOW_MILLIS - hours_ago * 3_600_000 - 1_420_070_400_000;
    MessageId::new(u64::try_from(millis).unwrap() << 22).unwrap()
}

fn messages(ids: &[MessageId]) -> MockResponse {
    let items: Vec<String> = ids
        .iter()
        .map(|id| {
            format!(
                r#"{{"id": "{id}", "channel_id": "10", "author": {{"id": "2", "username": "a",
                "discriminator": "0"}}, "content": "", "timestamp": "2026-01-01T00:00:00Z",
                "edited_timestamp": null, "tts": false, "mention_everyone": false,
                "mentions": [], "mention_roles": [], "attachments": [], "embeds": [],
                "pinned": false, "type": 0}}"#
            )
        })
        .collect();
    MockResponse::json(200, format!("[{}]", items.join(",")))
}

fn thread_json(archived: bool, locked: bool) -> String {
    json!({
        "id": "30", "type": 12, "guild_id": "9", "parent_id": "10", "owner_id": "2",
        "name": "ticket-alex", "flags": 0, "member_count": 0, "message_count": 0,
        "total_message_sent": 0, "rate_limit_per_user": 0,
        "thread_metadata": {"archived": archived, "auto_archive_duration": 1440,
            "archive_timestamp": "2026-05-31T00:00:00+00:00", "locked": locked}
    })
    .to_string()
}

fn text_channel_json() -> String {
    json!({
        "id": "40", "type": 0, "guild_id": "9", "name": "staff-room", "position": 3,
        "parent_id": "50", "flags": 0, "permission_overwrites": [], "topic": "Staff only"
    })
    .to_string()
}

fn body(call: &rda_test::mock::MockCall) -> serde_json::Value {
    serde_json::from_slice(&call.body).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_purge_stops_at_the_first_message_older_than_two_weeks() {
    let discord = MockDiscord::new();
    let recent = [snowflake(1), snowflake(5), snowflake(24 * 13)];
    let old = snowflake(24 * 15);
    let mut page = recent.to_vec();
    page.push(old);
    discord.respond(Method::Get, MESSAGES, messages(&page));
    discord.respond_always(Method::Post, BULK, MockResponse::no_content());
    let http = client(&discord);

    let deleted = ChannelId::new(10)
        .unwrap()
        .purge(&http, 10)
        .reason("Spam wave")
        .await
        .unwrap();

    assert_eq!(deleted, 3);
    let fetch = discord.calls_to(Method::Get, MESSAGES);
    assert_eq!(
        fetch[0].path_and_query,
        "/api/v10/channels/10/messages?limit=10"
    );
    let bulk = discord.calls_to(Method::Post, BULK);
    assert_eq!(bulk.len(), 1);
    let ids: Vec<String> = recent.iter().map(ToString::to_string).collect();
    assert_eq!(body(&bulk[0])["messages"], json!(ids));
    assert_eq!(bulk[0].headers["x-audit-log-reason"], "Spam%20wave");
    assert!(discord.calls_to(Method::Delete, ONE).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_purge_of_one_message_uses_the_normal_delete() {
    let discord = MockDiscord::new();
    discord.respond(Method::Get, MESSAGES, messages(&[snowflake(1)]));
    discord.respond_always(Method::Delete, ONE, MockResponse::no_content());
    let http = client(&discord);
    let channel = ChannelId::new(10).unwrap();

    assert_eq!(channel.purge(&http, 1).await.unwrap(), 1);
    assert!(discord.calls_to(Method::Post, BULK).is_empty());
    assert_eq!(discord.calls_to(Method::Delete, ONE).len(), 1);

    assert_eq!(
        channel.purge(&http, 0).await.unwrap(),
        0,
        "nothing is fetched"
    );
    assert_eq!(discord.calls_to(Method::Get, MESSAGES).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_thread_is_created_public_unless_private_with_its_options() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        THREADS,
        MockResponse::json(201, thread_json(false, false)),
    );
    let http = client(&discord);
    let channel = ChannelId::new(10).unwrap();

    channel.create_thread(&http, "notes").await.unwrap();
    let thread = channel
        .create_thread(&http, "ticket-alex")
        .private()
        .invitable(false)
        .auto_archive(ThreadAutoArchiveDuration::OneDay)
        .slowmode(Duration::from_secs(10))
        .reason("Ticket opened")
        .await
        .unwrap();

    assert_eq!(thread.id, ChannelId::new(30).unwrap());
    let calls = discord.calls_to(Method::Post, THREADS);
    assert_eq!(
        body(&calls[0]),
        json!({"name": "notes", "type": 11}),
        "the type is always sent: Discord's default is a private thread"
    );
    assert_eq!(
        body(&calls[1]),
        json!({"name": "ticket-alex", "type": 12, "invitable": false,
            "auto_archive_duration": 1440, "rate_limit_per_user": 10})
    );
    assert_eq!(calls[1].headers["x-audit-log-reason"], "Ticket%20opened");
}

#[tokio::test(start_paused = true)]
async fn bad_names_and_slowmodes_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let channel = ChannelId::new(10).unwrap();
    let guild = GuildId::new(9).unwrap();

    let empty = channel.create_thread(&http, "").await.unwrap_err();
    assert!(empty.is_user(), "{empty}");
    let long = guild
        .create_channel(&http, "x".repeat(101))
        .await
        .unwrap_err();
    assert!(long.is_user(), "{long}");
    let slow = channel
        .edit(&http)
        .slowmode(Duration::from_secs(21_601))
        .await
        .unwrap_err();
    assert!(slow.is_user(), "{slow}");
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn archiving_and_locking_send_one_thread_edit() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Patch,
        CHANNEL,
        MockResponse::json(200, thread_json(true, true)),
    );
    discord.respond_always(Method::Put, THREAD_MEMBER, MockResponse::no_content());
    discord.respond_always(Method::Delete, THREAD_MEMBER, MockResponse::no_content());
    let http = client(&discord);
    let thread = ChannelId::new(30).unwrap();
    let member = UserId::new(2).unwrap();

    thread.add_thread_member(&http, member).await.unwrap();
    thread
        .archive(&http)
        .locked(true)
        .reason("Ticket closed")
        .await
        .unwrap();
    thread.unarchive(&http).await.unwrap();
    thread.lock(&http).await.unwrap();
    thread.remove_thread_member(&http, member).await.unwrap();

    let edits = discord.calls_to(Method::Patch, CHANNEL);
    assert_eq!(body(&edits[0]), json!({"archived": true, "locked": true}));
    assert_eq!(edits[0].headers["x-audit-log-reason"], "Ticket%20closed");
    assert_eq!(body(&edits[1]), json!({"archived": false}));
    assert_eq!(body(&edits[2]), json!({"locked": true}));
    let added = discord.calls_to(Method::Put, THREAD_MEMBER);
    assert_eq!(
        added[0].path_and_query,
        "/api/v10/channels/30/thread-members/2"
    );
    assert_eq!(discord.calls_to(Method::Delete, THREAD_MEMBER).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_channel_is_created_with_its_kind_parent_and_overwrites() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        GUILD_CHANNELS,
        MockResponse::json(201, text_channel_json()),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let staff = RoleId::new(5).unwrap();

    let channel = guild
        .create_channel(&http, "staff-room")
        .parent(ChannelId::new(50).unwrap())
        .topic("Staff only")
        .nsfw(false)
        .position(3)
        .overwrite(guild.everyone_role(), |p| p.deny(Permissions::VIEW_CHANNEL))
        .overwrite(staff, |p| p.allow(Permissions::VIEW_CHANNEL))
        .overwrite(staff, |p| p.allow(Permissions::SEND_MESSAGES))
        .reason("Staff channel")
        .await
        .unwrap();
    guild
        .create_channel(&http, "Lounge")
        .voice()
        .user_limit(5)
        .await
        .unwrap();

    assert_eq!(channel.id, ChannelId::new(40).unwrap());
    let calls = discord.calls_to(Method::Post, GUILD_CHANNELS);
    assert_eq!(
        body(&calls[0]),
        json!({
            "name": "staff-room", "type": 0, "parent_id": "50", "topic": "Staff only",
            "nsfw": false, "position": 3,
            "permission_overwrites": [
                {"id": "9", "type": 0, "allow": "0", "deny": "1024"},
                {"id": "5", "type": 0, "allow": "3072", "deny": "0"}
            ]
        })
    );
    assert_eq!(calls[0].headers["x-audit-log-reason"], "Staff%20channel");
    assert_eq!(
        body(&calls[1]),
        json!({"name": "Lounge", "type": 2, "user_limit": 5})
    );
}

#[tokio::test(start_paused = true)]
async fn a_channel_is_edited_and_deleted_with_a_reason() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Patch,
        CHANNEL,
        MockResponse::json(200, text_channel_json()),
    );
    discord.respond_always(
        Method::Delete,
        CHANNEL,
        MockResponse::json(200, text_channel_json()),
    );
    discord.respond_always(Method::Post, TYPING, MockResponse::no_content());
    let http = client(&discord);
    let channel = ChannelId::new(40).unwrap();

    channel
        .edit(&http)
        .name("staff")
        .topic("")
        .slowmode(Duration::from_secs(30))
        .parent(ChannelId::new(51).unwrap())
        .reason("Reorganise")
        .await
        .unwrap();
    channel.typing(&http).await.unwrap();
    channel.delete(&http).reason("Not needed").await.unwrap();

    let edit = &discord.calls_to(Method::Patch, CHANNEL)[0];
    assert_eq!(
        body(edit),
        json!({"name": "staff", "topic": "", "rate_limit_per_user": 30, "parent_id": "51"})
    );
    assert_eq!(edit.headers["x-audit-log-reason"], "Reorganise");
    let delete = &discord.calls_to(Method::Delete, CHANNEL)[0];
    assert_eq!(delete.headers["x-audit-log-reason"], "Not%20needed");
    assert_eq!(discord.calls_to(Method::Post, TYPING).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn clearing_the_parent_sends_a_null_category() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Patch,
        CHANNEL,
        MockResponse::json(200, text_channel_json()),
    );
    let http = client(&discord);
    let channel = ChannelId::new(40).unwrap();
    let category = ChannelId::new(51).unwrap();

    channel.edit(&http).clear_parent().await.unwrap();
    channel
        .edit(&http)
        .clear_parent()
        .parent(category)
        .await
        .unwrap();
    channel
        .edit(&http)
        .parent(category)
        .clear_parent()
        .await
        .unwrap();

    let edits = discord.calls_to(Method::Patch, CHANNEL);
    assert_eq!(body(&edits[0]), json!({"parent_id": null}));
    assert_eq!(
        body(&edits[1]),
        json!({"parent_id": "51"}),
        "the later call wins"
    );
    assert_eq!(body(&edits[2]), json!({"parent_id": null}));
}

fn tag(id: u64) -> TagId {
    TagId::new(id).unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_forum_post_carries_its_first_message_and_tags() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        THREADS,
        MockResponse::json(201, thread_json(false, false)),
    );
    let http = client(&discord);
    let forum = ChannelId::new(10).unwrap();

    let post = forum
        .create_post(&http, "Bot does not answer")
        .content("Since the update it ignores commands.")
        .embed(Embed::new().title("Logs"))
        .tag(tag(7))
        .tag(tag(8))
        .tag(tag(7))
        .auto_archive(ThreadAutoArchiveDuration::SevenDay)
        .slowmode(Duration::from_secs(60))
        .reason("Support request")
        .await
        .unwrap();

    assert_eq!(post.id, ChannelId::new(30).unwrap());
    let call = &discord.calls_to(Method::Post, THREADS)[0];
    let sent = body(call);
    assert_eq!(sent["name"], "Bot does not answer");
    assert_eq!(
        sent["applied_tags"],
        json!(["7", "8"]),
        "repeats count once"
    );
    assert_eq!(sent["auto_archive_duration"], 10080);
    assert_eq!(sent["rate_limit_per_user"], 60);
    assert_eq!(
        sent["message"]["content"],
        "Since the update it ignores commands."
    );
    assert_eq!(sent["message"]["embeds"][0]["title"], "Logs");
    assert!(
        sent.get("type").is_none(),
        "a post is always a public thread"
    );
    assert_eq!(call.headers["x-audit-log-reason"], "Support%20request");
}

#[tokio::test(start_paused = true)]
async fn a_media_post_sends_its_files_inside_the_message() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        THREADS,
        MockResponse::json(201, thread_json(false, false)),
    );
    let http = client(&discord);

    ChannelId::new(10)
        .unwrap()
        .create_post(&http, "Sunset")
        .file(Upload::bytes("sunset.png", "png bytes").description("A sunset"))
        .await
        .unwrap();

    let call = &discord.calls_to(Method::Post, THREADS)[0];
    let content_type = call.headers["content-type"].to_str().unwrap();
    assert!(
        content_type.starts_with("multipart/form-data"),
        "{content_type}"
    );
    let sent = call.json();
    assert_eq!(sent["name"], "Sunset");
    assert_eq!(
        sent["message"]["attachments"],
        json!([{"id": 0, "filename": "sunset.png", "description": "A sunset"}])
    );
    assert!(sent.get("attachments").is_none());
}

#[tokio::test(start_paused = true)]
async fn bad_posts_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let forum = ChannelId::new(10).unwrap();

    let empty = forum.create_post(&http, "Question").await.unwrap_err();
    assert!(empty.is_user(), "{empty}");
    let blank = forum
        .create_post(&http, "Question")
        .content("")
        .await
        .unwrap_err();
    assert!(blank.is_user(), "{blank}");
    let nameless = forum
        .create_post(&http, "")
        .content("Hi")
        .await
        .unwrap_err();
    assert!(nameless.is_user(), "{nameless}");
    let tagged = forum
        .create_post(&http, "Question")
        .content("Hi")
        .tags((1..=6).map(tag))
        .await
        .unwrap_err();
    assert!(tagged.is_user(), "{tagged}");
    let poll = forum
        .create_post(&http, "Vote")
        .message(
            Reply::new()
                .content("Vote")
                .poll(Poll::new("Which?").answer("A").answer("B")),
        )
        .await
        .unwrap_err();
    assert!(poll.is_user(), "{poll}");
    let retagged = ChannelId::new(30)
        .unwrap()
        .edit_thread(&http)
        .tags((1..=6).map(tag))
        .await
        .unwrap_err();
    assert!(retagged.is_user(), "{retagged}");
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_post_edit_replaces_or_removes_its_tags() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Patch,
        CHANNEL,
        MockResponse::json(200, thread_json(true, false)),
    );
    let http = client(&discord);
    let post = ChannelId::new(30).unwrap();

    post.edit_thread(&http)
        .tags([tag(8), tag(9)])
        .archived(true)
        .await
        .unwrap();
    post.edit_thread(&http).tags([]).await.unwrap();

    let edits = discord.calls_to(Method::Patch, CHANNEL);
    assert_eq!(
        body(&edits[0]),
        json!({"applied_tags": ["8", "9"], "archived": true})
    );
    assert_eq!(body(&edits[1]), json!({"applied_tags": []}));
}

const THREAD_ME: &str = "/channels/{channel_id}/thread-members/@me";
const ACTIVE_THREADS: &str = "/guilds/{guild_id}/threads/active";

#[tokio::test(start_paused = true)]
async fn the_bot_joins_and_leaves_threads_and_lists_active_ones() {
    let discord = MockDiscord::new();
    discord.respond(Method::Put, THREAD_ME, MockResponse::no_content());
    discord.respond(Method::Delete, THREAD_ME, MockResponse::no_content());
    discord.respond(
        Method::Get,
        ACTIVE_THREADS,
        MockResponse::json(
            200,
            r#"{"threads": [{"id": "31", "type": 11, "guild_id": "9", "name": "a thread",
                "parent_id": "30", "owner_id": "2", "message_count": 1, "member_count": 1,
                "flags": 0, "rate_limit_per_user": 0, "last_message_id": null,
                "total_message_sent": 1, "thread_metadata": {"archived": false,
                "auto_archive_duration": 1440, "archive_timestamp": "2026-01-02T03:04:05Z",
                "locked": false}}],
            "members": [{"id": "31", "user_id": "1", "join_timestamp": "2026-01-02T03:04:05Z",
                "flags": 0}],
            "has_more": false}"#,
        ),
    );
    let http = client(&discord);
    let thread = ChannelId::new(31).unwrap();

    thread.join_thread(&http).await.unwrap();
    thread.leave_thread(&http).await.unwrap();
    let active = GuildId::new(9)
        .unwrap()
        .active_threads(&http)
        .await
        .unwrap();
    assert_eq!(active.threads.len(), 1);
    assert_eq!(active.members.len(), 1);
    assert_eq!(
        discord.routes(),
        [
            format!("PUT {THREAD_ME}"),
            format!("DELETE {THREAD_ME}"),
            format!("GET {ACTIVE_THREADS}"),
        ]
    );
}

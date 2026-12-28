//! Moderation helpers of `rda::ext` and audit log reasons against a mock
//! Discord.

use std::sync::Arc;
use std::time::Duration;

use rda::ext::GuildIdExt as _;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::audit_log::AuditLogActionType;
use rda_model::id::{GuildId, UserId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const BULK_BAN: &str = "/guilds/{guild_id}/bulk-ban";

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

fn users(range: std::ops::RangeInclusive<u64>) -> Vec<UserId> {
    range.map(|id| UserId::new(id).unwrap()).collect()
}

fn ids(json: &serde_json::Value) -> Vec<u64> {
    json.as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().parse().unwrap())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_bulk_ban_that_stops_halfway_says_who_is_banned() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        BULK_BAN,
        MockResponse::json(200, r#"{"banned_users": ["1", "2"], "failed_users": []}"#),
    );
    discord.respond(
        Method::Post,
        BULK_BAN,
        MockResponse::error(403, 50013, "Missing Permissions"),
    );
    let outcome = GuildId::new(9)
        .unwrap()
        .bulk_ban(&client(&discord), users(1..=250))
        .confirm()
        .await
        .unwrap();
    assert_eq!(outcome.ok.len(), 2);
    assert_eq!(outcome.failed, users(201..=250));
}

#[tokio::test(start_paused = true)]
async fn a_bulk_ban_sends_batches_of_200_with_the_reason() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        BULK_BAN,
        MockResponse::json(
            200,
            r#"{"banned_users": ["1", "2"], "failed_users": ["3"]}"#,
        ),
    );
    let http = client(&discord);
    let mut list = users(1..=250);
    list.push(UserId::new(1).unwrap());

    let outcome = GuildId::new(9)
        .unwrap()
        .bulk_ban(&http, list)
        .delete_messages(Duration::from_secs(3600))
        .reason("Raid: spam links / 50%")
        .confirm()
        .await
        .unwrap();

    let calls = discord.calls_to(Method::Post, BULK_BAN);
    assert_eq!(calls.len(), 2, "250 distinct users need two requests");
    let first: serde_json::Value = serde_json::from_slice(&calls[0].body).unwrap();
    let second: serde_json::Value = serde_json::from_slice(&calls[1].body).unwrap();
    assert_eq!(ids(&first["user_ids"]).len(), 200);
    assert_eq!(ids(&second["user_ids"]), (201..=250).collect::<Vec<_>>());
    assert_eq!(first["delete_message_seconds"], 3600);
    assert_eq!(
        calls[0].headers["x-audit-log-reason"], "Raid%3A%20spam%20links%20%2F%2050%25",
        "the reason is sent URL-encoded"
    );
    assert_eq!(outcome.ok.len(), 4, "both answers are merged");
    assert_eq!(outcome.failed.len(), 2);
}

#[tokio::test(start_paused = true)]
async fn nobody_banned_is_an_outcome_not_an_error() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        BULK_BAN,
        MockResponse::error(500, 500_000, "Failed to ban users"),
    );
    let http = client(&discord);
    let outcome = GuildId::new(9)
        .unwrap()
        .bulk_ban(&http, users(1..=2))
        .await
        .unwrap();
    assert!(outcome.ok.is_empty());
    assert_eq!(outcome.failed, users(1..=2));
    assert!(
        discord.calls_to(Method::Post, BULK_BAN)[0]
            .headers
            .get("x-audit-log-reason")
            .is_none(),
        "no reason, no header"
    );
}

#[tokio::test(start_paused = true)]
async fn invalid_settings_send_nothing() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let too_long = guild
        .bulk_ban(&http, users(1..=1))
        .delete_messages(Duration::from_secs(8 * 24 * 3600))
        .await;
    assert!(too_long.unwrap_err().is_user());
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_long_reason_is_cut_and_the_ban_still_happens() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Put, BAN, MockResponse::no_content());
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let user = UserId::new(5).unwrap();
    for length in [512, 513, 2000] {
        let reason = "x".repeat(length);
        guild.ban(&http, user).reason(reason).await.unwrap();
    }
    let sent = |call: usize| {
        let calls = discord.calls_to(Method::Put, BAN);
        calls[call].headers["x-audit-log-reason"].clone()
    };
    assert_eq!(sent(0), "x".repeat(512).as_str());
    // The ellipsis is one character and three encoded bytes.
    let cut = format!("{}%E2%80%A6", "x".repeat(511));
    assert_eq!(sent(1), cut.as_str());
    assert_eq!(sent(2), cut.as_str());
}

const BAN: &str = "/guilds/{guild_id}/bans/{user_id}";
const MEMBER: &str = "/guilds/{guild_id}/members/{user_id}";
const MEMBER_JSON: &str = r#"{"user": {"id": "5", "username": "a", "discriminator": "0"},
    "roles": [], "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false, "flags": 0}"#;

#[tokio::test(start_paused = true)]
async fn ban_kick_and_timeout_send_their_requests() {
    let discord = MockDiscord::new();
    discord.respond(Method::Put, BAN, MockResponse::no_content());
    discord.respond(Method::Delete, MEMBER, MockResponse::no_content());
    discord.respond_always(Method::Patch, MEMBER, MockResponse::json(200, MEMBER_JSON));
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let user = UserId::new(5).unwrap();

    guild
        .ban(&http, user)
        .delete_messages(Duration::from_secs(60))
        .reason("Spam")
        .await
        .unwrap();
    let ban = &discord.calls_to(Method::Put, BAN)[0];
    let body: serde_json::Value = serde_json::from_slice(&ban.body).unwrap();
    assert_eq!(body["delete_message_seconds"], 60);
    assert_eq!(ban.headers["x-audit-log-reason"], "Spam");

    discord.respond(Method::Delete, BAN, MockResponse::no_content());
    guild.unban(&http, user).reason("Appeal").await.unwrap();
    let unban = &discord.calls_to(Method::Delete, BAN)[0];
    assert!(unban.body.is_empty(), "an unban sends no body");
    assert_eq!(unban.headers["x-audit-log-reason"], "Appeal");

    guild.kick(&http, user).await.unwrap();
    assert_eq!(discord.calls_to(Method::Delete, MEMBER).len(), 1);

    // The test clock stands at the Unix epoch.
    guild
        .timeout(&http, user, Duration::from_secs(600))
        .await
        .unwrap();
    guild.remove_timeout(&http, user).await.unwrap();
    let patches = discord.calls_to(Method::Patch, MEMBER);
    let set: serde_json::Value = serde_json::from_slice(&patches[0].body).unwrap();
    let cleared: serde_json::Value = serde_json::from_slice(&patches[1].body).unwrap();
    assert_eq!(
        set["communication_disabled_until"],
        "1970-01-01T00:10:00.000+00:00"
    );
    assert!(cleared["communication_disabled_until"].is_null());
    assert!(
        cleared.get("communication_disabled_until").is_some(),
        "sent as null"
    );
}

const MEMBER_ROLE: &str = "/guilds/{guild_id}/members/{user_id}/roles/{role_id}";
const ME: &str = "/guilds/{guild_id}/members/@me";

#[tokio::test(start_paused = true)]
async fn roles_and_nicknames_send_their_requests() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Put, MEMBER_ROLE, MockResponse::no_content());
    discord.respond_always(Method::Delete, MEMBER_ROLE, MockResponse::no_content());
    discord.respond_always(Method::Patch, MEMBER, MockResponse::json(200, MEMBER_JSON));
    discord.respond_always(Method::Patch, ME, MockResponse::json(200, MEMBER_JSON));
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let user = UserId::new(5).unwrap();
    let role = rda_model::id::RoleId::new(7).unwrap();

    guild
        .add_role(&http, user, role)
        .reason("Verified")
        .await
        .unwrap();
    guild.remove_role(&http, user, role).await.unwrap();
    let added = &discord.calls_to(Method::Put, MEMBER_ROLE)[0];
    assert_eq!(added.path_and_query, "/api/v10/guilds/9/members/5/roles/7");
    assert_eq!(added.headers["x-audit-log-reason"], "Verified");
    let removed = &discord.calls_to(Method::Delete, MEMBER_ROLE)[0];
    assert_eq!(
        removed.path_and_query,
        "/api/v10/guilds/9/members/5/roles/7"
    );
    assert!(removed.headers.get("x-audit-log-reason").is_none());

    guild
        .set_nickname(&http, user, Some("Klaus"))
        .reason("Policy")
        .await
        .unwrap();
    guild.set_nickname(&http, user, None).await.unwrap();
    guild.set_nickname(&http, user, Some("")).await.unwrap();
    let patches = discord.calls_to(Method::Patch, MEMBER);
    let bodies: Vec<serde_json::Value> = patches
        .iter()
        .map(|call| serde_json::from_slice(&call.body).unwrap())
        .collect();
    assert_eq!(bodies[0], serde_json::json!({"nick": "Klaus"}));
    assert_eq!(patches[0].headers["x-audit-log-reason"], "Policy");
    assert_eq!(
        bodies[1],
        serde_json::json!({"nick": null}),
        "None removes it"
    );
    assert_eq!(
        bodies[2],
        serde_json::json!({"nick": null}),
        "empty removes it"
    );

    guild.set_my_nickname(&http, Some("Helfer")).await.unwrap();
    let me = &discord.calls_to(Method::Patch, ME)[0];
    assert_eq!(me.path_and_query, "/api/v10/guilds/9/members/@me");
    let body: serde_json::Value = serde_json::from_slice(&me.body).unwrap();
    assert_eq!(body, serde_json::json!({"nick": "Helfer"}));
}

#[tokio::test(start_paused = true)]
async fn nicknames_longer_than_32_characters_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let long = "\u{00dc}".repeat(33);
    let error = guild
        .set_nickname(&http, UserId::new(5).unwrap(), Some(&long))
        .await
        .unwrap_err();
    assert!(error.is_user(), "{error}");
    let error = guild.set_my_nickname(&http, Some(&long)).await.unwrap_err();
    assert!(error.is_user(), "{error}");
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn timeouts_beyond_28_days_are_refused_before_sending() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    let user = UserId::new(5).unwrap();
    for duration in [Duration::ZERO, Duration::from_secs(28 * 24 * 3600 + 1)] {
        let error = guild.timeout(&http, user, duration).await.unwrap_err();
        assert!(error.is_user(), "{error}");
    }
    let error = guild
        .ban(&http, user)
        .delete_messages(Duration::from_secs(8 * 24 * 3600))
        .await
        .unwrap_err();
    assert!(error.is_user(), "{error}");
    assert!(discord.calls().is_empty());
}

const GUILD_FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");

#[tokio::test(start_paused = true)]
async fn the_guild_helpers_find_the_owner_and_the_bot_and_leave() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        "/guilds/{guild_id}",
        MockResponse::json(200, GUILD_FIXTURE),
    );
    discord.respond(
        Method::Get,
        "/users/@me",
        MockResponse::json(
            200,
            r#"{"id": "7", "username": "bot", "discriminator": "0", "avatar": null, "global_name": null, "flags": 0, "public_flags": 0, "bot": true, "mfa_enabled": true, "premium_type": 0, "locale": "en-US"}"#,
        ),
    );
    discord.respond_always(Method::Get, MEMBER, MockResponse::json(200, MEMBER_JSON));
    discord.respond(
        Method::Delete,
        "/users/@me/guilds/{guild_id}",
        MockResponse::no_content(),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();

    guild.fetch_owner(&http).await.unwrap();
    guild.fetch_me(&http).await.unwrap();
    let members = discord.calls_to(Method::Get, MEMBER);
    assert!(
        members[0]
            .path_and_query
            .ends_with("/members/80351110224678912"),
        "{}",
        members[0].path_and_query
    );
    assert!(
        members[1].path_and_query.ends_with("/members/7"),
        "{}",
        members[1].path_and_query
    );

    guild.leave(&http).await.unwrap();
    assert_eq!(
        discord
            .calls_to(Method::Delete, "/users/@me/guilds/{guild_id}")
            .len(),
        1
    );
}

const PRUNE: &str = "/guilds/{guild_id}/prune";
const SEARCH: &str = "/guilds/{guild_id}/members/search";

fn roles(ids: &[u64]) -> Vec<rda_model::id::RoleId> {
    ids.iter()
        .map(|id| rda_model::id::RoleId::new(*id).unwrap())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_dry_run_counts_with_a_query_and_a_prune_posts_a_body() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        PRUNE,
        MockResponse::json(200, r#"{"pruned": 12}"#),
    );
    discord.respond(
        Method::Post,
        PRUNE,
        MockResponse::json(200, r#"{"pruned": 12}"#),
    );
    discord.respond(
        Method::Post,
        PRUNE,
        MockResponse::json(200, r#"{"pruned": null}"#),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();

    let count = guild
        .prune(&http)
        .days(14)
        .include_roles(roles(&[3, 4, 3]))
        .reason("Ignored by a dry run")
        .dry_run()
        .await
        .unwrap();
    assert_eq!(count, 12);
    let preview = &discord.calls_to(Method::Get, PRUNE)[0];
    assert_eq!(
        preview.path_and_query,
        "/api/v10/guilds/9/prune?days=14&include_roles=3%2C4"
    );
    assert!(preview.headers.get("x-audit-log-reason").is_none());

    let pruned = guild
        .prune(&http)
        .days(14)
        .include_roles(roles(&[3]))
        .reason("Cleanup")
        .confirm()
        .await
        .unwrap();
    assert_eq!(pruned, Some(12));
    let calls = discord.calls_to(Method::Post, PRUNE);
    let body: serde_json::Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({"days": 14, "include_roles": ["3"]}),
        "compute_prune_count is left at Discord's default"
    );
    assert_eq!(calls[0].headers["x-audit-log-reason"], "Cleanup");

    let uncounted = guild
        .prune(&http)
        .compute_prune_count(false)
        .confirm()
        .await
        .unwrap();
    assert_eq!(uncounted, None);
    let body: serde_json::Value =
        serde_json::from_slice(&discord.calls_to(Method::Post, PRUNE)[1].body).unwrap();
    assert_eq!(body, serde_json::json!({"compute_prune_count": false}));
}

#[tokio::test(start_paused = true)]
async fn prune_and_search_settings_out_of_range_send_nothing() {
    let discord = MockDiscord::new();
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    for days in [0, 31] {
        let error = guild.prune(&http).days(days).await.unwrap_err();
        assert!(error.is_user(), "{error}");
        let error = guild.prune(&http).days(days).dry_run().await.unwrap_err();
        assert!(error.is_user(), "{error}");
    }
    let many: Vec<u64> = (1..=101).collect();
    let error = guild
        .prune(&http)
        .include_roles(roles(&many))
        .await
        .unwrap_err();
    assert!(error.is_user(), "{error}");

    for limit in [0, 1001] {
        let error = guild
            .search_members(&http, "alex")
            .limit(limit)
            .await
            .unwrap_err();
        assert!(error.is_user(), "{error}");
    }
    for query in [String::new(), "a".repeat(101)] {
        let error = guild.search_members(&http, query).await.unwrap_err();
        assert!(error.is_user(), "{error}");
    }
    assert!(discord.calls().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_member_search_sends_the_query_and_limit() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        SEARCH,
        MockResponse::json(200, format!("[{MEMBER_JSON}]")),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();

    let members = guild
        .search_members(&http, "Über & co")
        .limit(1000)
        .await
        .unwrap();
    assert_eq!(members.len(), 1);
    guild.search_members(&http, "a").await.unwrap();
    let calls = discord.calls_to(Method::Get, SEARCH);
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/guilds/9/members/search?query=%C3%9Cber%20%26%20co&limit=1000"
    );
    assert_eq!(
        calls[1].path_and_query, "/api/v10/guilds/9/members/search?query=a&limit=25",
        "25 when no limit is set, not Discord's single member"
    );
}

const AUDIT_LOG: &str = "/guilds/{guild_id}/audit-logs";

/// An audit log page with entries `ids` (newest first), all bans.
fn audit_page(ids: &[u64]) -> String {
    let entries: Vec<String> = ids
        .iter()
        .map(|id| {
            format!(
                r#"{{"id": "{id}", "action_type": 22, "user_id": "5", "target_id": "6", "reason": "Spam"}}"#
            )
        })
        .collect();
    format!(
        r#"{{"audit_log_entries": [{}], "users": [], "webhooks": [], "integrations": [],
        "threads": [], "application_commands": [], "auto_moderation_rules": [],
        "guild_scheduled_events": []}}"#,
        entries.join(",")
    )
}

#[tokio::test(start_paused = true)]
async fn the_audit_log_pages_newest_first_and_stops_on_a_short_page() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        AUDIT_LOG,
        MockResponse::json(200, audit_page(&[50, 40])),
    );
    // A repeated boundary entry is dropped.
    discord.respond(
        Method::Get,
        AUDIT_LOG,
        MockResponse::json(200, audit_page(&[40, 30])),
    );
    discord.respond(
        Method::Get,
        AUDIT_LOG,
        MockResponse::json(200, audit_page(&[20])),
    );
    let http = client(&discord);
    let mut log = GuildId::new(9)
        .unwrap()
        .audit_log(&http)
        .user(UserId::new(5).unwrap())
        .action(AuditLogActionType::MemberBanAdd)
        .target(UserId::new(6).unwrap())
        .page_size(2);

    let mut seen = Vec::new();
    while let Some(entry) = log.next().await {
        let entry = entry.unwrap();
        assert_eq!(entry.action_type, Some(AuditLogActionType::MemberBanAdd));
        seen.push(entry.id.get());
    }
    assert_eq!(seen, [50, 40, 30, 20]);
    assert_eq!(log.cursor().map(|id| id.get()), Some(20));
    let calls = discord.calls_to(Method::Get, AUDIT_LOG);
    assert_eq!(calls.len(), 3, "the short third page ends the log");
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/guilds/9/audit-logs?limit=2&user_id=5&target_id=6&action_type=22"
    );
    assert!(calls[1].path_and_query.ends_with("&before=40"));
    assert!(calls[2].path_and_query.ends_with("&before=30"));
    assert!(log.next().await.is_none(), "an ended pager stays ended");
    assert_eq!(discord.calls().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn the_audit_log_honours_limit_before_and_after() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        AUDIT_LOG,
        MockResponse::json(200, audit_page(&[90, 80, 70])),
    );
    discord.respond(
        Method::Get,
        AUDIT_LOG,
        MockResponse::json(200, audit_page(&[60, 50, 40])),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();

    let entry = |id| rda_model::id::AuditLogEntryId::new(id).unwrap();
    let mut log = guild
        .audit_log(&http)
        .before(entry(100))
        .after(entry(55))
        .page_size(3);
    let first = log.next_page().await.unwrap().unwrap();
    assert_eq!(first.audit_log_entries.len(), 3);
    let second = log.next_page().await.unwrap().unwrap();
    let ids: Vec<u64> = second
        .audit_log_entries
        .iter()
        .map(|e| e.id.get())
        .collect();
    assert_eq!(ids, [60], "entries at or below `after` are dropped");
    assert!(
        log.next_page().await.unwrap().is_none(),
        "`after` ends the log"
    );
    let calls = discord.calls_to(Method::Get, AUDIT_LOG);
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0].path_and_query,
        "/api/v10/guilds/9/audit-logs?limit=3&before=100"
    );
    assert!(
        !calls[0].path_and_query.contains("after"),
        "`after` would flip the order"
    );

    discord.respond(
        Method::Get,
        AUDIT_LOG,
        MockResponse::json(200, audit_page(&[90, 80])),
    );
    let mut log = guild.audit_log(&http).limit(2);
    assert!(log.next().await.is_some());
    assert!(log.next().await.is_some());
    assert!(
        log.next().await.is_none(),
        "the limit ends the log without a request"
    );
    let last = discord.calls_to(Method::Get, AUDIT_LOG).pop().unwrap();
    assert_eq!(last.path_and_query, "/api/v10/guilds/9/audit-logs?limit=2");
    assert_eq!(discord.calls().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn an_empty_audit_log_and_a_bad_page_size() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        AUDIT_LOG,
        MockResponse::json(200, audit_page(&[])),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();
    assert!(guild.audit_log(&http).next().await.is_none());

    for size in [0, 101] {
        let mut log = guild.audit_log(&http).page_size(size);
        assert!(log.next().await.unwrap().is_err());
        assert!(log.next().await.is_none(), "the pager ends after an error");
    }
    assert_eq!(discord.calls().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_audit_log_takes_time_bounds_as_snowflakes() {
    use rda_model::timestamp::Timestamp;

    // discord: developers/reference.mdx, snowflake = (ms - 1420070400000) << 22.
    let at = |millis: i64| u64::try_from(millis - 1_420_070_400_000).unwrap() << 22;
    let start: Timestamp = "2026-05-02T00:00:00Z".parse().unwrap();
    let since: Timestamp = "2026-05-01T00:00:00Z".parse().unwrap();
    let (start_ms, since_ms) = (start.as_unix_millis(), since.as_unix_millis());

    let discord = MockDiscord::new();
    // Newest first: two entries inside the range, one made exactly at
    // `since` (not strictly after it) and one older.
    let page = [
        at(start_ms - 1),
        at(since_ms + 1),
        at(since_ms),
        at(since_ms - 5),
    ];
    discord.respond(
        Method::Get,
        AUDIT_LOG,
        MockResponse::json(200, audit_page(&page)),
    );
    let http = client(&discord);
    let entries = {
        let mut log = GuildId::new(9)
            .unwrap()
            .audit_log(&http)
            .before(start)
            .after(since)
            .page_size(4);
        let mut seen = Vec::new();
        while let Some(entry) = log.next().await {
            seen.push(entry.unwrap().id.get());
        }
        assert!(
            log.checkpoint().is_finished(),
            "the `after` time ends the walk"
        );
        seen
    };
    assert_eq!(entries, [at(start_ms - 1), at(since_ms + 1)]);
    let calls = discord.calls_to(Method::Get, AUDIT_LOG);
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].path_and_query,
        format!(
            "/api/v10/guilds/9/audit-logs?limit=4&before={}",
            at(start_ms)
        ),
        "`before` a time is the first snowflake of its millisecond"
    );
}

#[tokio::test(start_paused = true)]
async fn the_audit_log_resumes_from_a_checkpoint() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Get,
        AUDIT_LOG,
        MockResponse::json(200, audit_page(&[90, 80, 70])),
    );
    discord.respond(
        Method::Get,
        AUDIT_LOG,
        MockResponse::error(403, 50013, "Missing Permissions"),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();

    let mut log = guild.audit_log(&http).page_size(3).limit(2);
    assert_eq!(log.next().await.unwrap().unwrap().id.get(), 90);
    assert_eq!(log.next().await.unwrap().unwrap().id.get(), 80);
    assert!(log.next().await.is_none(), "the limit is reached");
    let checkpoint = log.checkpoint();
    assert_eq!(
        checkpoint.to_string(),
        "id:80",
        "entry 70 was fetched, not read"
    );

    let mut log = guild
        .audit_log(&http)
        .page_size(3)
        .resume(checkpoint.to_string().parse().unwrap())
        .unwrap();
    assert!(log.next().await.unwrap().is_err());
    assert!(log.next().await.is_none(), "the pager ends after an error");
    assert_eq!(log.checkpoint(), checkpoint, "an error keeps the position");
    let calls = discord.calls_to(Method::Get, AUDIT_LOG);
    assert_eq!(calls.len(), 2);
    assert!(
        calls[1].path_and_query.ends_with("?limit=3&before=80"),
        "{}",
        calls[1].path_and_query
    );
}

fn guild_with_members(count: u64) -> String {
    GUILD_FIXTURE.replacen(
        "{\n",
        &format!(
            "{{\n  \"approximate_member_count\": {count}, \"approximate_presence_count\": 1,\n"
        ),
        1,
    )
}

#[tokio::test(start_paused = true)]
async fn mass_prunes_and_bans_need_confirmation() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        PRUNE,
        MockResponse::json(200, r#"{"pruned": 30}"#),
    );
    discord.respond_always(
        Method::Get,
        "/guilds/{guild_id}",
        MockResponse::json(200, guild_with_members(100)),
    );
    discord.respond_always(
        Method::Post,
        PRUNE,
        MockResponse::json(200, r#"{"pruned": 30}"#),
    );
    discord.respond_always(
        Method::Post,
        BULK_BAN,
        MockResponse::json(200, r#"{"banned_users": [], "failed_users": []}"#),
    );
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();

    // 30 of 100 members is more than 20%.
    let error = guild.prune(&http).days(1).await.unwrap_err();
    assert!(error.is_user(), "{error}");
    assert!(error.to_string().contains("30 of about 100"), "{error}");
    let error = guild.bulk_ban(&http, users(1..=25)).await.unwrap_err();
    assert!(error.to_string().contains("25 of about 100"), "{error}");
    // A confirmation withdrawn with `confirm_if(false)` checks again.
    let error = guild
        .prune(&http)
        .days(1)
        .confirm()
        .confirm_if(false)
        .await
        .unwrap_err();
    assert!(error.is_user(), "{error}");
    let error = guild
        .bulk_ban(&http, users(1..=25))
        .confirm()
        .confirm_if(false)
        .await
        .unwrap_err();
    assert!(error.is_user(), "{error}");
    assert!(
        discord.calls_to(Method::Post, PRUNE).is_empty(),
        "nobody pruned"
    );
    assert!(
        discord.calls_to(Method::Post, BULK_BAN).is_empty(),
        "nobody banned"
    );

    // Confirmed, or small enough, they go ahead.
    guild.prune(&http).days(1).confirm().await.unwrap();
    guild.prune(&http).days(1).confirm_if(true).await.unwrap();
    guild.bulk_ban(&http, users(1..=20)).await.unwrap();
    guild.bulk_ban(&http, users(1..=3)).await.unwrap();
    guild
        .bulk_ban(&http, users(1..=25))
        .confirm_if(true)
        .await
        .unwrap();
    assert_eq!(discord.calls_to(Method::Post, PRUNE).len(), 2);
    assert_eq!(discord.calls_to(Method::Post, BULK_BAN).len(), 3);
}

#[tokio::test(start_paused = true)]
async fn audit_log_entries_without_an_action_type_are_skipped() {
    let discord = MockDiscord::new();
    let page = audit_page(&[50, 40]).replacen(r#""action_type": 22"#, r#""action_type": null"#, 1);
    discord.respond(
        Method::Get,
        AUDIT_LOG,
        MockResponse::json(200, page.clone()),
    );
    discord.respond(Method::Get, AUDIT_LOG, MockResponse::json(200, page));
    let http = client(&discord);
    let guild = GuildId::new(9).unwrap();

    let mut log = guild.audit_log(&http);
    let mut seen = Vec::new();
    while let Some(entry) = log.next().await {
        seen.push(entry.unwrap().id.get());
    }
    assert_eq!(seen, [40], "the untyped entry 50 is skipped, not an error");

    let whole = guild.audit_log(&http).next_page().await.unwrap().unwrap();
    assert_eq!(whole.audit_log_entries.len(), 2, "pages keep it");
    assert_eq!(whole.audit_log_entries[0].action_type, None);
}

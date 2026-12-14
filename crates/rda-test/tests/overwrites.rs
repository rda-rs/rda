//! `ChannelIdExt::edit_overwrite` against a mock Discord: edits merge
//! with the channel's current overwrite.

use std::sync::Arc;

use rda::ext::ChannelIdExt as _;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::{ChannelId, RoleId, UserId};
use rda_model::permissions::Permissions;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};
use serde_json::{Value, json};

const CHANNEL: &str = "/channels/{channel_id}";
const OVERWRITE: &str = "/channels/{channel_id}/permissions/{overwrite_id}";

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

/// Channel 20 where role 5 is allowed View Channel (1024) and Send
/// Messages (2048) and denied Embed Links (16384).
fn mock_channel(discord: &MockDiscord) {
    let channel = json!({
        "id": "20", "type": 0, "guild_id": "9", "name": "general", "position": 0,
        "parent_id": null, "flags": 0,
        "permission_overwrites": [
            {"id": "5", "type": 0, "allow": "3072", "deny": "16384"}
        ]
    });
    discord.respond_always(
        Method::Get,
        CHANNEL,
        MockResponse::json(200, channel.to_string()),
    );
    discord.respond_always(Method::Put, OVERWRITE, MockResponse::no_content());
    discord.respond_always(Method::Delete, OVERWRITE, MockResponse::no_content());
}

#[tokio::test(start_paused = true)]
async fn an_edit_keeps_what_it_does_not_mention() {
    let discord = MockDiscord::new();
    mock_channel(&discord);
    let http = client(&discord);
    let channel = ChannelId::new(20).unwrap();

    let merged = channel
        .edit_overwrite(&http, RoleId::new(5).unwrap(), |p| {
            p.deny(Permissions::SEND_MESSAGES)
                .inherit(Permissions::EMBED_LINKS)
        })
        .reason("Read only")
        .await
        .unwrap()
        .unwrap();

    assert_eq!(merged.allow, Permissions::VIEW_CHANNEL);
    assert_eq!(merged.deny, Permissions::SEND_MESSAGES);
    let calls = discord.calls_to(Method::Put, OVERWRITE);
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0]
            .path_and_query
            .ends_with("/channels/20/permissions/5")
    );
    assert_eq!(calls[0].headers["x-audit-log-reason"], "Read%20only");
    let body: Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!(body, json!({"allow": "1024", "deny": "2048", "type": 0}));
}

#[tokio::test(start_paused = true)]
async fn an_emptied_overwrite_is_deleted_and_a_new_one_is_created() {
    let discord = MockDiscord::new();
    mock_channel(&discord);
    let http = client(&discord);
    let channel = ChannelId::new(20).unwrap();
    let all = Permissions::VIEW_CHANNEL | Permissions::SEND_MESSAGES | Permissions::EMBED_LINKS;

    let removed = channel
        .edit_overwrite(&http, RoleId::new(5).unwrap(), |p| p.inherit(all))
        .await
        .unwrap();
    assert_eq!(removed, None);
    assert_eq!(discord.calls_to(Method::Delete, OVERWRITE).len(), 1);
    assert!(discord.calls_to(Method::Put, OVERWRITE).is_empty());

    // A member without an overwrite gets a new one.
    let created = channel
        .edit_overwrite(&http, UserId::new(6).unwrap(), |p| {
            p.allow(Permissions::SEND_MESSAGES)
        })
        .await
        .unwrap();
    assert!(created.is_some());
    let calls = discord.calls_to(Method::Put, OVERWRITE);
    let body: Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!(body, json!({"allow": "2048", "deny": "0", "type": 1}));

    // Changing nothing sends nothing.
    channel
        .edit_overwrite(&http, RoleId::new(5).unwrap(), |p| {
            p.allow(Permissions::VIEW_CHANNEL)
        })
        .await
        .unwrap();
    assert_eq!(discord.calls_to(Method::Put, OVERWRITE).len(), 1);
}

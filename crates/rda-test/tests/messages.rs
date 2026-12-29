//! Message operations of `rda::ext` against a mock Discord.

use std::sync::Arc;

use rda::ext::MessageExt as _;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::ChannelId;
use rda_model::json::FromJson as _;
use rda_model::message::Message;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const MESSAGES: &str = "/channels/{channel_id}/messages";

/// A message `id` in channel `channel` with `content`.
fn message_json(id: u64, channel: u64, content: &str) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "{channel}", "author": {{"id": "2", "username": "a",
        "discriminator": "0"}}, "content": "{content}", "timestamp": "2026-01-01T00:00:00Z",
        "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
        "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0}}"#
    )
}

fn message(id: u64, channel: u64, content: &str) -> Message {
    let mut json = message_json(id, channel, content).into_bytes();
    Message::from_json(&mut json).unwrap()
}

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

#[tokio::test(start_paused = true)]
async fn forwarding_sends_a_forward_reference_and_no_content() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message_json(30, 20, "")),
    );
    let http = client(&discord);
    let original = message(5, 10, "release notes");

    let sent = original
        .forward(&http, ChannelId::new(20).unwrap())
        .await
        .unwrap();
    assert_eq!(sent.channel_id.get(), 20);

    let calls = discord.calls_to(Method::Post, MESSAGES);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].path_and_query, "/api/v10/channels/20/messages");
    let body: serde_json::Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!(
        body,
        serde_json::json!({
            "message_reference": {"type": 1, "message_id": "5", "channel_id": "10"}
        })
    );
}

#[tokio::test(start_paused = true)]
async fn forwarding_an_unreadable_message_is_a_user_error() {
    let discord = MockDiscord::new();
    discord.respond(
        Method::Post,
        MESSAGES,
        MockResponse::error(
            403,
            160014,
            "You cannot forward a message whose content you cannot read",
        ),
    );
    let http = client(&discord);

    let error = message(5, 10, "")
        .forward(&http, ChannelId::new(20).unwrap())
        .await
        .unwrap_err();
    assert!(error.is_user());
    assert!(
        error
            .user_message()
            .unwrap()
            .contains("not allowed to read its content")
    );
}

#[cfg(feature = "cache")]
const REACTION: &str = "/channels/{channel_id}/messages/{message_id}/reactions/{emoji_name}/@me";
const ONE: &str = "/channels/{channel_id}/messages/{message_id}";

/// The gateway's `MESSAGE_CREATE` payload for message `id` in guild 9.
#[cfg(feature = "cache")]
fn gateway_message(id: u64) -> rda_model::gateway::MessageCreate {
    let json = message_json(id, 10, "hi").replacen('{', r#"{"guild_id": "9", "#, 1);
    rda_model::gateway::MessageCreate::from_json(&mut json.into_bytes()).unwrap()
}

#[cfg(feature = "cache")]
#[tokio::test(start_paused = true)]
async fn message_helpers_work_on_received_cached_and_bare_messages() {
    use rda::ext::{AsMessage as _, MessageRef};
    use rda_model::gateway::{DispatchEvent, EventKind};
    use rda_model::id::{EmojiId, MessageId};

    let discord = MockDiscord::new();
    discord.respond_always(Method::Put, REACTION, MockResponse::no_content());
    discord.respond_always(Method::Delete, ONE, MockResponse::no_content());
    let http = client(&discord);

    // The gateway payload, with its guild.
    let received = gateway_message(5);
    assert_eq!(received.message_ref().guild_id.map(|id| id.get()), Some(9));
    received.react(&http, "👍").await.unwrap();

    // A cached message.
    let cache = rda_cache::Cache::with_policy(
        rda_cache::CachePolicy::default().messages(rda_cache::Lru(10)),
    );
    let json = message_json(6, 10, "hi");
    cache.apply(
        &DispatchEvent::from_json(EventKind::MessageCreate, &mut json.into_bytes()).unwrap(),
    );
    let cached = cache.message(MessageId::new(6).unwrap()).unwrap();
    assert_eq!(cached.message_ref().author_id.map(|id| id.get()), Some(2));
    cached
        .react(&http, (EmojiId::new(42).unwrap(), "party"))
        .await
        .unwrap();

    // Two IDs, and a received reaction's emoji converted back.
    let bare = MessageRef::new(ChannelId::new(10).unwrap(), MessageId::new(7).unwrap());
    bare.react(&http, "<a:wave:43>").await.unwrap();
    bare.delete(&http).await.unwrap();

    let reactions: Vec<String> = discord
        .calls_to(Method::Put, REACTION)
        .iter()
        .map(|call| call.path_and_query.clone())
        .collect();
    assert_eq!(
        reactions,
        [
            "/api/v10/channels/10/messages/5/reactions/%F0%9F%91%8D/@me",
            "/api/v10/channels/10/messages/6/reactions/party%3A42/@me",
            "/api/v10/channels/10/messages/7/reactions/wave%3A43/@me",
        ]
    );
    let deleted = discord.calls_to(Method::Delete, ONE);
    assert_eq!(deleted[0].path_and_query, "/api/v10/channels/10/messages/7");
}

#[tokio::test(start_paused = true)]
async fn stickers_go_with_new_channel_messages_only() {
    use rda::ext::ChannelIdExt as _;
    use rda_http::builders::Reply;
    use rda_model::id::StickerId;

    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message_json(30, 20, "")),
    );
    let http = client(&discord);
    let channel = ChannelId::new(20).unwrap();
    let sticker = |id| StickerId::new(id).unwrap();

    // A message of stickers alone is a message.
    let only_stickers = Reply::new().stickers([sticker(7), sticker(8)]);
    assert!(!only_stickers.is_empty());
    channel.send(&http, only_stickers).await.unwrap();
    let calls = discord.calls_to(Method::Post, MESSAGES);
    let body: serde_json::Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert_eq!(body["sticker_ids"], serde_json::json!(["7", "8"]));
    assert!(body.get("content").is_none());

    // Four stickers are one too many; nothing is sent.
    let four = Reply::new().stickers((1..=4).map(sticker));
    let error = channel.send(&http, four).await.unwrap_err();
    assert!(error.to_string().contains("sticker_ids"), "{error}");
    assert_eq!(discord.calls_to(Method::Post, MESSAGES).len(), 1);

    // An edit cannot add stickers.
    let sent = message(30, 20, "");
    let error = sent
        .edit(&http, Reply::new().sticker(sticker(7)))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("sticker"), "{error}");
    assert!(discord.calls_to(Method::Patch, ONE).is_empty());
}

#[tokio::test(start_paused = true)]
async fn voice_messages_upload_one_recording_with_its_metadata() {
    use std::time::Duration;

    use rda::ext::ChannelIdExt as _;
    use rda_http::builders::Reply;
    use rda_http::builders::voice::VoiceMessage;

    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message_json(30, 20, "")),
    );
    let http = client(&discord);
    let channel = ChannelId::new(20).unwrap();
    let voice = || VoiceMessage::new("OggS recording", Duration::from_secs(4), [10u8, 200, 90]);

    channel
        .send(&http, Reply::new().voice_message(voice()))
        .await
        .unwrap();
    let calls = discord.calls_to(Method::Post, MESSAGES);
    let body = String::from_utf8_lossy(&calls[0].body);
    assert!(body.contains(r#""flags":8192"#), "{body}");
    assert!(body.contains(r#""duration_secs":4.0"#), "{body}");
    assert!(body.contains(r#""waveform":"Csha""#), "{body}");
    assert!(
        body.contains("Content-Type: audio/ogg\r\n\r\nOggS recording"),
        "{body}"
    );

    // Text next to the recording is refused before sending.
    let error = channel
        .send(
            &http,
            Reply::new().voice_message(voice()).content("Hear this"),
        )
        .await
        .unwrap_err();
    assert!(error.to_string().contains("only its recording"), "{error}");
    assert_eq!(discord.calls_to(Method::Post, MESSAGES).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn any_message_can_be_replied_to() {
    use rda::ext::MessageRef;
    use rda_model::id::MessageId;

    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message_json(30, 10, "")),
    );
    let http = client(&discord);
    message(5, 10, "question")
        .reply_to(&http, "answer")
        .await
        .unwrap();
    MessageRef::new(ChannelId::new(10).unwrap(), MessageId::new(6).unwrap())
        .reply_to(&http, "ping")
        .ping_reply()
        .await
        .unwrap();
    let bodies: Vec<serde_json::Value> = discord
        .calls_to(Method::Post, MESSAGES)
        .iter()
        .map(|call| serde_json::from_slice(&call.body).unwrap())
        .collect();
    let reference = |id: &str| {
        // A deleted message must not make the reply fail.
        serde_json::json!({"message_id": id, "fail_if_not_exists": false})
    };
    assert_eq!(bodies[0]["message_reference"], reference("5"));
    assert_eq!(bodies[0]["content"], "answer");
    assert_ne!(bodies[0]["allowed_mentions"]["replied_user"], true);
    assert_eq!(bodies[1]["message_reference"], reference("6"));
    assert_eq!(bodies[1]["allowed_mentions"]["replied_user"], true);
}

#[tokio::test(start_paused = true)]
async fn the_dm_channel_of_a_user_is_opened_once() {
    use rda::ext::UserIdExt as _;
    use rda_model::id::UserId;

    const DMS: &str = "/users/@me/channels";
    let discord = MockDiscord::new();
    let dm = |id: u64| {
        MockResponse::json(
            200,
            format!(
                r#"{{"id": "{id}", "type": 1, "last_message_id": null, "flags": 0,
                "recipients": [{{"id": "7", "username": "a", "discriminator": "0"}}]}}"#
            ),
        )
    };
    let sent = || MockResponse::json(200, message_json(30, 70, ""));
    discord.respond(Method::Post, DMS, dm(70));
    discord.respond(Method::Post, DMS, dm(71));
    discord.respond(Method::Post, MESSAGES, sent());
    discord.respond(Method::Post, MESSAGES, sent());
    discord.respond(
        Method::Post,
        MESSAGES,
        MockResponse::error(404, 10003, "Unknown Channel"),
    );
    discord.respond(Method::Post, MESSAGES, sent());
    let http = client(&discord);
    let user = UserId::new(7).unwrap();
    for text in ["one", "two"] {
        user.send(&http, text).await.unwrap();
    }
    assert_eq!(discord.calls_to(Method::Post, DMS).len(), 1);
    // The remembered channel is gone: a new one is opened.
    user.send(&http, "three").await.unwrap();
    assert_eq!(discord.calls_to(Method::Post, DMS).len(), 2);
    let calls = discord.calls_to(Method::Post, MESSAGES);
    assert_eq!(calls.len(), 4);
    assert_eq!(calls[3].path_and_query, "/api/v10/channels/71/messages");
}

#[tokio::test(start_paused = true)]
async fn a_message_with_a_nonce_is_sent_again_after_a_server_error() {
    use rda::ext::ChannelIdExt as _;
    use rda_http::builders::Reply;

    let discord = MockDiscord::new();
    let failed = || MockResponse::json(502, "{}");
    discord.respond(Method::Post, MESSAGES, failed());
    discord.respond(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message_json(30, 20, "")),
    );
    let http = client(&discord);
    let channel = ChannelId::new(20).unwrap();
    channel
        .send(&http, Reply::new().content("paid").nonce("order-7"))
        .await
        .unwrap();
    let calls = discord.calls_to(Method::Post, MESSAGES);
    assert_eq!(calls.len(), 2);
    let body: serde_json::Value = serde_json::from_slice(&calls[1].body).unwrap();
    assert_eq!(body["nonce"], "order-7");
    assert_eq!(body["enforce_nonce"], true);

    // A message without one gets its own, the same for every try.
    let created = || MockResponse::json(200, message_json(30, 20, ""));
    for _ in 0..2 {
        discord.respond(Method::Post, MESSAGES, failed());
        discord.respond(Method::Post, MESSAGES, created());
        channel.send(&http, "hello").await.unwrap();
    }
    let calls = discord.calls_to(Method::Post, MESSAGES);
    let nonces: Vec<serde_json::Value> = calls[2..]
        .iter()
        .map(|call| {
            let body: serde_json::Value = serde_json::from_slice(&call.body).unwrap();
            assert_eq!(body["enforce_nonce"], true);
            body["nonce"].clone()
        })
        .collect();
    assert_eq!(nonces.len(), 4);
    assert_eq!(nonces[0], nonces[1]);
    assert_eq!(nonces[2], nonces[3]);
    assert_ne!(nonces[0], nonces[2], "another message, not a repeat");
}

#[tokio::test(start_paused = true)]
async fn without_nonces_a_message_that_may_have_arrived_is_not_repeated() {
    use rda::ext::ChannelIdExt as _;

    let discord = MockDiscord::new();
    discord.respond(Method::Post, MESSAGES, MockResponse::json(502, "{}"));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .without_message_nonces()
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let channel = ChannelId::new(20).unwrap();
    channel.send(&http, "hello").await.unwrap_err();
    let calls = discord.calls_to(Method::Post, MESSAGES);
    assert_eq!(calls.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&calls[0].body).unwrap();
    assert!(body.get("nonce").is_none(), "{body}");
}

#[tokio::test(start_paused = true)]
async fn an_edit_is_sent_again_after_a_server_error() {
    let discord = MockDiscord::new();
    discord.respond(Method::Patch, ONE, MockResponse::json(502, "{}"));
    discord.respond(
        Method::Patch,
        ONE,
        MockResponse::json(200, message_json(5, 10, "new")),
    );
    let http = client(&discord);
    message(5, 10, "old").edit(&http, "new").await.unwrap();
    let calls = discord.calls_to(Method::Patch, ONE);
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].body, calls[1].body);
}

#[tokio::test(start_paused = true)]
async fn an_edit_keeps_or_removes_the_files_it_is_told_to() {
    use rda_http::builders::Reply;
    use rda_model::id::AttachmentId;

    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Patch,
        ONE,
        MockResponse::json(200, message_json(5, 10, "")),
    );
    let http = client(&discord);
    let original = message(5, 10, "old");
    let kept = AttachmentId::new(8).unwrap();
    for reply in [
        Reply::new().content("text only"),
        Reply::new().content("no files").clear_files(),
        Reply::new().content("one file").keep_file(kept),
    ] {
        original.edit(&http, reply).await.unwrap();
    }
    let attachments: Vec<serde_json::Value> = discord
        .calls_to(Method::Patch, ONE)
        .iter()
        .map(|call| {
            let body: serde_json::Value = serde_json::from_slice(&call.body).unwrap();
            body["attachments"].clone()
        })
        .collect();
    assert_eq!(attachments[0], serde_json::Value::Null, "left as they are");
    assert_eq!(attachments[1], serde_json::json!([]));
    assert_eq!(attachments[2], serde_json::json!([{"id": "8"}]));
}

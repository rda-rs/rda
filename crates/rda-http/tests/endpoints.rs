//! Generated endpoint methods: paths, query strings and response handling.

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_http::api::{MessageCreateRequest, UpdateRoleRequestPartial};
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::transport::{Transport, TransportError};
use rda_model::guild::GuildJoinRequestApplicationStatus;
use rda_model::id::{ChannelId, GuildId, MessageId, RoleId, UserId};
use rda_model::message::{SearchHasOption, SearchSortingMode, SearchSortingOrder};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};

/// Answers every request with one fixed response and records the URIs.
struct Fixed {
    status: u16,
    body: &'static str,
    seen: Mutex<Vec<(String, String, Bytes)>>,
}

impl Transport for Fixed {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        self.seen.lock().unwrap().push((
            request.method().to_string(),
            request.uri().to_string(),
            request.body().clone(),
        ));
        let response = http::Response::builder()
            .status(self.status)
            .body(Bytes::from_static(self.body.as_bytes()))
            .unwrap();
        Box::pin(async move { Ok(response) })
    }
}

fn client(status: u16, body: &'static str) -> (Http, Arc<Fixed>) {
    let transport = Arc::new(Fixed {
        status,
        body,
        seen: Mutex::default(),
    });
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .base_url("https://discord.test/api/v10")
        .transport(transport.clone())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    (http, transport)
}

#[tokio::test(start_paused = true)]
async fn methods_build_paths_and_query_strings() {
    let (http, transport) = client(200, "[]");
    let channel = ChannelId::new(10).unwrap();
    let messages = http
        .api()
        .list_messages(channel)
        .limit(50)
        .before(MessageId::new(99).unwrap())
        .await
        .unwrap();
    assert!(messages.is_empty());
    let seen = transport.seen.lock().unwrap();
    assert_eq!(seen[0].0, "GET");
    assert_eq!(
        seen[0].1,
        "https://discord.test/api/v10/channels/10/messages?limit=50&before=99"
    );
}

#[tokio::test(start_paused = true)]
async fn list_and_enum_query_parameters_are_sent() {
    let (http, transport) = client(
        200,
        r#"{"doing_deep_historical_index": false, "messages": [], "total_results": 0}"#,
    );
    let guild = GuildId::new(10).unwrap();
    http.api()
        .guild_search(guild)
        .author_id([UserId::new(1).unwrap(), UserId::new(2).unwrap()])
        .author_id([UserId::new(3).unwrap()])
        .has([SearchHasOption::Image, SearchHasOption::NoLink])
        .link_hostname(["example.com", "a b"])
        .sort_by(SearchSortingMode::Timestamp)
        .sort_order(SearchSortingOrder::Asc)
        .await
        .unwrap();
    // A list repeats the parameter instead of joining the values.
    // discord: developers/reference.mdx "Array Query Strings"
    assert_eq!(
        transport.seen.lock().unwrap()[0].1,
        "https://discord.test/api/v10/guilds/10/messages/search\
         ?author_id=1&author_id=2&author_id=3&has=image&has=-link\
         &link_hostname=example.com&link_hostname=a%20b\
         &sort_by=timestamp&sort_order=asc"
    );

    let (http, transport) = client(200, r#"{"guild_join_requests": [], "total": 0}"#);
    http.api()
        .get_guild_join_requests(guild)
        .status(GuildJoinRequestApplicationStatus::Submitted)
        .limit(5)
        .await
        .unwrap();
    assert_eq!(
        transport.seen.lock().unwrap()[0].1,
        "https://discord.test/api/v10/guilds/10/requests?status=SUBMITTED&limit=5"
    );
}

#[tokio::test(start_paused = true)]
async fn string_path_parameters_are_encoded() {
    let (http, transport) = client(204, "");
    http.api()
        .add_my_message_reaction(ChannelId::new(1).unwrap(), MessageId::new(2).unwrap(), "👍")
        .await
        .unwrap();
    http.api()
        .add_my_message_reaction(ChannelId::new(1).unwrap(), MessageId::new(2).unwrap(), "..")
        .await
        .unwrap();
    let seen = transport.seen.lock().unwrap();
    assert_eq!(
        seen[0].1,
        "https://discord.test/api/v10/channels/1/messages/2/reactions/%F0%9F%91%8D/@me"
    );
    assert_eq!(
        seen[1].1,
        "https://discord.test/api/v10/channels/1/messages/2/reactions/%2E%2E/@me"
    );
}

#[tokio::test(start_paused = true)]
async fn unexpected_bodies_are_json_errors_with_the_raw_body() {
    let (http, _transport) = client(200, r#"{"not": "a channel"}"#);
    let error = http
        .api()
        .get_channel(ChannelId::new(1).unwrap())
        .await
        .unwrap_err();
    let HttpError::Json { route, body, .. } = &error else {
        panic!("{error}")
    };
    assert_eq!(route, "GET /channels/{channel_id}");
    assert_eq!(body.as_ref(), br#"{"not": "a channel"}"#);
}

#[tokio::test(start_paused = true)]
async fn an_empty_204_reads_as_an_empty_object() {
    // Discord answers the typing indicator with 204, its schema with a
    // 200 and an empty object.
    let (http, _transport) = client(204, "");
    let channel = ChannelId::new(1).unwrap();
    http.api().trigger_typing_indicator(channel).await.unwrap();

    // A type with required fields still fails on an empty 204.
    let error = http.api().get_channel(channel).await.unwrap_err();
    assert!(matches!(error, HttpError::Json { .. }), "{error}");
}

const MESSAGE: &str = r#"{"id": "1", "channel_id": "10", "author": {"id": "2", "username": "a",
    "discriminator": "0"}, "content": "hi", "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null,
    "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
    "embeds": [], "pinned": false, "type": 0}"#;

#[tokio::test(start_paused = true)]
async fn bodies_are_sent_as_json_without_unset_fields() {
    let (http, transport) = client(200, MESSAGE);
    let body = MessageCreateRequest::new().content("hi").tts(false);
    let message = http
        .api()
        .create_message(ChannelId::new(10).unwrap(), body)
        .await
        .unwrap();
    assert_eq!(&*message.content, "hi");
    let seen = transport.seen.lock().unwrap();
    assert_eq!(seen[0].0, "POST");
    assert_eq!(seen[0].2.as_ref(), br#"{"content":"hi","tts":false}"#);
}

#[test]
fn request_unions_serialize_their_variant() {
    use rda_http::api::{
        ApplicationCommandCreateRequest, ApplicationCommandOptionRequest,
        ApplicationCommandStringOption,
    };
    use rda_http::builders::component::{Button, Component};
    use rda_model::interaction::ApplicationCommandOptionType;
    use rda_model::message::Nonce;

    let option =
        ApplicationCommandStringOption::new("Why", "reason", ApplicationCommandOptionType::String);
    let command = ApplicationCommandCreateRequest::new("ban-member").options([option]);
    assert_eq!(
        serde_json::to_string(&command).unwrap(),
        r#"{"name":"ban-member","options":[{"description":"Why","name":"reason","type":3}]}"#
    );
    let raw: ApplicationCommandOptionRequest =
        serde_json::from_str::<rda_model::raw::RawValue>(r#"{"type":99,"name":"future"}"#)
            .unwrap()
            .into();
    let json = serde_json::to_string(&ApplicationCommandCreateRequest::new("info").options([raw]));
    assert!(
        json.unwrap()
            .contains(r#""options":[{"type":99,"name":"future"}]"#)
    );

    let button = Button::primary("Vote", "vote");
    let message = MessageCreateRequest::new()
        .nonce(Nonce::Integer(7))
        .components([Component::row([button])]);
    let json = serde_json::to_string(&message).unwrap();
    assert!(json.contains(r#""nonce":7"#), "{json}");
    assert!(
        json.contains(r#""components":[{"type":1,"components":[{"#),
        "{json}"
    );
}

#[tokio::test(start_paused = true)]
async fn union_bodies_are_sent_as_their_variant() {
    use rda_http::api::{UpdateChannelRequest, UpdateGuildChannelRequestPartial};

    let (http, transport) = client(200, "{}");
    let body = UpdateGuildChannelRequestPartial::new().name("rules");
    // The response does not parse as a channel; only the request matters.
    let _ = http
        .api()
        .update_channel(
            ChannelId::new(10).unwrap(),
            UpdateChannelRequest::from(body),
        )
        .await;
    let seen = transport.seen.lock().unwrap();
    assert_eq!(seen[0].0, "PATCH");
    assert!(seen[0].1.ends_with("/channels/10"), "{}", seen[0].1);
    assert_eq!(seen[0].2.as_ref(), br#"{"name":"rules"}"#);
}

#[tokio::test(start_paused = true)]
async fn list_bodies_are_sent_as_json_arrays() {
    use rda_http::api::BulkLobbyMemberRequest;
    use rda_model::id::Id;

    let (http, transport) = client(200, "[]");
    let members = vec![
        BulkLobbyMemberRequest::new(Id::new(5).unwrap()).flags(1),
        BulkLobbyMemberRequest::new(Id::new(6).unwrap()).remove_member(true),
    ];
    let updated = http
        .api()
        .bulk_update_lobby_members(Id::new(1).unwrap(), members)
        .await
        .unwrap();
    assert!(updated.is_empty());
    let seen = transport.seen.lock().unwrap();
    assert_eq!(seen[0].0, "POST");
    assert_eq!(
        seen[0].2.as_ref(),
        br#"[{"flags":1,"id":"5"},{"id":"6","remove_member":true}]"#
    );
}

#[tokio::test(start_paused = true)]
async fn edit_bodies_tell_cleared_fields_from_untouched_ones() {
    let (http, transport) = client(
        200,
        r#"{"id": "5", "name": "x", "color": 0, "hoist": false,
        "position": 1, "permissions": "0", "managed": false, "mentionable": false, "flags": 0,
        "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null}}"#,
    );
    let body = UpdateRoleRequestPartial::new().name("x").clear_icon();
    http.api()
        .update_guild_role(GuildId::new(1).unwrap(), RoleId::new(5).unwrap(), body)
        .await
        .unwrap();
    let seen = transport.seen.lock().unwrap();
    assert_eq!(seen[0].0, "PATCH");
    assert_eq!(seen[0].2.as_ref(), br#"{"icon":null,"name":"x"}"#);
}

#[tokio::test(start_paused = true)]
async fn recognized_routes_match_generated_ones() {
    use rda_http::route::{Method, Route, RouteKind};

    let (http, _transport) = client(204, "");
    let generated = http.api().add_my_message_reaction(
        ChannelId::new(1).unwrap(),
        MessageId::new(2).unwrap(),
        "👍",
    );
    let recognized = Route::recognize(
        Method::Put,
        "/channels/1/messages/2/reactions/%F0%9F%91%8D/@me",
    )
    .unwrap();
    assert_eq!(recognized.key(), generated.route().key());

    let me = Route::recognize(Method::Get, "/users/@me?with_counts=true").unwrap();
    assert_eq!(me.template(), "/users/@me");
    let other = Route::recognize(Method::Get, "/users/80351110224678912").unwrap();
    assert_eq!(other.template(), "/users/{user_id}");

    let callback =
        Route::recognize(Method::Post, "/interactions/5/aW50ZXJhY3Rpb24/callback").unwrap();
    assert_eq!(callback.kind(), RouteKind::Interaction);

    assert!(Route::recognize(Method::Get, "/no/such/route").is_none());
    assert!(Route::recognize(Method::Get, "/channels//messages").is_none());
    assert!(Route::recognize(Method::Get, "channels/1").is_none());
}

#[tokio::test(start_paused = true)]
async fn the_warning_level_refuses_bulk_requests_first() {
    use rda_http::client::Priority;

    let transport = Arc::new(Fixed {
        status: 403,
        body: r#"{"message": "Missing Access", "code": 50001}"#,
        seen: Mutex::default(),
    });
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(transport.clone())
        .invalid_request_limit(20)
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let channel = ChannelId::new(1).unwrap();
    for _ in 0..16 {
        assert_eq!(
            http.api().get_channel(channel).await.unwrap_err().code(),
            Some(50001)
        );
    }
    let bulk = http
        .api()
        .get_channel(channel)
        .priority(Priority::Bulk)
        .await
        .unwrap_err();
    assert!(
        matches!(bulk, HttpError::InvalidRequestBrake { count: 16, .. }),
        "{bulk}"
    );
    let realtime = http.api().get_channel(channel).await.unwrap_err();
    assert_eq!(realtime.code(), Some(50001), "realtime requests still go");
    assert_eq!(transport.seen.lock().unwrap().len(), 17);
}

#[test]
fn request_bodies_with_credentials_leave_them_out_of_debug() {
    let body = rda_http::api::BotAddGuildMemberRequest::new("user-access-token").nick("Moderator");
    let printed = format!("{body:?}");
    assert!(!printed.contains("user-access-token"), "{printed}");
    assert!(
        printed.contains("<redacted>") && printed.contains("Moderator"),
        "{printed}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_invites_users_are_sent_as_a_csv_file() {
    let (http, transport) = client(204, "");
    let users = [UserId::new(1).unwrap(), UserId::new(2).unwrap()];
    http.api()
        .update_invite_target_users("abc", users)
        .await
        .unwrap();
    let seen = transport.seen.lock().unwrap();
    let (method, uri, body) = &seen[0];
    assert_eq!(method, "PUT");
    assert!(uri.ends_with("/invites/abc/target-users"), "{uri}");
    let body = std::str::from_utf8(body).unwrap();
    assert!(
        body.contains(
            "name=\"target_users_file\"; filename=\"target_users.csv\"\r\n\
             Content-Type: text/csv\r\n\r\nuser_id\n1\n2\n\r\n--"
        ),
        "{body}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_activity_attachment_is_uploaded_as_a_form() {
    let (http, transport) = client(
        200,
        r#"{"attachment": {"id": "5", "filename": "a.bin", "size": 3,
            "url": "https://cdn.discord.test/a.bin", "proxy_url": "https://media.discord.test/a.bin"}}"#,
    );
    let file = rda_http::builders::upload::Upload::bytes("a.bin", "abc");
    let stored = http
        .api()
        .upload_application_attachment(rda_model::id::ApplicationId::new(3).unwrap(), &file)
        .await
        .unwrap();
    assert_eq!(stored.attachment.id.get(), 5);
    let seen = transport.seen.lock().unwrap();
    assert!(seen[0].1.ends_with("/applications/3/attachment"));
    assert!(
        std::str::from_utf8(&seen[0].2)
            .unwrap()
            .contains("name=\"file\"; filename=\"a.bin\"")
    );
}

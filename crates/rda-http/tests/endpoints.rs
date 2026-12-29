//! Generated endpoint methods: paths, query strings and response handling.

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_http::api::{
    AddGuildMemberRequest, ApplicationIdentityProfileDataRequest,
    ApplicationIdentityProfileNumberFieldRequest, ApplicationIdentityProfilePrimaryRequest,
    CreateGuildInviteRequest, CreateMessageRequest, CreateWebhookMessageRequest,
    CustomClientThemeShareRequest, RoleColors, UpdateApplicationIdentityProfileRequest,
    UpdateGuildRoleRequest,
};
use rda_http::builders::upload::Upload;
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::transport::{Transport, TransportError};
use rda_model::application::ApplicationIdentityProfileField;
use rda_model::color::Color;
use rda_model::guild::GuildJoinRequestApplicationStatus;
use rda_model::id::{
    ApplicationId, AuditLogEntryId, ChannelId, EmojiId, GuildId, MessageId, RoleId, SkuId, TagId,
    UserId, WebhookId,
};
use rda_model::message::{ReactionEmoji, SearchHasOption, SearchSortingMode, SearchSortingOrder};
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
        .search_guild_messages(guild)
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
        .list_guild_join_requests(guild)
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
async fn comma_separated_ids_are_taken_as_ids() {
    let (http, transport) = client(200, "[]");
    let skus = [SkuId::new(1).unwrap(), SkuId::new(2).unwrap()];
    let app = ApplicationId::new(10).unwrap();
    // A second list replaces the first.
    http.api()
        .list_entitlements(app)
        .sku_ids([SkuId::new(9).unwrap()])
        .limit(5)
        .sku_ids(skus)
        .await
        .unwrap();
    http.api().list_entitlements(app).sku_ids([]).await.unwrap();
    let base = "https://discord.test/api/v10/applications/10/entitlements";
    {
        let seen = transport.seen.lock().unwrap();
        assert_eq!(seen[0].1, format!("{base}?limit=5&sku_ids=1%2C2"));
        assert_eq!(seen[1].1, base);
    }

    let (http, transport) = client(200, r#"{"pruned": 0}"#);
    http.api()
        .get_guild_prune_count(GuildId::new(10).unwrap())
        .include_roles([RoleId::new(3).unwrap()])
        .await
        .unwrap();
    assert_eq!(
        transport.seen.lock().unwrap()[0].1,
        "https://discord.test/api/v10/guilds/10/prune?include_roles=3"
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

#[tokio::test(start_paused = true)]
async fn moderation_metadata_is_sent_as_an_object() {
    use rda_model::id::Id;

    let (http, transport) = client(204, "");
    let body = [("verdict".into(), "blocked".into())].into();
    http.api()
        .update_lobby_message_external_moderation_metadata(
            Id::new(1).unwrap(),
            Id::new(2).unwrap(),
            body,
        )
        .await
        .unwrap();
    let seen = transport.seen.lock().unwrap();
    assert_eq!(seen[0].2.as_ref(), br#"{"verdict":"blocked"}"#);
}

#[tokio::test(start_paused = true)]
async fn an_empty_path_parameter_is_an_invalid_request() {
    let (http, transport) = client(200, "{}");
    let error = http.api().get_guild_template("").await.unwrap_err();
    assert!(
        matches!(&error, HttpError::InvalidRequest { message, .. } if message.contains("is empty")),
        "{error}"
    );
    assert!(transport.seen.lock().unwrap().is_empty());
}

const MESSAGE: &str = r#"{"id": "1", "channel_id": "10", "author": {"id": "2", "username": "a",
    "discriminator": "0"}, "content": "hi", "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null,
    "tts": false, "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
    "embeds": [], "pinned": false, "type": 0}"#;

#[tokio::test(start_paused = true)]
async fn bodies_are_sent_as_json_without_unset_fields() {
    let (http, transport) = client(200, MESSAGE);
    let body = CreateMessageRequest::new().content("hi").tts(false);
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
fn the_only_value_a_field_can_have_is_filled_in() {
    use rda_http::api::{BlockMessageAction, CreateKeywordRuleRequest, KeywordTriggerMetadata};
    use rda_model::automod::AutomodEventType;

    assert_eq!(
        serde_json::to_string(&BlockMessageAction::new()).unwrap(),
        r#"{"type":1}"#
    );
    // The field with a choice stays a parameter.
    let rule = CreateKeywordRuleRequest::new(
        AutomodEventType::MessageSend,
        "No spoilers",
        [BlockMessageAction::new()],
        KeywordTriggerMetadata::new().keyword_filter(["spoiler"]),
    );
    assert_eq!(
        serde_json::to_string(&rule).unwrap(),
        r#"{"actions":[{"type":1}],"event_type":1,"name":"No spoilers","trigger_metadata":{"keyword_filter":["spoiler"]},"trigger_type":1}"#
    );
}

#[test]
fn request_unions_serialize_their_variant() {
    use rda_http::api::{
        ApplicationCommandOptionRequest, ApplicationCommandStringOption,
        CreateApplicationCommandRequest,
    };
    use rda_http::builders::component::{Button, Component};
    use rda_model::message::Nonce;

    let option = ApplicationCommandStringOption::new("reason", "Why");
    let command = CreateApplicationCommandRequest::new("ban-member").options([option]);
    assert_eq!(
        serde_json::to_string(&command).unwrap(),
        r#"{"name":"ban-member","options":[{"description":"Why","name":"reason","type":3}]}"#
    );
    let raw: ApplicationCommandOptionRequest =
        serde_json::from_str::<rda_model::raw::RawValue>(r#"{"type":99,"name":"future"}"#)
            .unwrap()
            .into();
    let json = serde_json::to_string(&CreateApplicationCommandRequest::new("info").options([raw]));
    assert!(
        json.unwrap()
            .contains(r#""options":[{"type":99,"name":"future"}]"#)
    );

    let button = Button::primary("Vote", "vote");
    let message = CreateMessageRequest::new()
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
    use rda_http::api::{UpdateChannelRequest, UpdateGuildChannelRequest};

    let (http, transport) = client(200, "{}");
    let body = UpdateGuildChannelRequest::new().name("rules");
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
    use rda_http::api::BulkUpdateLobbyMemberRequest;
    use rda_model::flags::LobbyMemberFlags;
    use rda_model::id::Id;

    let (http, transport) = client(200, "[]");
    let members = vec![
        BulkUpdateLobbyMemberRequest::new(Id::new(5).unwrap())
            .flags(LobbyMemberFlags::CAN_LINK_LOBBY),
        BulkUpdateLobbyMemberRequest::new(Id::new(6).unwrap()).remove_member(true),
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
async fn roles_are_moved_with_one_request_and_returned() {
    use rda_http::positions::RolePosition;

    // discord: developers/topics/permissions.mdx, "Role Structure".
    let (http, transport) = client(
        200,
        r#"[{"id": "11", "name": "Mods", "color": 0,
            "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null},
            "hoist": false, "icon": null, "unicode_emoji": null, "position": 2,
            "permissions": "0", "managed": false, "mentionable": false, "flags": 0}]"#,
    );
    let positions = vec![
        RolePosition::new(RoleId::new(11).unwrap(), 2),
        RolePosition::new(RoleId::new(12).unwrap(), 1),
    ];
    let roles = http
        .api()
        .bulk_update_guild_roles(GuildId::new(10).unwrap(), positions)
        .reason("New order")
        .await
        .unwrap();
    assert_eq!(roles.len(), 1);
    assert_eq!((roles[0].id.get(), roles[0].position), (11, 2));
    let seen = transport.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "PATCH");
    assert_eq!(seen[0].1, "https://discord.test/api/v10/guilds/10/roles");
    assert_eq!(
        seen[0].2.as_ref(),
        br#"[{"id":"11","position":2},{"id":"12","position":1}]"#
    );
}

#[tokio::test(start_paused = true)]
async fn channels_are_moved_with_one_request() {
    use rda_http::positions::ChannelPosition;

    // discord: developers/resources/guild.mdx, "Modify Guild Channel
    // Positions": a 204 without a body.
    let (http, transport) = client(204, "");
    let channel = |id| ChannelId::new(id).unwrap();
    let positions = vec![
        ChannelPosition::new(channel(20)).position(0),
        ChannelPosition::new(channel(21))
            .position(1)
            .parent(Some(channel(30)))
            .lock_permissions(),
        ChannelPosition::new(channel(22)).parent(None),
    ];
    http.api()
        .bulk_update_guild_channels(GuildId::new(10).unwrap(), positions)
        .await
        .unwrap();
    let seen = transport.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "PATCH");
    assert_eq!(seen[0].1, "https://discord.test/api/v10/guilds/10/channels");
    let body: serde_json::Value = serde_json::from_slice(&seen[0].2).unwrap();
    assert_eq!(
        body,
        serde_json::json!([
            {"id": "20", "position": 0},
            {"id": "21", "position": 1, "lock_permissions": true, "parent_id": "30"},
            {"id": "22", "parent_id": null},
        ])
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
    let body = UpdateGuildRoleRequest::new().name("x").clear_icon();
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
    let body = rda_http::api::AddGuildMemberRequest::new("user-access-token").nick("Moderator");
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

#[tokio::test(start_paused = true)]
async fn a_webhook_message_is_waited_for_unless_told_otherwise() {
    let hook = WebhookId::new(3).unwrap();
    let body = || CreateWebhookMessageRequest::new().content("hi");
    let (http, transport) = client(200, MESSAGE);
    let message = http
        .api()
        .execute_webhook(hook, "secret", body().into())
        .await
        .unwrap();
    assert_eq!(message.id, MessageId::new(1).unwrap());
    let file = Upload::bytes("a.txt", "text");
    http.api()
        .execute_webhook(hook, "secret", body().into())
        .wait(true)
        .files(&[file])
        .await
        .unwrap();
    {
        let seen = transport.seen.lock().unwrap();
        let uri = "https://discord.test/api/v10/webhooks/3/secret?wait=true";
        assert_eq!(seen[0].1, uri);
        assert_eq!(seen[1].1, uri);
        let form = String::from_utf8_lossy(&seen[1].2).into_owned();
        assert!(form.contains("filename=\"a.txt\""), "{form}");
    }

    let (http, transport) = client(204, "");
    let sent = http
        .api()
        .execute_webhook(hook, "secret", body().into())
        .wait(false)
        .optional()
        .await
        .unwrap();
    assert!(sent.is_none());
    assert!(transport.seen.lock().unwrap()[0].1.ends_with("?wait=false"));
}

#[tokio::test(start_paused = true)]
async fn adding_a_member_who_is_there_already_is_no_error() {
    let (http, _) = client(204, "");
    let added = http
        .api()
        .add_guild_member(
            GuildId::new(1).unwrap(),
            UserId::new(2).unwrap(),
            AddGuildMemberRequest::new("access"),
        )
        .await
        .unwrap();
    assert!(added.is_none());
}

#[test]
fn a_list_of_ids_is_sent_as_text() {
    let invite = CreateGuildInviteRequest::new()
        .role_ids([RoleId::new(4).unwrap(), RoleId::new(5).unwrap()]);
    assert_eq!(
        serde_json::to_string(&invite).unwrap(),
        r#"{"role_ids":["4","5"]}"#
    );
    let gradient_off = RoleColors::new().primary_color(1).clear_secondary_color();
    assert_eq!(
        serde_json::to_string(&gradient_off).unwrap(),
        r#"{"primary_color":1,"secondary_color":null}"#
    );
}

#[tokio::test(start_paused = true)]
async fn identity_profiles_are_written_and_read() {
    let (application, user) = (ApplicationId::new(1).unwrap(), UserId::new(2).unwrap());
    let (http, transport) = client(204, "");
    let data = ApplicationIdentityProfileDataRequest::new()
        .primary(
            ApplicationIdentityProfilePrimaryRequest::new()
                .rank_name("Silver")
                .total_wins(57),
        )
        .dynamic([ApplicationIdentityProfileNumberFieldRequest::new(
            "speed", 1.5,
        )]);
    let stored = http
        .api()
        .update_application_identity_profile(
            application,
            user,
            "a/b",
            UpdateApplicationIdentityProfileRequest::new().data(data),
        )
        .await
        .unwrap();
    assert!(stored.is_none());
    {
        let seen = transport.seen.lock().unwrap();
        assert_eq!(seen[0].0, "PATCH");
        assert_eq!(
            seen[0].1,
            "https://discord.test/api/v10/applications/1/users/2/identities/a%2Fb/profile"
        );
        assert_eq!(
            seen[0].2,
            r#"{"data":{"dynamic":[{"name":"speed","type":2,"value":1.5}],"primary":{"rank_name":"Silver","total_wins":57}}}"#
        );
    }

    let (http, _) = client(
        200,
        r#"{"username": "sam", "metadata": {"level": 3}, "data": {"dynamic": [
            {"type": 1, "name": "clan", "value": "Red"},
            {"type": 3, "name": "badge", "value": {"url": "https://example.com/a.png"}}]}}"#,
    );
    let profile = http
        .api()
        .get_application_identity_profile(application, user, "a/b")
        .await
        .unwrap();
    let fields = profile.data.unwrap().dynamic.unwrap();
    assert!(
        matches!(&fields[0], ApplicationIdentityProfileField::String(field) if field.value == "Red"),
        "{fields:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn query_ids_name_what_they_stand_for() {
    let guild = GuildId::new(10).unwrap();
    let (http, transport) = client(
        200,
        r#"{"threads": [], "members": [], "has_more": false, "total_results": 0}"#,
    );
    let _ = http
        .api()
        .search_threads(ChannelId::new(5).unwrap())
        .tag([TagId::new(1).unwrap(), TagId::new(2).unwrap()])
        .max_id(ChannelId::new(9).unwrap())
        .await;
    // The target of an audit log entry can be anything.
    let _ = http
        .api()
        .list_guild_audit_log_entries(guild)
        .target_id(RoleId::new(7).unwrap())
        .before(AuditLogEntryId::new(8).unwrap())
        .await;
    let seen = transport.seen.lock().unwrap();
    assert_eq!(
        seen[0].1,
        "https://discord.test/api/v10/channels/5/threads/search?tag=1&tag=2&max_id=9"
    );
    assert_eq!(
        seen[1].1,
        "https://discord.test/api/v10/guilds/10/audit-logs?target_id=7&before=8"
    );
}

#[tokio::test(start_paused = true)]
async fn a_reaction_takes_an_emoji_in_any_form() {
    let (channel, message) = (ChannelId::new(1).unwrap(), MessageId::new(2).unwrap());
    let (http, transport) = client(204, "");
    for emoji in [
        ReactionEmoji::from("👍"),
        ReactionEmoji::from("<:party:41>"),
        ReactionEmoji::from("party:41"),
        ReactionEmoji::from((EmojiId::new(41).unwrap(), "party")),
    ] {
        http.api()
            .add_my_message_reaction(channel, message, emoji)
            .await
            .unwrap();
    }
    let paths: Vec<_> = transport
        .seen
        .lock()
        .unwrap()
        .iter()
        .map(|(_, uri, _)| uri.rsplit('/').nth(1).unwrap().to_owned())
        .collect();
    assert_eq!(
        paths,
        ["%F0%9F%91%8D", "party%3A41", "party%3A41", "party%3A41"]
    );
}

#[test]
fn a_shared_theme_writes_its_colors_without_the_hash() {
    let theme =
        CustomClientThemeShareRequest::new(50, [Color::new(0x5865F2), Color::new(0x00_00FF)], 90);
    let sent = serde_json::to_value(&theme).unwrap();
    assert_eq!(sent["colors"], serde_json::json!(["5865F2", "0000FF"]));
}

const HELLO: &str = r#"{"id": "5", "channel_id": "10", "type": 0, "content": "Hello", "tts": false,
    "author": {"id": "3", "username": "nelly", "discriminator": "0", "global_name": null, "avatar": null},
    "timestamp": "2026-01-01T00:00:00+00:00", "edited_timestamp": null, "mention_everyone": false,
    "mentions": [], "mention_roles": [], "attachments": [], "embeds": [], "components": [],
    "pinned": false, "flags": 0}"#;

#[tokio::test(start_paused = true)]
async fn messages_of_an_interaction_are_reached_with_its_token() {
    use rda_http::api::UpdateWebhookMessageRequest;

    // discord: developers/interactions/receiving-and-responding.mdx,
    // "Followup Messages".
    let (http, transport) = client(200, HELLO);
    let app = ApplicationId::new(10).unwrap();
    let followup = MessageId::new(5).unwrap();
    let edit = || UpdateWebhookMessageRequest::new().content("Bye");
    let api = || http.api();
    let read = api().get_original_interaction_response(app, "tok").await;
    assert_eq!(&*read.unwrap().content, "Hello");
    api()
        .update_original_interaction_response(app, "tok", edit())
        .await
        .unwrap();
    api()
        .get_followup_message(app, "tok", followup)
        .await
        .unwrap();
    api()
        .update_followup_message(app, "tok", followup, edit())
        .await
        .unwrap();
    let seen = transport.seen.lock().unwrap();
    let base = "https://discord.test/api/v10/webhooks/10/tok/messages";
    let sent: Vec<_> = seen
        .iter()
        .map(|(method, uri, _)| (&**method, &**uri))
        .collect();
    assert_eq!(
        sent,
        [
            ("GET", &*format!("{base}/@original")),
            ("PATCH", &*format!("{base}/@original")),
            ("GET", &*format!("{base}/5")),
            ("PATCH", &*format!("{base}/5")),
        ]
    );
    assert!(seen[0].2.is_empty());
    assert_eq!(seen[1].2.as_ref(), br#"{"content":"Bye"}"#);
    assert_eq!(seen[3].2.as_ref(), br#"{"content":"Bye"}"#);
}

#[test]
fn a_test_entitlement_names_its_kind_of_owner() {
    use rda_http::api::CreateEntitlementRequest;

    // discord: developers/resources/entitlement.mdx, "Create Test
    // Entitlement": `owner_type` 1 is a guild, 2 a user.
    let sku = SkuId::new(7).unwrap();
    let server = CreateEntitlementRequest::for_guild(GuildId::new(10).unwrap(), sku);
    assert_eq!(
        serde_json::to_value(&server).unwrap(),
        serde_json::json!({"sku_id": "7", "owner_id": "10", "owner_type": 1})
    );
    let user = CreateEntitlementRequest::for_user(UserId::new(3).unwrap(), sku);
    assert_eq!(
        serde_json::to_value(&user).unwrap(),
        serde_json::json!({"sku_id": "7", "owner_id": "3", "owner_type": 2})
    );
}

#[tokio::test(start_paused = true)]
async fn archived_private_threads_have_a_list_of_their_own() {
    let (http, transport) = client(200, r#"{"threads": [], "members": [], "has_more": false}"#);
    let channel = ChannelId::new(10).unwrap();
    assert!(
        http.private_archived_threads(channel)
            .next()
            .await
            .is_none()
    );
    assert!(http.public_archived_threads(channel).next().await.is_none());
    let seen = transport.seen.lock().unwrap();
    let base = "https://discord.test/api/v10/channels/10/threads/archived";
    assert!(
        seen[0].1.starts_with(&format!("{base}/private")),
        "{}",
        seen[0].1
    );
    assert!(
        seen[1].1.starts_with(&format!("{base}/public")),
        "{}",
        seen[1].1
    );
}

#[test]
fn a_moved_channel_tells_where_it_goes() {
    use rda_http::positions::ChannelPosition;

    let (channel, category) = (ChannelId::new(20).unwrap(), ChannelId::new(30).unwrap());
    let entry = ChannelPosition::new(channel);
    assert_eq!(entry.new_parent(), None);
    assert_eq!(entry.parent(None).new_parent(), Some(None));
    let moved = entry.parent(Some(category)).lock_permissions_if(false);
    assert_eq!(moved.new_parent(), Some(Some(category)));
    assert_eq!(
        serde_json::to_value(moved).unwrap(),
        serde_json::json!({"id": "20", "lock_permissions": false, "parent_id": "30"})
    );
}

#[test]
fn only_the_first_answer_to_an_interaction_never_waits() {
    use std::time::Duration;

    use rda_http::client::Priority;
    use rda_http::route::{Method, Route};

    let wait = |method, path| {
        let route = Route::recognize(method, path).unwrap();
        Priority::of(&route).default_max_wait_on(&route)
    };
    let token = "aW50ZXJhY3Rpb24";
    let callback = format!("/interactions/5/{token}/callback");
    assert_eq!(wait(Method::Post, &callback), Duration::ZERO);
    let follow_up = format!("/webhooks/5/{token}");
    assert_eq!(wait(Method::Post, &follow_up), Duration::from_secs(10));
    assert_eq!(wait(Method::Get, "/channels/5"), Duration::from_secs(10));
    assert_eq!(Priority::Bulk.default_max_wait(), Duration::from_secs(60));
}

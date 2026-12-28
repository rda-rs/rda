//! Gateway payload fields whose wire shape varies: parsing every documented
//! form through the dispatch path and serde, and writing them back.

use rda_model::gateway::{DispatchEvent, EventKind};

fn parse(name: &str, json: &str) -> DispatchEvent {
    let kind = EventKind::from_name(name).expect("a known event");
    DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
}

#[test]
fn members_chunk_reads_not_found_ids_as_strings_and_numbers() {
    // discord: discord-api-docs developers/reference.mdx, "Snowflakes": an
    // ID the request sent as a JSON number is echoed back as a number.
    let json = r#"{"guild_id": "308994132968210433", "members": [], "chunk_index": 0,
        "chunk_count": 1, "not_found": ["41771983423143937", 123123], "nonce": "a1"}"#;
    let DispatchEvent::GuildMembersChunk(chunk) = parse("GUILD_MEMBERS_CHUNK", json) else {
        panic!("expected a members chunk");
    };
    let ids: Vec<u64> = chunk
        .not_found
        .iter()
        .flatten()
        .map(|id| id.get())
        .collect();
    assert_eq!(ids, [41_771_983_423_143_937, 123_123]);
    // IDs are written back as strings, the form Discord uses for its own IDs.
    let written = serde_json::to_value(&*chunk).unwrap();
    assert_eq!(
        written["not_found"],
        serde_json::json!(["41771983423143937", "123123"])
    );

    let json = r#"{"guild_id": "1", "members": [], "chunk_index": 0, "chunk_count": 1}"#;
    let DispatchEvent::GuildMembersChunk(chunk) = parse("GUILD_MEMBERS_CHUNK", json) else {
        panic!("expected a members chunk");
    };
    assert_eq!(chunk.not_found, None);
}

#[test]
fn presence_reads_activity_buttons_in_both_shapes() {
    use rda_model::gateway::ActivityButton;

    // discord: discord-api-docs developers/events/gateway-events.mdx,
    // "Activity Buttons": received activities carry only the labels.
    let json = r#"{"user": {"id": "80351110224678912"}, "guild_id": "1", "status": "online",
        "activities": [{"name": "Rocket League", "type": 0, "created_at": 1700000000000,
            "buttons": ["Join Party", "Watch"]}],
        "client_status": {"desktop": "online"}}"#;
    let DispatchEvent::PresenceUpdate(presence) = parse("PRESENCE_UPDATE", json) else {
        panic!("expected a presence");
    };
    let activity = &presence.activities.as_deref().unwrap()[0];
    let labels: Vec<_> = activity
        .buttons
        .iter()
        .flatten()
        .map(|b| b.label())
        .collect();
    assert_eq!(labels, [Some("Join Party"), Some("Watch")]);
    let written = serde_json::to_value(&*presence).unwrap();
    assert_eq!(
        written["activities"][0]["buttons"],
        serde_json::json!(["Join Party", "Watch"])
    );

    // The object shape a client sends, and an unexpected value, do not
    // fail the presence.
    let json = r#"{"user": {"id": "80351110224678912"},
        "activities": [{"name": "Game", "type": 0, "created_at": 1700000000000,
            "buttons": [{"label": "Join", "url": "https://example.com/"}, 7]}]}"#;
    let DispatchEvent::PresenceUpdate(presence) = parse("PRESENCE_UPDATE", json) else {
        panic!("expected a presence");
    };
    let buttons = presence.activities.as_deref().unwrap()[0]
        .buttons
        .clone()
        .unwrap();
    assert_eq!(
        buttons[0],
        ActivityButton::Link {
            label: "Join".into(),
            url: "https://example.com/".into(),
        }
    );
    assert!(matches!(buttons[1], ActivityButton::Unknown(_)));
    let written = serde_json::to_value(&*presence).unwrap();
    assert_eq!(
        written["activities"][0]["buttons"],
        serde_json::json!([{"label": "Join", "url": "https://example.com/"}, 7])
    );
}

#[test]
fn invite_create_reads_a_partial_target_application() {
    use rda_model::invite::InviteTargetType;

    // discord: discord-api-docs developers/events/gateway-events.mdx,
    // "Invite Create": `target_application` is a partial application.
    let json = r#"{"channel_id": "2", "code": "abcdef", "created_at": "2026-01-02T03:04:05.678+00:00",
        "guild_id": "1", "max_age": 86400, "max_uses": 0, "target_type": 2,
        "target_application": {"id": "880218394199220334", "name": "Watch Together",
            "icon": "fe2b7fa334817b0346d57416ad75e93b", "description": "", "max_participants": -1,
            "flags": 0},
        "temporary": false, "uses": 0, "expires_at": null}"#;
    let DispatchEvent::InviteCreate(invite) = parse("INVITE_CREATE", json) else {
        panic!("expected an invite");
    };
    assert_eq!(
        invite.target_type,
        Some(InviteTargetType::EmbeddedApplication)
    );
    let application = invite.target_application.as_ref().unwrap();
    assert_eq!(application.id.get(), 880_218_394_199_220_334);
    assert_eq!(application.name.as_deref(), Some("Watch Together"));
    assert_eq!(application.max_participants, Some(-1));
    assert_eq!(application.verify_key, None);
    let written = serde_json::to_value(&*invite).unwrap();
    assert_eq!(written["target_application"]["name"], "Watch Together");

    // Only the ID is required.
    let json = r#"{"channel_id": "2", "code": "abcdef", "created_at": "2026-01-02T03:04:05.678+00:00",
        "max_age": 0, "max_uses": 0, "target_type": 2, "target_application": {"id": "3"},
        "temporary": false, "uses": 0, "expires_at": null}"#;
    let DispatchEvent::InviteCreate(invite) = parse("INVITE_CREATE", json) else {
        panic!("expected an invite");
    };
    let application = invite.target_application.as_ref().unwrap();
    assert_eq!(
        (application.id.get(), application.name.as_deref()),
        (3, None)
    );
}

#[test]
fn rate_limited_reads_member_request_metadata() {
    use rda_model::gateway::RateLimitMetadata;

    // discord: discord-api-docs developers/events/gateway-events.mdx,
    // "Rate Limited": opcode 8 metadata has the guild and the nonce.
    let json = r#"{"opcode": 8, "retry_after": 27.5,
        "meta": {"guild_id": "613425648685547541", "nonce": "b0c9e1f2"}}"#;
    let DispatchEvent::RateLimited(limited) = parse("RATE_LIMITED", json) else {
        panic!("expected a rate limit");
    };
    let meta = limited.request_guild_members().unwrap();
    assert_eq!(meta.guild_id.get(), 613_425_648_685_547_541);
    assert_eq!(meta.nonce.as_ref().unwrap().to_string(), "b0c9e1f2");

    // Metadata of an opcode RDA does not know is kept as it arrived.
    let json =
        r#"{"opcode": 31, "retry_after": 1.5, "meta": {"channel_ids": ["2"], "extra": true}}"#;
    let DispatchEvent::RateLimited(limited) = parse("RATE_LIMITED", json) else {
        panic!("expected a rate limit");
    };
    let RateLimitMetadata::Unknown(raw) = &limited.meta else {
        panic!("expected unknown metadata");
    };
    assert_eq!(
        serde_json::to_value(raw.get()).unwrap(),
        serde_json::json!({"channel_ids": ["2"], "extra": true})
    );
    assert_eq!(limited.request_guild_members(), None);
}

#[test]
fn voice_channel_effect_reads_sound_ids_as_strings_and_numbers() {
    // discord: discord-api-docs developers/events/gateway-events.mdx,
    // "Voice Channel Effect Send": `sound_id` is a snowflake or an integer.
    let effect = |sound_id: &str| {
        let json = format!(
            r#"{{"channel_id": "2", "guild_id": "1", "user_id": "3", "animation_type": 0,
                "animation_id": 7, "sound_id": {sound_id}, "sound_volume": 0.5}}"#
        );
        let DispatchEvent::VoiceChannelEffectSend(effect) =
            parse("VOICE_CHANNEL_EFFECT_SEND", &json)
        else {
            panic!("expected a voice channel effect");
        };
        effect
    };
    let custom = effect(r#""1106714396018884649""#);
    assert_eq!(custom.sound_id.unwrap().get(), 1_106_714_396_018_884_649);
    let default = effect("3");
    assert_eq!(default.sound_id.unwrap().get(), 3);
    assert_eq!(serde_json::to_value(&*default).unwrap()["sound_id"], "3");

    let json = r#"{"channel_id": "2", "guild_id": "1", "user_id": "3",
        "emoji": {"id": "41771983429993937", "name": "party", "animated": false},
        "animation_type": 1, "animation_id": 0}"#;
    let DispatchEvent::VoiceChannelEffectSend(reaction) = parse("VOICE_CHANNEL_EFFECT_SEND", json)
    else {
        panic!("expected a voice channel effect");
    };
    assert_eq!(reaction.sound_id, None);

    // A Unicode emoji has no ID.
    let json = r#"{"channel_id": "2", "guild_id": "1", "user_id": "3",
        "emoji": {"id": null, "name": "\uD83C\uDF89"}, "animation_type": 0, "animation_id": 4}"#;
    let DispatchEvent::VoiceChannelEffectSend(unicode) = parse("VOICE_CHANNEL_EFFECT_SEND", json)
    else {
        panic!("expected a voice channel effect with a Unicode emoji");
    };
    let emoji = unicode.emoji.as_ref().unwrap();
    assert_eq!(emoji.id, None);
    assert_eq!(emoji.name.as_deref(), Some("\u{1F389}"));
}

#[test]
fn guild_create_reads_thread_members_without_ids() {
    // discord: discord-api-docs developers/resources/channel.mdx, "Thread
    // Member Structure": `id` and `user_id` are omitted on the member sent
    // within each thread in GUILD_CREATE.
    let mut guild: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/guild_create.json")).unwrap();
    guild["threads"][0]["member"] = serde_json::json!({
        "join_timestamp": "2026-01-02T03:04:05.678+00:00", "flags": 1
    });
    let json = serde_json::to_string(&guild).unwrap();
    let DispatchEvent::GuildCreate(guild) = parse("GUILD_CREATE", &json) else {
        panic!("expected a guild create");
    };
    let rda_model::gateway::GuildCreate::Available(guild) = &*guild else {
        panic!("expected an available guild");
    };
    let member = guild.threads[0].member.as_ref().unwrap();
    assert_eq!(member.flags, 1);
    assert_eq!((member.id, member.user_id), (None, None));
    // Written back without the keys, as received.
    let written = serde_json::to_value(member).unwrap();
    assert!(written.get("id").is_none() && written.get("user_id").is_none());

    // Thread member updates always carry both IDs and keep them required.
    let json = r#"{"id": "41771983423143939", "guild_id": "1", "user_id": "80351110224678912",
        "join_timestamp": "2026-01-02T03:04:05.678+00:00", "flags": 0}"#;
    let DispatchEvent::ThreadMemberUpdate(update) = parse("THREAD_MEMBER_UPDATE", json) else {
        panic!("expected a thread member update");
    };
    assert_eq!(update.id.get(), 41_771_983_423_143_939);
    assert_eq!(update.user_id.get(), 80_351_110_224_678_912);
}

#[test]
fn message_reads_a_poll_without_results() {
    // discord: discord-api-docs developers/resources/poll.mdx, "Poll
    // Results Object": `results` may be missing, meaning unknown results.
    let mut message: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/message.json")).unwrap();
    message["guild_id"] = "1".into();
    message["poll"] = serde_json::json!({
        "question": {"text": "Lunch?"},
        "answers": [
            {"answer_id": 1, "poll_media": {"text": "Pizza"}},
            {"answer_id": 2, "poll_media": {"text": "Salad"}}
        ],
        "expiry": "2026-01-03T03:04:05.678+00:00",
        "allow_multiselect": false,
        "layout_type": 1
    });
    let json = serde_json::to_string(&message).unwrap();
    let DispatchEvent::MessageCreate(message) = parse("MESSAGE_CREATE", &json) else {
        panic!("expected a message create");
    };
    let poll = message.poll.as_ref().unwrap();
    assert_eq!(poll.answers.len(), 2);
    assert_eq!(poll.results, None);
    // Written back without the key, as received.
    let written = serde_json::to_value(&*message).unwrap();
    assert!(written["poll"].get("results").is_none());
}

#[test]
fn integration_create_reads_an_external_integration_without_its_user() {
    let json = r#"{"id": "12345", "name": "Streams", "type": "twitch",
        "enabled": true, "syncing": false, "role_id": "4", "enable_emoticons": true,
        "expire_behavior": 0, "expire_grace_period": 1, "synced_at": "2026-01-02T03:04:05+00:00",
        "subscriber_count": 3, "revoked": false,
        "account": {"id": "account-1", "name": "streamer"}, "guild_id": "1"}"#;
    let DispatchEvent::IntegrationCreate(integration) = parse("INTEGRATION_CREATE", json) else {
        panic!("expected an integration");
    };
    let rda_model::gateway::GatewayIntegration::ExternalConnection(integration) = &*integration
    else {
        panic!("expected an external connection integration");
    };
    assert_eq!(integration.guild_id.get(), 1);
    assert_eq!(integration.id.get(), 12345);
}

#[test]
fn voice_state_update_reads_a_guest_member_without_a_join_time() {
    // discord: discord-api-docs developers/resources/guild.mdx, "Guild
    // Member Structure": `joined_at` is null in VOICE_STATE_UPDATE for a
    // member invited as a guest (member flag `1 << 4`).
    let json = r#"{"guild_id": "1", "channel_id": "2", "user_id": "80351110224678912",
        "session_id": "abc", "deaf": false, "mute": false, "self_deaf": false,
        "self_mute": false, "self_video": false, "suppress": false,
        "request_to_speak_timestamp": null,
        "member": {"user": {"id": "80351110224678912", "username": "guest",
            "discriminator": "0", "global_name": null, "avatar": null},
            "roles": [], "joined_at": null, "deaf": false, "mute": false, "flags": 16}}"#;
    let DispatchEvent::VoiceStateUpdate(state) = parse("VOICE_STATE_UPDATE", json) else {
        panic!("expected a voice state update");
    };
    let member = state.member.as_ref().unwrap();
    assert_eq!(member.joined_at, None);
    assert_eq!(member.flags, rda_model::flags::MemberFlags::IS_GUEST);
    // A guest's join time is absent from what is written back.
    let written = serde_json::to_value(member).unwrap();
    assert!(written.get("joined_at").is_none());

    // A member that joined keeps its join time.
    let json = json.replace(
        r#""joined_at": null"#,
        r#""joined_at": "2026-01-02T03:04:05.678+00:00""#,
    );
    let DispatchEvent::VoiceStateUpdate(state) = parse("VOICE_STATE_UPDATE", &json) else {
        panic!("expected a voice state update");
    };
    assert!(state.member.as_ref().unwrap().joined_at.is_some());
}

#[test]
fn message_create_reads_a_member_without_pending_or_a_join_time() {
    // discord: discord-api-docs developers/resources/guild.mdx, "Guild
    // Member Structure": the message author's member has no `user`, and no
    // `pending` outside GUILD_ events; `joined_at` is null for a guest.
    let mut message: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/message.json")).unwrap();
    message["guild_id"] = "1".into();
    message["member"] = serde_json::json!({
        "roles": [], "joined_at": null, "deaf": false, "mute": false, "flags": 16
    });
    let json = serde_json::to_string(&message).unwrap();
    let DispatchEvent::MessageCreate(message) = parse("MESSAGE_CREATE", &json) else {
        panic!("expected a message create");
    };
    let member = message.member.as_ref().unwrap();
    assert_eq!(member.joined_at, None);
    // Only members that passed screening trigger message events.
    assert!(!member.pending);
}

#[test]
fn guild_reads_without_its_limits_and_with_a_null_region() {
    // discord: discord-api-docs developers/resources/guild.mdx, "Guild
    // Structure": `max_members?`, `premium_subscription_count?`,
    // `max_video_channel_users?`, `max_stage_video_channel_users?`,
    // `widget_enabled?` and the deprecated `region? ?string`.
    let json = include_str!("fixtures/guild_create.json");
    let DispatchEvent::GuildCreate(guild) = parse("GUILD_CREATE", json) else {
        panic!("expected a guild create");
    };
    let rda_model::gateway::GuildCreate::Available(guild) = &*guild else {
        panic!("expected an available guild");
    };
    // Left out: unknown, not a limit of 0 or a turned-off widget.
    assert_eq!(guild.max_members, None);
    assert_eq!(guild.max_video_channel_users, None);
    assert_eq!(guild.max_stage_video_channel_users, None);
    assert_eq!(guild.widget_enabled, None);
    assert_eq!(guild.region, None);
    assert_eq!(guild.premium_subscription_count, Some(0));

    // A GUILD_UPDATE with the deprecated region sent as null.
    let mut update: serde_json::Value = serde_json::from_str(json).unwrap();
    let object = update.as_object_mut().unwrap();
    for key in [
        "joined_at",
        "large",
        "member_count",
        "members",
        "channels",
        "threads",
        "voice_states",
        "presences",
        "stage_instances",
        "guild_scheduled_events",
        "soundboard_sounds",
    ] {
        object.remove(key);
    }
    object.insert("region".into(), serde_json::Value::Null);
    object.insert("max_members".into(), 500_000.into());
    let json = serde_json::to_string(&update).unwrap();
    let DispatchEvent::GuildUpdate(guild) = parse("GUILD_UPDATE", &json) else {
        panic!("expected a guild update");
    };
    assert_eq!(guild.region, None);
    assert_eq!(guild.max_members, Some(500_000));
    let written = serde_json::to_value(&*guild).unwrap();
    assert!(written.get("region").is_none() && written.get("widget_enabled").is_none());
}

#[test]
fn message_create_reads_users_without_flags() {
    // discord: discord-api-docs developers/resources/user.mdx, "User
    // Structure": `flags?` and `public_flags?`. A webhook's author and a
    // mentioned user may come without them.
    let mut message: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/message.json")).unwrap();
    message["webhook_id"] = "41771983423143937".into();
    message["author"] = serde_json::json!({
        "id": "41771983423143937", "username": "Spidey Bot", "discriminator": "0000",
        "avatar": null, "bot": true
    });
    message["mentions"] = serde_json::json!([{
        "id": "80351110224678912", "username": "nelly", "discriminator": "0",
        "avatar": null, "global_name": null
    }]);
    let json = serde_json::to_string(&message).unwrap();
    let DispatchEvent::MessageCreate(message) = parse("MESSAGE_CREATE", &json) else {
        panic!("expected a message create");
    };
    assert_eq!(message.author.public_flags, None);
    assert_eq!(message.author.flags, None);
    assert_eq!(message.mentions[0].public_flags, None);

    // A user that has them keeps them.
    let json = r#"{"id": "1", "username": "x", "discriminator": "0", "flags": 64,
        "public_flags": 64}"#;
    let user: rda_model::user::User = serde_json::from_str(json).unwrap();
    let brave = Some(rda_model::flags::UserFlags::HYPESQUAD_ONLINE_HOUSE_1);
    assert_eq!((user.flags, user.public_flags), (brave, brave));
}

#[test]
fn message_reads_a_poll_without_an_end_time() {
    // discord: discord-api-docs developers/resources/poll.mdx, "Poll Object
    // Structure": `expiry` is nullable, reserved for polls that never end.
    let mut message: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/message.json")).unwrap();
    message["poll"] = serde_json::json!({
        "question": {"text": "Lunch?"},
        "answers": [{"answer_id": 1, "poll_media": {"text": "Pizza"}}],
        "expiry": null,
        "allow_multiselect": false,
        "layout_type": 1
    });
    let json = serde_json::to_string(&message).unwrap();
    let DispatchEvent::MessageCreate(message) = parse("MESSAGE_CREATE", &json) else {
        panic!("expected a message create");
    };
    assert_eq!(message.poll.as_ref().unwrap().expiry, None);
}

#[test]
fn onboarding_reads_a_prompt_option_without_a_description() {
    // discord: discord-api-docs developers/resources/guild.mdx, "Prompt
    // Option Structure": `description` is `?string`.
    let json = r#"{"id": "1067461047608422473", "title": "Lunch", "description": null,
        "emoji": {"id": null, "name": "\ud83c\udf55", "animated": false},
        "role_ids": [], "channel_ids": ["41771983423143937"]}"#;
    let option: rda_model::guild::OnboardingPromptOption = serde_json::from_str(json).unwrap();
    assert_eq!(option.description, None);
    assert_eq!(&*option.title, "Lunch");
}

#[test]
fn invites_read_a_null_channel() {
    // discord: discord-api-docs developers/resources/invite.mdx, "Invite
    // Structure": `channel` is `?partial channel object`.
    let json = r#"{"type": 0, "code": "0vCdhLbwjZZTWZLD", "expires_at": null,
        "guild_id": "165176875973476352",
        "guild": {"id": "165176875973476352", "name": "Fraggers", "splash": null,
            "banner": null, "description": null, "icon": null, "features": [],
            "verification_level": 2, "vanity_url_code": null, "nsfw_level": 0,
            "nsfw": false, "premium_subscription_count": 5},
        "channel": null}"#;
    let invite: rda_model::invite::GuildInvite = serde_json::from_str(json).unwrap();
    assert_eq!(invite.channel, None);
    // A missing channel is left out when written back, like other unset fields.
    let written = serde_json::to_value(&invite).unwrap();
    assert!(written.get("channel").is_none());

    let json = r#"{"type": 1, "code": "hZ3PXk7n", "expires_at": null, "channel": null}"#;
    let invite: rda_model::invite::GroupDmInvite = serde_json::from_str(json).unwrap();
    assert_eq!(invite.channel, None);
}

#[test]
fn webhooks_read_a_null_name() {
    // discord: discord-api-docs developers/resources/webhook.mdx, "Webhook
    // Structure": `name` is `?string`.
    let json = r#"{"type": 1, "id": "223704706495545344", "name": null, "avatar": null,
        "channel_id": "199737254929760256", "guild_id": "199737254929760256",
        "application_id": null}"#;
    let webhook: rda_model::webhook::GuildIncomingWebhook = serde_json::from_str(json).unwrap();
    assert_eq!(webhook.name, None);

    let json = r#"{"type": 3, "id": "658822586720976555", "name": null, "avatar": null,
        "channel_id": null, "guild_id": null, "application_id": "658822586720976555"}"#;
    let webhook: rda_model::webhook::ApplicationIncomingWebhook =
        serde_json::from_str(json).unwrap();
    assert_eq!(webhook.name, None);
}

#[test]
fn the_current_member_reads_a_guest_without_a_join_time() {
    // discord: discord-api-docs developers/resources/guild.mdx, "Guild
    // Member Structure": `joined_at` is `?ISO8601 timestamp`, `null` for a
    // member invited as a guest.
    let json = r#"{"user": {"id": "80351110224678912", "username": "nelly",
            "discriminator": "0", "avatar": null, "global_name": null},
        "nick": null, "avatar": null, "banner": null, "roles": [], "joined_at": null,
        "premium_since": null, "deaf": false, "mute": false, "flags": 16,
        "pending": false, "communication_disabled_until": null}"#;
    let member: rda_model::guild::PrivateGuildMember = serde_json::from_str(json).unwrap();
    assert_eq!(member.joined_at, None);
}

#[test]
fn lobby_members_read_without_flags() {
    // discord: discord-api-docs developers/resources/lobby.mdx, "Lobby
    // Member Structure": `flags?`.
    let json = r#"{"id": "41771983429993000", "metadata": null}"#;
    let member: rda_model::lobby::LobbyMember = serde_json::from_str(json).unwrap();
    assert_eq!(member.flags, None);

    let json = r#"{"id": "41771983429993000", "metadata": null, "flags": 1}"#;
    let member: rda_model::lobby::LobbyMember = serde_json::from_str(json).unwrap();
    let can_link = rda_model::flags::LobbyMemberFlags::CAN_LINK_LOBBY;
    assert_eq!(member.flags, Some(can_link));
}

#[test]
fn message_create_reads_link_preview_embeds_without_optional_fields() {
    // discord: discord-api-docs developers/resources/message.mdx, "Embed
    // Structure": `type?`; "Embed Provider Structure": `name?`; "Embed
    // Field Structure": `inline?`. Link previews and embeds from other bots
    // and webhooks may leave them out.
    let mut message: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/message.json")).unwrap();
    message["embeds"] = serde_json::json!([
        {
            "url": "https://example.com/article",
            "title": "An article",
            "description": "A preview of the article.",
            "provider": {"url": "https://example.com"},
            "thumbnail": {"url": "https://example.com/a.png",
                "proxy_url": "https://images-ext-1.discordapp.net/a.png",
                "width": 400, "height": 300}
        },
        {
            "type": "rich",
            "title": "Status",
            "fields": [{"name": "Uptime", "value": "3 days"},
                {"name": "Shards", "value": "4", "inline": true}],
            "provider": {"name": null}
        }
    ]);
    let json = serde_json::to_string(&message).unwrap();
    let DispatchEvent::MessageCreate(message) = parse("MESSAGE_CREATE", &json) else {
        panic!("expected a message create");
    };
    let preview = &message.embeds[0];
    assert_eq!(preview.kind, None);
    let provider = preview.provider.as_ref().unwrap();
    assert_eq!(provider.name, None);
    assert_eq!(provider.url.as_deref(), Some("https://example.com"));

    let rich = &message.embeds[1];
    assert_eq!(rich.kind, Some(rda_model::message::EmbedType::Rich));
    assert_eq!(rich.provider.as_ref().unwrap().name, None);
    let fields = rich.fields.as_ref().unwrap();
    assert_eq!(fields[0].inline, None);
    assert!(!fields[0].is_inline());
    assert_eq!(fields[1].inline, Some(true));
    assert!(fields[1].is_inline());

    // Writing the embeds back does not invent the fields Discord left out.
    let written = serde_json::to_value(&message.embeds).unwrap();
    assert!(written[0].get("type").is_none());
    assert!(written[0]["provider"].get("name").is_none());
    assert!(written[1]["fields"][0].get("inline").is_none());
    assert_eq!(written[1]["fields"][1]["inline"], true);
}

#[test]
fn message_create_reads_a_reference_without_a_type() {
    // discord: discord-api-docs developers/resources/message.mdx, "Message
    // Reference Structure": `type?`; "If `type` is unset, `DEFAULT` can be
    // assumed".
    let mut message: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/message.json")).unwrap();
    message["type"] = 19.into();
    message["message_reference"] = serde_json::json!({
        "channel_id": "290926798999357250", "message_id": "334385199974967042",
        "guild_id": "290926798626357250"
    });
    let json = serde_json::to_string(&message).unwrap();
    let DispatchEvent::MessageCreate(message) = parse("MESSAGE_CREATE", &json) else {
        panic!("expected a message create");
    };
    let reference = message.message_reference.as_ref().unwrap();
    assert_eq!(reference.kind, None);
    assert_eq!(
        reference.reference_type(),
        rda_model::message::MessageReferenceType::Default
    );
    let written = serde_json::to_value(reference).unwrap();
    assert!(written.get("type").is_none());

    // A forward names its type.
    let json = r#"{"type": 1, "channel_id": "1", "message_id": "2"}"#;
    let reference: rda_model::message::MessageReference = serde_json::from_str(json).unwrap();
    assert_eq!(
        reference.reference_type(),
        rda_model::message::MessageReferenceType::Forward
    );
}

#[test]
fn invites_read_a_guild_without_its_boost_count_or_nsfw_flag() {
    // discord: discord-api-docs developers/resources/invite.mdx, "Example
    // Invite Object" leaves out the guild's `nsfw`; developers/resources/
    // guild.mdx, "Guild Structure": `premium_subscription_count?`.
    let json = r#"{"type": 0, "code": "0vCdhLbwjZZTWZLD", "expires_at": null,
        "guild_id": "165176875973476352",
        "guild": {"id": "165176875973476352", "name": "CS:GO Fraggers Only",
            "splash": null, "banner": null, "description": "Very good description",
            "icon": null, "features": ["NEWS", "DISCOVERABLE"], "verification_level": 2,
            "vanity_url_code": null, "nsfw_level": 0},
        "channel": {"id": "165176875973476352", "name": "illuminati", "type": 0}}"#;
    let invite: rda_model::invite::GuildInvite = serde_json::from_str(json).unwrap();
    assert_eq!(invite.guild.premium_subscription_count, None);
    assert_eq!(invite.guild.nsfw, None);

    let json = json.replace(
        r#""nsfw_level": 0}"#,
        r#""nsfw_level": 0, "premium_subscription_count": 5}"#,
    );
    let invite: rda_model::invite::GuildInvite = serde_json::from_str(&json).unwrap();
    assert_eq!(invite.guild.premium_subscription_count, Some(5));
}

#[test]
fn the_current_member_reads_without_pending() {
    // discord: discord-api-docs developers/resources/guild.mdx, "Guild
    // Member Structure": `pending?`.
    let json = r#"{"user": {"id": "80351110224678912", "username": "nelly",
            "discriminator": "0", "avatar": null, "global_name": null},
        "nick": null, "avatar": null, "banner": null, "roles": [],
        "joined_at": "2015-04-26T06:26:56.936000+00:00", "premium_since": null,
        "deaf": false, "mute": false, "flags": 0, "communication_disabled_until": null}"#;
    let member: rda_model::guild::PrivateGuildMember = serde_json::from_str(json).unwrap();
    assert_eq!(member.pending, None);
}

#[test]
fn integration_create_reads_an_application_with_only_its_documented_fields() {
    // discord: discord-api-docs developers/resources/guild.mdx,
    // "Integration Application Structure": `id`, `name`, `icon`,
    // `description` and `bot?` only.
    let json = r#"{"id": "1006577389540425738", "name": "Helper", "type": "discord",
        "enabled": true, "account": {"id": "1006577389540425738", "name": "Helper"},
        "application": {"id": "1006577389540425738", "name": "Helper", "icon": null,
            "description": "",
            "bot": {"id": "1006577389540425738", "username": "Helper",
                "discriminator": "0", "avatar": null, "bot": true}},
        "scopes": ["bot", "applications.commands"], "user": {"id": "80351110224678912",
            "username": "nelly", "discriminator": "0", "avatar": null},
        "guild_id": "41771983423143936"}"#;
    let DispatchEvent::IntegrationCreate(integration) = parse("INTEGRATION_CREATE", json) else {
        panic!("expected an integration");
    };
    let rda_model::gateway::GatewayIntegration::Discord(integration) = &*integration else {
        panic!("expected a Discord integration");
    };
    assert_eq!(integration.application.flags, None);
    assert_eq!(integration.application.flags_new, None);
    assert_eq!(integration.application.kind, None);
}

#[test]
fn message_create_reads_a_partial_application_without_flags() {
    // discord: discord-api-docs developers/resources/message.mdx, "Message
    // Structure": `application?` is a partial application object;
    // developers/resources/application.mdx: `flags?`, `flags_new?`.
    let mut message: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/message.json")).unwrap();
    message["application"] = serde_json::json!({
        "id": "356869127241072640", "name": "A Game", "icon": null,
        "description": "A game with Rich Presence invites.", "cover_image": "ab12cd"
    });
    let json = serde_json::to_string(&message).unwrap();
    let DispatchEvent::MessageCreate(message) = parse("MESSAGE_CREATE", &json) else {
        panic!("expected a message create");
    };
    let application = message.application.as_ref().unwrap();
    assert_eq!(application.flags, None);
    assert_eq!(application.flags_new, None);
}

#[test]
fn emojis_and_stickers_without_availability_read_as_usable() {
    // discord: discord-api-docs developers/resources/emoji.mdx, "Emoji
    // Structure": `available?`; developers/resources/sticker.mdx, "Sticker
    // Structure": `available?`. Left out, it used to read as `false`, which
    // called a usable emoji unavailable.
    let json = r#"{"guild_id": "41771983423143936", "emojis": [
        {"id": "41771983429993937", "name": "LUL", "roles": [], "require_colons": true,
            "managed": false, "animated": false},
        {"id": "41771983429993938", "name": "boosted", "roles": [], "require_colons": true,
            "managed": false, "animated": false, "available": false}]}"#;
    let DispatchEvent::GuildEmojisUpdate(update) = parse("GUILD_EMOJIS_UPDATE", json) else {
        panic!("expected an emoji update");
    };
    assert_eq!(update.emojis[0].available, None);
    assert!(update.emojis[0].is_available());
    assert_eq!(update.emojis[1].available, Some(false));
    assert!(!update.emojis[1].is_available());

    let json = r#"{"id": "749054660769218631", "name": "Wave", "tags": "wave",
        "type": 2, "format_type": 1, "description": null,
        "guild_id": "41771983423143936"}"#;
    let sticker: rda_model::guild::GuildSticker = serde_json::from_str(json).unwrap();
    assert_eq!(sticker.available, None);
    assert!(sticker.is_available());
}

use rda_model::id::{AttachmentId, StickerId};
use rda_model::message::MessageFlags;

use super::*;
use crate::api::{
    CreateMessageInteractionCallbackData, CreateWebhookMessageRequest,
    CustomClientThemeShareRequest, RichEmbed, UpdateMessageInteractionCallbackData,
    UpdateWebhookMessageRequest,
};
use crate::builders::component::Component;

/// The edit bodies a reply can become, as JSON.
fn edits(reply: &Reply) -> [serde_json::Value; 3] {
    let response = UpdateWebhookMessageRequest::from(reply.clone());
    let message = crate::api::UpdateMessageRequest::from(reply.clone());
    let update = UpdateMessageInteractionCallbackData::from(reply.clone());
    [
        serde_json::to_value(&response).unwrap(),
        serde_json::to_value(&message).unwrap(),
        serde_json::to_value(&update).unwrap(),
    ]
}

#[test]
fn an_edit_says_which_files_stay_only_when_asked() {
    let id = |id| AttachmentId::new(id).unwrap();
    for body in edits(&Reply::new().content("Hi").replace_message()) {
        assert!(body.get("attachments").is_none(), "{body}");
    }
    for body in edits(&Reply::new().clear_files()) {
        assert_eq!(body["attachments"], serde_json::json!([]));
    }
    let kept = Reply::new()
        .keep_file(id(5))
        .keep_file(id(7))
        .keep_file(id(5));
    for body in edits(&kept) {
        assert_eq!(
            body["attachments"],
            serde_json::json!([{"id": "5"}, {"id": "7"}])
        );
    }
    // Clearing starts over, also for the files attached so far.
    let cleared = kept.file(upload::Upload::bytes("a.txt", "a")).clear_files();
    assert!(cleared.attached_files().is_empty());
    for body in edits(&cleared.keep_file(id(9))) {
        assert_eq!(body["attachments"], serde_json::json!([{"id": "9"}]));
    }
}

#[test]
fn a_new_message_has_no_files_to_keep() {
    let reply = Reply::new().content("Hi").clear_files();
    let message = serde_json::to_value(reply.clone().into_message(None, false)).unwrap();
    assert!(message.get("attachments").is_none());
    let response = serde_json::to_value(CreateMessageInteractionCallbackData::from(reply));
    assert!(response.unwrap().get("attachments").is_none());
}

#[test]
fn a_kept_file_can_change() {
    let (first, second) = (AttachmentId::new(8).unwrap(), AttachmentId::new(9).unwrap());
    let reply = Reply::new()
        .keep_file(first)
        .keep_file(KeptFile::new(second).spoiler_if(false))
        .keep_file(KeptFile::new(first).description("A chart").spoiler());
    for body in edits(&reply) {
        assert_eq!(
            body["attachments"],
            serde_json::json!([
                {"id": "8", "description": "A chart", "is_spoiler": true},
                {"id": "9", "is_spoiler": false}
            ])
        );
    }
    let long = KeptFile::new(first).description("x".repeat(1025));
    let error = Reply::new().keep_file(long).validate().unwrap_err();
    assert!(error.path.starts_with("attachments"), "{error}");
}

#[test]
fn kept_files_count_toward_the_limit() {
    let ids = (1..=10).map(|id| AttachmentId::new(id).unwrap());
    let full = ids.fold(Reply::new(), Reply::keep_file);
    assert!(full.validate().is_ok());
    let error = full
        .file(upload::Upload::bytes("a.txt", "a"))
        .validate()
        .unwrap_err();
    assert_eq!((error.path.as_str(), error.actual), ("attachments", 11));
}

#[test]
fn a_nonce_is_enforced_and_only_new_channel_messages_have_one() {
    let reply = Reply::new().content("Hi").nonce("job-1");
    assert!(reply.has_nonce());
    let message = serde_json::to_value(reply.clone().into_message(None, false)).unwrap();
    assert_eq!(message["nonce"], "job-1");
    assert_eq!(message["enforce_nonce"], true);
    let response = CreateMessageInteractionCallbackData::from(reply.clone());
    let response = serde_json::to_value(&response).unwrap();
    for body in edits(&reply).into_iter().chain([response]) {
        assert!(body.get("nonce").is_none(), "{body}");
    }
    assert!(reply.validate().is_ok());
    let nonce = |nonce: String| Reply::new().nonce(nonce).validate();
    assert!(nonce("n".repeat(25)).is_ok());
    assert_eq!(nonce("n".repeat(26)).unwrap_err().path, "nonce");
    assert_eq!(nonce(String::new()).unwrap_err().path, "nonce");
}

#[test]
fn an_update_to_components_v2_clears_the_old_content_and_embeds() {
    let update = |reply: Reply| {
        let body = UpdateMessageInteractionCallbackData::from(reply);
        serde_json::to_value(&body).unwrap()
    };
    let v2 = update(Reply::new().component(Component::text("New")));
    assert_eq!(v2.get("content"), Some(&serde_json::Value::Null));
    assert_eq!(v2.get("embeds"), Some(&serde_json::Value::Null));
    let plain = update(Reply::new().content("New"));
    assert_eq!(plain["content"], "New");
    assert!(plain.get("embeds").is_none());
}

#[test]
fn a_forum_post_message_keeps_only_the_flags_discord_takes_there() {
    let reply = Reply::new()
        .content("First post")
        .flags(MessageFlags::SUPPRESS_EMBEDS | MessageFlags::SUPPRESS_NOTIFICATIONS)
        .ephemeral()
        .tts();
    let body = crate::api::ForumThreadMessageRequest::from(reply);
    let json = serde_json::to_value(&body).unwrap();
    let expected = (MessageFlags::SUPPRESS_EMBEDS | MessageFlags::SUPPRESS_NOTIFICATIONS).bits();
    assert_eq!(json["content"], "First post");
    assert_eq!(json["flags"], expected);
    assert!(json.get("tts").is_none());
}

#[test]
fn stickers_reach_new_channel_messages_and_forum_posts_only() {
    let sticker = StickerId::new(7).unwrap();
    let reply = Reply::new().content("Hi").sticker(sticker);
    let message = serde_json::to_value(reply.clone().into_message(None, false)).unwrap();
    assert_eq!(message["sticker_ids"], serde_json::json!(["7"]));
    let post = crate::api::ForumThreadMessageRequest::from(reply.clone());
    let post = serde_json::to_value(&post).unwrap();
    assert_eq!(post["sticker_ids"], serde_json::json!(["7"]));
    // An interaction response has no field for them.
    let response = CreateMessageInteractionCallbackData::from(reply);
    let response = serde_json::to_value(&response).unwrap();
    assert!(response.get("sticker_ids").is_none());
    // Without stickers the field is left out.
    let plain = serde_json::to_value(Reply::new().content("Hi").into_message(None, false));
    assert!(plain.unwrap().get("sticker_ids").is_none());
}

#[test]
fn new_messages_need_content_and_fit_the_limits() {
    assert_eq!(
        Reply::new().validate_new().unwrap_err().kind(),
        ValidationKind::Invalid
    );
    assert!(Reply::new().validate().is_ok());
    let ids = (1..=101).map(|id| rda_model::id::UserId::new(id).unwrap());
    let error = Reply::new()
        .content("hi")
        .mentions(AllowedMentions::none().users(ids))
        .validate()
        .unwrap_err();
    assert_eq!(error.path, "allowed_mentions.users");
    assert_eq!(error.kind(), ValidationKind::TooMany);
    let file = |len: usize| {
        Reply::new().file(upload::Upload::bytes("a.txt", "a").description("d".repeat(len)))
    };
    assert!(file(1024).validate().is_ok());
    let error = file(1025).validate().unwrap_err();
    assert_eq!(error.path, "attachments[0].description");
    // Whether one large file fits depends on the server.
    let large = upload::Upload::bytes("a.bin", vec![0; upload::DEFAULT_FILE_LIMIT + 1]);
    assert!(Reply::new().file(large).validate().is_ok());
    let empty = Reply::new().component(component::Component::row([component::Select::string(
        "menu",
    )]));
    let error = empty.validate().unwrap_err();
    assert_eq!(error.kind(), ValidationKind::TooFew);
    assert!(error.to_string().contains("too few"), "{error}");
}

#[test]
fn components_that_say_nothing_are_refused() {
    use component::{Component, Container, Select, SelectOption};
    let menu = |options: Vec<SelectOption>| {
        component::validate(&[Component::row([Select::string("menu").options(options)])])
    };
    assert!(
        menu(vec![
            SelectOption::new("A", "a"),
            SelectOption::new("B", "b")
        ])
        .is_ok()
    );
    assert!(
        menu(vec![
            SelectOption::new("A", "a"),
            SelectOption::new("B", "a")
        ])
        .is_err()
    );
    assert!(menu(vec![SelectOption::new("", "a")]).is_err());
    assert!(
        menu(vec![
            SelectOption::new("A", "a").selected(),
            SelectOption::new("B", "b").selected(),
        ])
        .is_err()
    );
    assert!(component::validate(&[Component::text("")]).is_err());
    let empty = Container::new(Vec::<Component>::new());
    assert!(component::validate(&[empty.clone().into()]).is_err());
    assert!(component::validate(&[empty.text("Hello").into()]).is_ok());
}

#[test]
fn stickers_are_checked_against_the_limits() {
    let sticker = |id| StickerId::new(id).unwrap();
    let three = Reply::new().stickers((1..=3).map(sticker));
    three.validate().unwrap();
    let error = three.clone().sticker(sticker(4)).validate().unwrap_err();
    assert_eq!(
        (error.path.as_str(), error.limit, error.actual),
        ("sticker_ids", 3, 4)
    );
    let error = three.validate_edit().unwrap_err();
    assert_eq!(error.path, "sticker_ids");
    let v2 = Reply::new()
        .sticker(sticker(1))
        .flags(MessageFlags::IS_COMPONENTS_V2);
    let error = v2.validate().unwrap_err();
    assert_eq!(error.path, "sticker_ids");
    assert_eq!(error.kind(), ValidationKind::Invalid);
}

#[test]
fn what_a_components_v2_message_cannot_have_is_named_with_a_way_out() {
    let v2 = || Reply::new().component(Component::text("Hello"));
    v2().validate().unwrap();
    for (reply, text) in [
        (
            v2().content("Hello"),
            "content: a Components V2 message cannot have content; put the text into a \
             text display (`Component::text`)",
        ),
        (
            v2().embed(Embed::new().title("Hello")),
            "embeds: a Components V2 message cannot have embeds; show the same in a \
             container (`Container`)",
        ),
        (
            v2().poll(poll::Poll::new("Q").answer("A")),
            "poll: a Components V2 message cannot have a poll; send it in a message of its \
             own",
        ),
    ] {
        let error = reply.validate().unwrap_err();
        assert_eq!(error.kind(), ValidationKind::Invalid);
        assert_eq!(error.to_string(), text);
    }
}

#[test]
fn what_an_edit_cannot_add_is_named_with_a_way_out() {
    let reply = Reply::new().poll(poll::Poll::new("Q").answer("A"));
    let error = reply.validate_edit().unwrap_err();
    assert_eq!(error.kind(), ValidationKind::Invalid);
    assert_eq!(
        error.to_string(),
        "poll: an edit cannot add or change a poll; send it as a new message"
    );
}

#[test]
fn embed_images_and_thumbnails_without_alt_text_are_reported() {
    use accessibility::AccessibilityProblem;
    use embed::EmbedImage;

    let reply = Reply::new()
        .embed(Embed::new().title("Text only"))
        .embed(
            Embed::new()
                .image("https://example.com/map.png")
                .thumbnail(EmbedImage::new("https://example.com/logo.png").description("   ")),
        )
        .embed(
            Embed::new()
                .image(EmbedImage::new("https://example.com/map.png").description("A map"))
                .thumbnail(EmbedImage::new("attachment://logo.png").description("The logo")),
        );
    let found: Vec<_> = reply
        .accessibility_issues()
        .into_iter()
        .map(|issue| (issue.path, issue.problem))
        .collect();
    assert_eq!(
        found,
        [
            (
                "embeds[1].image".to_owned(),
                AccessibilityProblem::EmbedImageWithoutAlt
            ),
            (
                "embeds[1].thumbnail".to_owned(),
                AccessibilityProblem::EmbedThumbnailWithoutAlt
            ),
        ]
    );
}

#[test]
fn references_to_files_the_message_lacks_are_reported() {
    use component::{Container, MediaGallery, MediaItem};

    let file = || upload::Upload::bytes("my chart.png", vec![0u8; 4]);
    let paths = |reply: Reply| -> Vec<String> {
        reply
            .file_problems()
            .into_iter()
            .map(|(path, _)| path)
            .collect()
    };
    let embed = |url: &str| Reply::new().file(file()).embed(Embed::new().image(url));
    assert_eq!(paths(embed("https://example.com/a.png")), [""; 0]);
    assert_eq!(paths(embed("attachment://my_chart.png")), [""; 0]);
    let wrong = embed("attachment://my chart.png");
    assert_eq!(paths(wrong.clone()), ["embeds[0].image"]);
    let (_, advice) = wrong.file_problems().remove(0);
    assert!(advice.contains("no file named `my chart.png`"), "{advice}");

    let gallery = MediaGallery::new([
        MediaItem::new("attachment://my_chart.png"),
        MediaItem::new("attachment://other.png"),
    ]);
    let card = Container::new([Component::from(gallery)]);
    assert_eq!(
        paths(Reply::new().file(file()).component(card)),
        ["components[0].components[0].items[1]"]
    );
}

#[test]
fn files_a_components_v2_message_does_not_show_are_reported() {
    use component::FileDisplay;

    let reply = || {
        Reply::new()
            .file(upload::Upload::bytes("log.txt", "text"))
            .component(Component::text("The log:"))
    };
    let problems = reply().file_problems();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].0, "attachments[0]");
    assert!(problems[0].1.contains("FileDisplay::new(\"log.txt\")"));
    let shown = reply().component(FileDisplay::new("log.txt"));
    assert!(shown.file_problems().is_empty());
    let plain = Reply::new().file(upload::Upload::bytes("log.txt", "text"));
    assert!(plain.file_problems().is_empty());
}

#[test]
fn media_and_files_with_blank_descriptions_are_reported() {
    use accessibility::AccessibilityProblem;
    use component::{MediaGallery, MediaItem};

    let reply = Reply::new()
        .file(upload::Upload::bytes("photo.jpg", vec![0u8; 4]).description(" "))
        .file(upload::Upload::bytes("photo.webp", vec![0u8; 4]).description("A cat"))
        .file(upload::Upload::bytes("game.zip", vec![0u8; 4]))
        .component(Component::from(MediaGallery::new([
            MediaItem::new("attachment://photo.webp").description("A cat"),
            MediaItem::new("https://example.com/b.png").description(""),
            MediaItem::new("https://example.com/c.png"),
        ])));
    let found: Vec<_> = reply
        .accessibility_issues()
        .into_iter()
        .map(|issue| (issue.path, issue.problem))
        .collect();
    assert_eq!(
        found,
        [
            (
                "attachments[0]".to_owned(),
                AccessibilityProblem::ImageFileWithoutDescription
            ),
            (
                "components[0].items[1]".to_owned(),
                AccessibilityProblem::MediaWithoutDescription
            ),
            (
                "components[0].items[2]".to_owned(),
                AccessibilityProblem::MediaWithoutDescription
            ),
        ]
    );
}

#[test]
fn replacing_a_message_keeps_what_the_reply_sets() {
    let page = Reply::new()
        .content("two")
        .component(Component::row([component::Button::primary("x", "x")]))
        .replace_message();
    let json = serde_json::to_string(&UpdateWebhookMessageRequest::from(page)).unwrap();
    assert!(json.contains(r#""content":"two""#), "{json}");
    assert!(json.contains(r#""embeds":[]"#), "{json}");
    assert!(json.contains(r#""custom_id":"x""#), "{json}");
    let v2 = Reply::new()
        .component(Component::text("hi"))
        .replace_message();
    v2.validate().unwrap();
}

#[test]
fn flag_setters_with_a_condition_match_the_plain_ones() {
    assert_eq!(Reply::new().ephemeral_if(true), Reply::new().ephemeral());
    assert_eq!(Reply::new().ephemeral().ephemeral_if(false), Reply::new());
    let flagged = Reply::new().flags(MessageFlags::EPHEMERAL | MessageFlags::SUPPRESS_EMBEDS);
    assert_eq!(
        flagged.ephemeral_if(false).effective_flags(),
        MessageFlags::SUPPRESS_EMBEDS
    );
    assert_eq!(Reply::new().tts_if(true), Reply::new().tts());
    assert_eq!(Reply::new().tts().tts_if(false), Reply::new());
}

#[test]
fn default_mentions_apply_only_to_replies_that_chose_none() {
    use rda_model::id::UserId;
    let users = AllowedMentions::none().all_users();
    let plain = Reply::new().default_mentions(users.clone());
    assert_eq!(
        serde_json::to_value(plain.allowed_mentions()).unwrap(),
        serde_json::json!({"parse": ["users"]})
    );
    let pinging = Reply::new()
        .ping(UserId::new(7).unwrap().mention())
        .default_mentions(users);
    assert_eq!(
        serde_json::to_value(pinging.allowed_mentions()).unwrap(),
        serde_json::json!({"parse": [], "users": ["7"]})
    );
}

#[test]
fn pings_allow_only_the_typed_targets() {
    use rda_model::id::{ChannelId, RoleId, UserId};
    let user = UserId::new(7).unwrap().mention();
    let role = RoleId::new(8).unwrap().mention();
    let reply = Reply::new()
        .content(format!("{user} {role}"))
        .ping(user)
        .ping(user)
        .ping(role)
        .ping(ChannelId::new(9).unwrap().mention());
    let json = serde_json::to_value(reply.allowed_mentions()).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"parse": [], "users": ["7"], "roles": ["8"]})
    );
    let quiet = serde_json::to_value(Reply::new().allowed_mentions()).unwrap();
    assert_eq!(quiet, serde_json::json!({"parse": []}));
}

fn json(body: &impl serde_core::Serialize) -> String {
    serde_json::to_string(body).unwrap()
}

#[test]
fn channel_messages_reply_without_pinging_by_default() {
    use crate::api::MessageReferenceRequest;
    use rda_model::id::Id;

    let reference = || Some(MessageReferenceRequest::new(Id::new(7).unwrap()));
    let body = Reply::from("hi")
        .ephemeral()
        .into_message(reference(), false);
    assert_eq!(
        serde_json::to_string(&body).unwrap(),
        r#"{"allowed_mentions":{"parse":[]},"content":"hi","message_reference":{"message_id":"7"}}"#
    );
    let body = Reply::from("hi").into_message(reference(), true);
    assert!(
        serde_json::to_string(&body)
            .unwrap()
            .contains(r#""allowed_mentions":{"parse":[],"replied_user":true}"#)
    );
}

#[test]
fn a_reply_converts_into_each_body_and_pings_nobody_by_default() {
    let reply = Reply::new().content("hi").ephemeral().tts();
    assert_eq!(
        json(&CreateMessageInteractionCallbackData::from(reply.clone())),
        r#"{"allowed_mentions":{"parse":[]},"content":"hi","flags":64,"tts":true}"#
    );
    assert_eq!(
        json(&CreateWebhookMessageRequest::from(reply.clone())),
        r#"{"allowed_mentions":{"parse":[]},"content":"hi","flags":64,"tts":true}"#
    );
    assert_eq!(
        json(&UpdateWebhookMessageRequest::from(reply.clone())),
        r#"{"allowed_mentions":{"parse":[]},"content":"hi"}"#,
        "an edit cannot change visibility"
    );
    assert_eq!(
        json(&UpdateMessageInteractionCallbackData::from(reply)),
        r#"{"allowed_mentions":{"parse":[]},"content":"hi"}"#
    );
}

#[test]
fn cleared_components_and_embeds_are_sent_as_empty_lists() {
    use self::component::Button;

    let button = || Component::row([Button::primary("Yes", "vote:yes")]);
    let reply = Reply::new()
        .component(button())
        .embed(RichEmbed::new().title("Poll"))
        .clear_components()
        .clear_embeds();
    let expected = r#"{"allowed_mentions":{"parse":[]},"components":[],"embeds":[]}"#;
    assert_eq!(
        json(&UpdateWebhookMessageRequest::from(reply.clone())),
        expected
    );
    assert_eq!(
        json(&crate::api::UpdateMessageRequest::from(reply.clone())),
        expected
    );
    assert_eq!(
        json(&UpdateMessageInteractionCallbackData::from(reply)),
        expected
    );

    let replaced = Reply::new().clear_components().component(button());
    let body = json(&UpdateWebhookMessageRequest::from(replaced));
    assert!(body.contains(r#""components":[{"#), "{body}");

    let untouched = json(&UpdateWebhookMessageRequest::from(Reply::new()));
    assert_eq!(untouched, r#"{"allowed_mentions":{"parse":[]}}"#);
}

#[test]
fn a_poll_goes_into_new_messages_and_never_into_edits() {
    use self::poll::Poll;

    let reply = || Reply::new().poll(Poll::new("Q").answer("A"));
    let poll = r#""poll":{"answers":[{"poll_media":{"text":"A"}}],"question":{"text":"Q"}}"#;
    for body in [
        json(&CreateMessageInteractionCallbackData::from(reply())),
        json(&CreateWebhookMessageRequest::from(reply())),
        json(&reply().into_message(None, false)),
        json(&UpdateWebhookMessageRequest::from(reply())),
    ] {
        assert!(body.contains(poll), "{body}");
    }
    let edit = json(&crate::api::UpdateMessageRequest::from(reply()));
    assert!(!edit.contains("poll"), "{edit}");
    assert!(reply().validate().is_ok());
    assert_eq!(reply().validate_edit().unwrap_err().path, "poll");
    assert!(Reply::new().content("hi").validate_edit().is_ok());
}

#[test]
fn a_theme_goes_into_new_channel_messages_only() {
    let theme = CustomClientThemeShareRequest::new(58, [rda_model::color::Color::new(1)], 0);
    let reply = Reply::new().shared_client_theme(theme);
    assert!(!reply.is_empty());
    assert!(reply.validate_new().is_ok());
    let sent = json(&reply.clone().into_message(None, false));
    assert!(sent.contains(r#""shared_client_theme":{"#), "{sent}");
    let path = "shared_client_theme";
    assert_eq!(reply.validate_edit().unwrap_err().path, path);
    let v2 = reply.component(Component::text("hi"));
    assert_eq!(v2.validate().unwrap_err().path, path);
}

#[test]
fn a_theme_is_validated_with_the_message() {
    let check = |mix, colors: u32, angle| {
        let colors = (0..colors).map(rda_model::color::Color::new);
        let theme = CustomClientThemeShareRequest::new(mix, colors, angle);
        Reply::new().shared_client_theme(theme).validate_new()
    };
    check(0, 1, 0).unwrap();
    check(100, 5, 360).unwrap();
    for (mix, colors, angle, field, kind) in [
        (50, 0, 0, "colors", ValidationKind::TooFew),
        (50, 6, 0, "colors", ValidationKind::TooMany),
        (50, 1, 361, "gradient_angle", ValidationKind::Invalid),
        (50, 1, -1, "gradient_angle", ValidationKind::Invalid),
        (101, 1, 0, "base_mix", ValidationKind::Invalid),
        (-1, 1, 0, "base_mix", ValidationKind::Invalid),
    ] {
        let error = check(mix, colors, angle).unwrap_err();
        assert_eq!(error.path, format!("shared_client_theme.{field}"));
        assert_eq!(error.kind(), kind, "{error}");
    }
}

#[test]
fn a_poll_is_validated_with_the_message() {
    use self::poll::Poll;

    let empty = Reply::new().poll(Poll::new("Q"));
    assert_eq!(empty.validate().unwrap_err().path, "poll.answers");
    let v2 = Reply::new()
        .component(Component::text("hi"))
        .poll(Poll::new("Q").answer("A"));
    assert_eq!(v2.validate().unwrap_err().path, "poll");
}

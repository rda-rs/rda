//! Accessibility checks on outgoing messages against a mock Discord.

use std::sync::Arc;

use rda::ext::ChannelIdExt as _;
use rda_base::time::Wall;
use rda_http::builders::Reply;
use rda_http::builders::accessibility::AccessibilityProblem;
use rda_http::builders::component::{
    Button, Component, Container, Section, Select, SelectKind, SelectOption, Thumbnail,
};
use rda_http::builders::upload::Upload;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::ChannelId;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const MESSAGES: &str = "/channels/{channel_id}/messages";

fn client(discord: &MockDiscord, strict: bool) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let mut builder = Http::builder(Token::new("abc.def").unwrap()).transport(discord.transport());
    if strict {
        builder = builder.strict_accessibility();
    }
    let (http, _task) = builder
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    http
}

const MESSAGE: &str = r#"{"id": "30", "channel_id": "20", "author": {"id": "2", "username": "a",
    "discriminator": "0"}, "content": "", "timestamp": "2026-01-01T00:00:00Z",
    "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
    "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0}"#;

fn chart() -> Upload {
    Upload::bytes("chart.png", vec![0u8; 4])
}

#[test]
fn issues_are_found_in_files_rows_containers_sections_and_selects() {
    let options = SelectKind::String(vec![
        SelectOption::new("Red", "red"),
        SelectOption::new("⭐", "star"),
    ]);
    let reply = Reply::new()
        .file(chart())
        .file(chart().description("Weekly sign-ups"))
        .file(Upload::bytes("notes.txt", "plain text"))
        .component(Container::new([Component::from(Section::new(
            ["Latest chart"],
            Thumbnail::new("attachment://chart.png"),
        ))]))
        .component(Component::row([
            Button::primary("👍", "like"),
            Button::secondary("Next", "next").emoji("➡️"),
        ]))
        .component(Component::row([Select::new("color", options)]));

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
                "components[0].components[0].accessory".to_owned(),
                AccessibilityProblem::MediaWithoutDescription
            ),
            (
                "components[1].components[0]".to_owned(),
                AccessibilityProblem::EmojiOnlyLabel
            ),
            (
                "components[2].components[0].options[1]".to_owned(),
                AccessibilityProblem::EmojiOnlyLabel
            ),
        ]
    );
    assert!(
        Reply::new()
            .file(chart().description("Weekly sign-ups"))
            .accessibility_issues()
            .is_empty()
    );
}

#[tokio::test(start_paused = true)]
async fn strict_checks_refuse_the_message_and_send_nothing() {
    let discord = MockDiscord::new();
    let http = client(&discord, true);
    let channel = ChannelId::new(20).unwrap();

    let error = channel
        .send(&http, Reply::new().content("Sign-ups").file(chart()))
        .await
        .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("attachments[0]"), "{message}");
    assert!(message.contains("alt text"), "{message}");
    assert!(discord.calls().is_empty(), "nothing is sent");
}

#[tokio::test(start_paused = true)]
async fn without_strict_checks_the_message_is_sent() {
    let discord = MockDiscord::new();
    discord.respond(Method::Post, MESSAGES, MockResponse::json(200, MESSAGE));
    let http = client(&discord, false);
    assert!(!http.strict_accessibility());

    ChannelId::new(20)
        .unwrap()
        .send(&http, Reply::new().content("Sign-ups").file(chart()))
        .await
        .unwrap();
    assert_eq!(discord.calls_to(Method::Post, MESSAGES).len(), 1);
}

#[tokio::test]
async fn a_message_can_be_checked_as_a_client_would() {
    let discord = MockDiscord::new();
    let (strict, lenient) = (client(&discord, true), client(&discord, false));
    let new = Reply::new().content("Sign-ups").file(chart());
    let error = new.validate_for(&strict).unwrap_err();
    assert_eq!(error.path, "attachments[0]");
    assert!(new.validate_for(&lenient).is_ok());
    // An edit of the text says nothing about the images that are there.
    let edit = Reply::new().content("Sign-ups in May");
    assert!(edit.validate_edit_for(&strict).is_ok());
    assert!(new.validate_edit_for(&strict).is_err());
}

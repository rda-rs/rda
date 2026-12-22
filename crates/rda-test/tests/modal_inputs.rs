//! Reading the newer modal inputs: radio groups, checkbox groups,
//! checkboxes, selects and file uploads.

#![cfg(feature = "gateway")]

use rda::interaction::modal::{Modal as _, ModalCtx};
use rda_http::api::ModalInteractionCallbackRequest;
use rda_model::id::{RoleId, UserId};
use rda_model::message::Attachment;
use rda_test::bot::TestBot;
use serde_json::json;

#[rda::modal("report")]
async fn report_sent(ctx: ModalCtx) -> rda::Result {
    let files = ctx.files("shots")?;
    let names: Vec<_> = files.iter().map(|file| file.filename.to_string()).collect();
    ctx.reply(format!(
        "severity={:?} areas={:?} contact={} notes={:?} files={names:?} missing={}",
        ctx.choice("severity"),
        ctx.values("areas"),
        ctx.checked("contact"),
        ctx.text("notes"),
        ctx.values("nothing").is_empty() && !ctx.checked("nothing"),
    ))
    .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn every_input_kind_is_read() {
    let bot = TestBot::new(|router| router.register_modal(report_sent));
    let label = |component: serde_json::Value| json!({"type": 18, "component": component});
    let out = bot
        .submit_data(json!({
            "custom_id": "report",
            "components": [
                label(json!({"type": 21, "id": 1, "custom_id": "severity", "value": "high"})),
                label(json!({"type": 22, "id": 2, "custom_id": "areas", "values": ["chat", "voice"]})),
                label(json!({"type": 23, "id": 3, "custom_id": "contact", "value": true})),
                label(json!({"type": 4, "id": 4, "custom_id": "notes", "value": ""})),
                label(json!({"type": 19, "id": 5, "custom_id": "shots", "values": ["111"]})),
            ],
            "resolved": {"attachments": {"111": {
                "id": "111",
                "filename": "screen.png",
                "size": 2048,
                "url": "https://cdn.discordapp.com/attachments/1/111/screen.png",
                "proxy_url": "https://media.discordapp.net/attachments/1/111/screen.png"
            }}}
        }))
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some(
            r#"severity=Some("high") areas=["chat", "voice"] contact=true notes=None files=["screen.png"] missing=true"#
        )
    );
}

#[tokio::test(start_paused = true)]
async fn an_unanswered_radio_group_has_no_choice() {
    let bot = TestBot::new(|router| router.register_modal(report_sent));
    let out = bot
        .submit_data(json!({
            "custom_id": "report",
            "components": [
                {"type": 18, "component": {"type": 21, "id": 1, "custom_id": "severity", "value": null}},
                {"type": 18, "component": {"type": 19, "id": 2, "custom_id": "shots", "values": []}},
            ]
        }))
        .send()
        .await;
    assert!(
        out.reply()
            .unwrap()
            .content()
            .unwrap()
            .starts_with("severity=None areas=[] contact=false")
    );
}

#[derive(rda::Choice, Debug, PartialEq)]
enum Severity {
    #[choice(name = "Low")]
    Low,
    High,
}

#[derive(rda::Modal, Debug)]
#[modal(title = "Report")]
struct Typed {
    #[input(label = "Who?", description = "Pick one")]
    user: UserId,
    #[input(label = "How bad?")]
    severity: Option<Severity>,
    #[input(label = "Roles")]
    roles: Vec<RoleId>,
    #[input(label = "Urgent")]
    urgent: bool,
    #[input(label = "Files")]
    files: Vec<Attachment>,
}

#[rda::modal("typed")]
async fn typed_sent(ctx: ModalCtx, form: Typed) -> rda::Result {
    ctx.reply(format!(
        "{} {:?} {} {} {}",
        form.user,
        form.severity,
        form.roles.len(),
        form.urgent,
        form.files.len()
    ))
    .await?;
    Ok(())
}

#[test]
fn a_derived_form_shows_an_input_per_type() {
    let form = Typed::form(typed_sent::id());
    form.validate().unwrap();
    let json = serde_json::to_value(ModalInteractionCallbackRequest::from(form)).unwrap();
    let inputs = json["data"]["components"].as_array().unwrap();
    let kinds: Vec<_> = inputs
        .iter()
        .map(|label| label["component"]["type"].as_i64().unwrap())
        .collect();
    assert_eq!(kinds, [5, 21, 6, 23, 19]);
    assert_eq!(inputs[0]["description"], "Pick one");
    assert_eq!(inputs[1]["component"]["required"], false);
    assert_eq!(inputs[2]["component"]["min_values"], 0);

    let filled = Typed {
        user: UserId::new(7).unwrap(),
        severity: Some(Severity::High),
        roles: vec![RoleId::new(8).unwrap()],
        urgent: true,
        files: Vec::new(),
    };
    let form = filled.prefilled(typed_sent::id());
    form.validate().unwrap();
    let json = serde_json::to_value(ModalInteractionCallbackRequest::from(form)).unwrap();
    let inputs = &json["data"]["components"];
    assert_eq!(inputs[0]["component"]["default_values"][0]["id"], "7");
    assert_eq!(inputs[1]["component"]["options"][1]["default"], true);
    assert_eq!(inputs[2]["component"]["default_values"][0]["id"], "8");
    assert_eq!(inputs[3]["component"]["default"], true);
}

#[tokio::test(start_paused = true)]
async fn a_derived_form_reads_every_type() {
    let bot = TestBot::new(|router| router.register_modal(typed_sent));
    let submit = |severity: serde_json::Value| {
        let label = |component: serde_json::Value| json!({"type": 18, "component": component});
        json!({"custom_id": "typed", "components": [
            label(json!({"type": 5, "id": 1, "custom_id": "user", "values": ["7"]})),
            label(json!({"type": 21, "id": 2, "custom_id": "severity", "value": severity})),
            label(json!({"type": 6, "id": 3, "custom_id": "roles", "values": ["8", "9"]})),
            label(json!({"type": 23, "id": 4, "custom_id": "urgent", "value": true})),
            label(json!({"type": 19, "id": 5, "custom_id": "files", "values": []})),
        ]})
    };
    let out = bot.submit_data(submit(json!("high"))).send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("7 Some(High) 2 true 0")
    );
    let out = bot.submit_data(submit(json!(null))).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("7 None 2 true 0"));
}

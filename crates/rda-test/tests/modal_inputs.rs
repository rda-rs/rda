//! Reading the newer modal inputs: radio groups, checkbox groups,
//! checkboxes, selects and file uploads.

#![cfg(feature = "gateway")]

use rda::interaction::modal::ModalCtx;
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

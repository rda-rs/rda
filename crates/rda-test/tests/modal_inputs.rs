//! Reading the newer modal inputs: radio groups, checkbox groups,
//! checkboxes, selects and file uploads.

#![cfg(feature = "gateway")]

use std::time::Duration;

use rda::interaction::modal::{Modal as _, ModalCtx};
use rda_http::api::ModalInteractionCallbackRequest;
use rda_model::id::{EmojiId, RoleId, UserId};
use rda_model::message::Attachment;
use rda_model::timestamp::Timestamp;
use rda_model::utils::args::{InviteCode, MessageLink};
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

#[tokio::test(start_paused = true)]
async fn a_form_opened_before_an_input_was_added_is_not_read_as_unanswered() {
    let bot = TestBot::new(|router| router.register_modal(typed_sent));
    let label = |component: serde_json::Value| json!({"type": 18, "component": component});
    let user = label(json!({"type": 5, "id": 1, "custom_id": "user", "values": ["7"]}));
    let urgent = label(json!({"type": 23, "id": 4, "custom_id": "urgent", "value": true}));
    // Discord sends a radio group nobody answered, with `null`; one that is
    // not there at all was not in the form.
    let form = json!({"custom_id": "typed", "components": [user, urgent]});
    let out = bot.submit_data(form).send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ This form is out of date. Please open it again.")
    );
    // Discord does not say what an empty select or upload sends: a missing
    // one still reads as empty.
    let severity = json!({"type": 21, "id": 2, "custom_id": "severity", "value": null});
    let form = json!({"custom_id": "typed", "components": [user, label(severity), urgent]});
    let out = bot.submit_data(form).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("7 None 0 true 0"));
}

#[derive(Debug, PartialEq, rda::Modal)]
#[modal(title = "Penalty")]
struct Penalty {
    #[input(label = "Points", min = 1, max = 100, placeholder = "1 to 100")]
    points: u32,
    #[input(label = "How long", min = mins(1), max = hours(48))]
    lasts: Option<Duration>,
    #[input(label = "Factor", max = 1.5)]
    factor: Option<f64>,
}

#[rda::modal("penalty")]
async fn penalty_sent(ctx: ModalCtx, form: Penalty) -> rda::Result {
    ctx.reply(format!("{form:?}")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn numbers_and_durations_are_read_and_checked() {
    let bot = TestBot::new(|router| router.register_modal(penalty_sent));
    let send = async |points: &str, lasts: &str, factor: &str| {
        let fields = [("points", points), ("lasts", lasts), ("factor", factor)];
        let out = bot.submit("penalty", &fields).send().await;
        out.reply().unwrap().content().unwrap().to_owned()
    };
    assert_eq!(
        send(" 5 ", "1h 30m", "0.5").await,
        "Penalty { points: 5, lasts: Some(5400s), factor: Some(0.5) }"
    );
    assert_eq!(
        send("5", "", "").await,
        "Penalty { points: 5, lasts: None, factor: None }"
    );
    for (points, lasts, factor, message) in [
        (
            "many",
            "",
            "",
            "Points: `many` is not a non-negative integer",
        ),
        ("0", "", "", "`Points` must be at least 1."),
        ("101", "", "", "`Points` must be at most 100."),
        ("5", "10", "", "`How long` is not a duration such as"),
        ("5", "3d", "", "`How long` must be at most 2d."),
        ("5", "30s", "", "`How long` must be at least 1m."),
        ("5", "", "2", "`Factor` must be at most 1.5."),
    ] {
        let answer = send(points, lasts, factor).await;
        assert!(answer.contains(message), "{message}: {answer}");
    }
}

#[test]
fn a_filled_in_form_shows_what_its_fields_read() {
    let form = Penalty {
        points: 7,
        lasts: Some(Duration::from_secs(93_784)),
        factor: None,
    };
    let form = ModalInteractionCallbackRequest::from(form.prefilled(penalty_sent::id()));
    let form = serde_json::to_value(form).unwrap();
    let input = |index: usize| form["data"]["components"][index]["component"].clone();
    assert_eq!(input(0)["value"], "7");
    assert_eq!(input(0)["placeholder"], "1 to 100");
    assert_eq!(input(1)["value"], "1d2h3m4s");
    assert_eq!(input(1)["placeholder"], "1h30m");
    assert_eq!(input(1)["required"], false);
    assert!(input(2).get("value").is_none());
}

#[derive(rda::Choice, Debug, PartialEq)]
enum Day {
    Monday,
    Friday,
    Sunday,
}

#[derive(rda::Choice, Debug, PartialEq)]
enum Letter {
    A,
    B,
    C,
    D,
    E,
    F,
    G,
    H,
    I,
    J,
    K,
}

#[derive(Debug, rda::Modal)]
#[modal(title = "Event")]
struct Planned {
    #[input(label = "Starts")]
    starts: Timestamp,
    #[input(label = "Announced in")]
    message: Option<MessageLink>,
    #[input(label = "Invite")]
    invite: Option<InviteCode>,
    #[input(label = "Days")]
    days: Vec<Day>,
    #[input(label = "Letters")]
    letters: Vec<Letter>,
}

#[rda::modal("planned")]
async fn planned_sent(ctx: ModalCtx, form: Planned) -> rda::Result {
    ctx.reply(format!(
        "{} {:?} {:?} {:?} {:?}",
        form.starts,
        form.message.map(|link| link.message_id().get()),
        form.invite.map(|code| code.to_string()),
        form.days,
        form.letters,
    ))
    .await?;
    Ok(())
}

#[derive(Debug, rda::Modal)]
#[modal(title = "Emoji")]
struct OwnEmoji {
    #[input(label = "Emoji")]
    emoji: EmojiId,
}

#[rda::modal("own-emoji")]
async fn own_emoji_sent(ctx: ModalCtx, form: OwnEmoji) -> rda::Result {
    ctx.reply(form.emoji.to_string()).await?;
    Ok(())
}

#[test]
fn several_choices_are_checkboxes_or_a_menu() {
    let form = Planned {
        starts: Timestamp::from_unix_secs(1_766_700_000).unwrap(),
        message: None,
        invite: None,
        days: vec![Day::Friday],
        letters: vec![Letter::B, Letter::K],
    };
    let form = form.prefilled(planned_sent::id());
    form.validate().unwrap();
    let form = serde_json::to_value(ModalInteractionCallbackRequest::from(form)).unwrap();
    let input = |index: usize| form["data"]["components"][index]["component"].clone();
    assert_eq!(input(0)["type"], 4);
    assert!(
        input(0)["value"]
            .as_str()
            .unwrap()
            .starts_with("2025-12-25T")
    );
    let days = input(3);
    assert_eq!(
        (&days["type"], &days["min_values"]),
        (&json!(22), &json!(0))
    );
    assert_eq!(days["required"], false);
    let chosen = |input: &serde_json::Value| -> Vec<bool> {
        let options = input["options"].as_array().unwrap();
        options
            .iter()
            .map(|option| option["default"] == true)
            .collect()
    };
    assert_eq!(chosen(&days), [false, true, false]);
    let letters = input(4);
    assert_eq!(
        (&letters["type"], &letters["max_values"]),
        (&json!(3), &json!(11))
    );
    assert_eq!(chosen(&letters).iter().filter(|on| **on).count(), 2);
}

#[tokio::test(start_paused = true)]
async fn times_links_and_several_choices_are_read() {
    let bot = TestBot::new(|router| {
        router
            .register_modal(planned_sent)
            .register_modal(own_emoji_sent)
    });
    let submit = |starts: &str, message: &str, days: serde_json::Value| {
        let label = |component: serde_json::Value| json!({"type": 18, "component": component});
        json!({"custom_id": "planned", "components": [
            label(json!({"type": 4, "id": 1, "custom_id": "starts", "value": starts})),
            label(json!({"type": 4, "id": 2, "custom_id": "message", "value": message})),
            label(json!({"type": 4, "id": 3, "custom_id": "invite", "value": "discord.gg/abc"})),
            label(json!({"type": 22, "id": 4, "custom_id": "days", "values": days})),
            label(json!({"type": 3, "id": 5, "custom_id": "letters", "values": ["k"]})),
        ]})
    };
    let link =
        "https://discord.com/channels/81384788765712384/80351110224678912/1100000000000000003";
    // `someday` is a choice of an earlier version of the bot.
    let days = json!(["sunday", "someday", "monday"]);
    let out = bot
        .submit_data(submit("<t:1766700000>", link, days))
        .send()
        .await;
    let answer = out.reply().unwrap().content().unwrap().to_owned();
    assert!(
        answer.ends_with(r#" Some(1100000000000000003) Some("abc") [Sunday, Monday] [K]"#),
        "{answer}"
    );
    for (starts, message, error) in [
        ("tomorrow", "", "`Starts` is not a time such as"),
        (
            "<t:1>",
            "here",
            "`Announced in` is not a message link such as",
        ),
    ] {
        let out = bot
            .submit_data(submit(starts, message, json!([])))
            .send()
            .await;
        let answer = out.reply().unwrap().content().unwrap().to_owned();
        assert!(answer.contains(error), "{answer}");
    }
    let out = bot
        .submit("own-emoji", &[("emoji", "<:party:41771983429993937>")])
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("41771983429993937"));
    let out = bot.submit("own-emoji", &[("emoji", "🎉")]).send().await;
    let answer = out.reply().unwrap().content().unwrap().to_owned();
    assert!(answer.contains("is not a server's own emoji"), "{answer}");
}

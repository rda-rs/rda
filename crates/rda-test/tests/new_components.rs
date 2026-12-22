//! Overflow menus and color pickers, from the builder to the handler.

#![cfg(feature = "gateway")]

use rda::builders::component::{MenuItem, OverflowMenu};
use rda::builders::modal::{ColorPicker, Modal};
use rda::interaction::modal::ModalCtx;
use rda::prelude::*;
use rda_test::bot::TestBot;
use serde_json::json;

/// Shows the actions for a case
#[rda::command]
async fn case(ctx: Ctx) -> Result {
    let menu = OverflowMenu::new([MenuItem::danger("Ban", case_action::id(7))])
        .group("More", [MenuItem::link("Rules", "https://example.com")]);
    ctx.reply(Reply::new().component(Component::row([menu])))
        .await?;
    Ok(())
}

#[rda::component("case:{number}")]
async fn case_action(ctx: Ctx, number: u64) -> Result {
    ctx.reply(format!("Banned: {number}")).await?;
    Ok(())
}

#[rda::modal("team")]
async fn team_sent(ctx: ModalCtx) -> Result {
    ctx.reply(format!(
        "{:?} {:?} {:?}",
        ctx.color("accent"),
        ctx.color("banner"),
        ctx.color("missing")
    ))
    .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn choosing_a_menu_item_reaches_the_component_handler() {
    let bot = TestBot::new(|router| router.register(case).register_component(case_action));
    let out = bot.slash("case").send().await;
    let reply = out.reply().unwrap().sent().unwrap();
    // discord: developers/resources/message.mdx, "Message Flags":
    // IS_COMPONENTS_V2 is 1 << 15; an overflow menu needs it.
    assert_ne!(reply.flags & (1 << 15), 0);
    let ban = reply.menu_item("Ban").unwrap().custom_id.clone().unwrap();
    assert_eq!(reply.custom_ids(), [ban.as_str()]);

    let out = bot.click(&ban, 5).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Banned: 7"));
}

#[tokio::test(start_paused = true)]
async fn a_chosen_color_is_read_from_the_submission() {
    let form = Modal::new("team", "Team")
        .label("Accent", ColorPicker::new("accent").initial(Color::BLURPLE))
        .label("Banner", ColorPicker::new("banner").optional());
    form.validate().unwrap();

    let bot = TestBot::new(|router| router.register_modal(team_sent));
    let label = |component: serde_json::Value| json!({"type": 18, "component": component});
    let out = bot
        .submit_data(json!({"custom_id": "team", "components": [
            label(json!({"type": 28, "id": 1, "custom_id": "accent", "value": 0x58_65F2})),
            label(json!({"type": 28, "id": 2, "custom_id": "banner", "value": null})),
        ]}))
        .send()
        .await;
    let expected = format!("{:?} None None", Some(Color::BLURPLE));
    assert_eq!(out.reply().unwrap().content(), Some(expected.as_str()));
}

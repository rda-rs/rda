//! Interactions with parts RDA cannot read still reach their handlers:
//! the unreadable parts are kept raw and counted.

#![cfg(feature = "gateway")]

use rda::interaction::component::{ComponentCtx, Selected};
use rda::interaction::ctx::Ctx;
use rda::interaction::modal::ModalCtx;
use rda_model::user::User;
use rda_test::bot::TestBot;
use serde_json::json;

/// Shows who someone is
#[rda::command]
async fn whois(ctx: Ctx, #[option(desc = "Who")] user: User) -> rda::Result {
    let resolved = ctx.interaction().unwrap().data().resolved().unwrap();
    let unparsed = resolved
        .messages
        .values()
        .filter(|entry| entry.is_unparsed())
        .count();
    ctx.reply(format!("{} unparsed={unparsed}", user.username))
        .await?;
    Ok(())
}

#[rda::modal("form")]
async fn form_sent(ctx: ModalCtx) -> rda::Result {
    let data = ctx.interaction().data();
    assert_eq!(ctx.data().is_some(), data.as_modal_submit().is_some());
    ctx.reply(format!("unparsed={}", data.unparsed_fields()))
        .await?;
    Ok(())
}

#[rda::component("pick")]
async fn picked(
    ctx: ComponentCtx,
    Selected(roles): Selected<rda_model::id::RoleId>,
) -> rda::Result {
    let data = ctx.data().unwrap();
    let unreadable = data
        .resolved
        .roles
        .values()
        .filter(|role| role.is_unparsed())
        .count();
    ctx.reply(format!("roles={} unreadable={unreadable}", roles.len()))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_select_with_an_unreadable_role_still_gives_its_values() {
    let bot = TestBot::new(|router| router.register_component(picked));
    let out = bot
        .select("pick", 1, &["7", "8"])
        .resolved("roles", 7, json!({"id": "7", "name": ["Mods"]}))
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("roles=2 unreadable=1"));
    assert_eq!(bot.stats().parse_partial, 1);
}

#[tokio::test(start_paused = true)]
async fn a_malformed_resolved_entry_is_kept_raw_and_the_handler_runs() {
    let bot = TestBot::new(|router| router.register(whois));
    let out = bot
        .slash("whois")
        .user_option("user", 7)
        // A message whose content is not a string.
        .resolved("messages", 99, json!({"id": "99", "content": 5}))
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("user-7 unparsed=1"));
    let stats = bot.stats();
    assert_eq!(stats.parse_partial, 1);
    assert_eq!(stats.handled, 1);

    let out = bot.slash("whois").user_option("user", 8).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("user-8 unparsed=0"));
    assert_eq!(
        bot.stats().parse_partial,
        1,
        "a clean interaction is not counted"
    );
}

#[tokio::test(start_paused = true)]
async fn a_modal_with_unreadable_components_still_routes() {
    let bot = TestBot::new(|router| router.register_modal(form_sent));
    let out = bot
        .submit_data(json!({"custom_id": "form", "components": "not a list"}))
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("unparsed=1"));
    assert_eq!(bot.stats().parse_partial, 1);

    let out = bot
        .submit_data(json!({"custom_id": "form", "components": [
            {"type": 18, "component": {"type": 4, "custom_id": "name", "value": ["Ada"]}}
        ]}))
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("unparsed=1"));
    assert_eq!(bot.stats().parse_partial, 2);
}

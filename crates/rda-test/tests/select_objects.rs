//! What a user picks from a menu or in a form, read as the objects Discord
//! sends along, and the shards a handler sees.

#![cfg(feature = "gateway")]

use rda::interaction::command::Command as _;
use rda::interaction::modal::Modal as _;
use rda::interaction::resolved::CategoryChannel;
use rda::prelude::*;
use rda_http::api::ModalInteractionCallbackRequest;
use rda_model::guild::GuildRole;
use rda_model::user::User;
use rda_test::bot::TestBot;
use rda_test::client::{TestClient, TestGuild};
use serde_json::{Value, json};

#[component("who")]
async fn who(ctx: ComponentCtx, chosen: Selected<Member>) -> Result {
    let names: Vec<_> = chosen
        .0
        .iter()
        .map(|member| member.user.username.as_str())
        .collect();
    let users: Vec<User> = ctx.values()?;
    ctx.reply(format!("{} of {}", names.join(", "), users.len()))
        .await?;
    Ok(())
}

#[component("which")]
async fn which(ctx: ComponentCtx, chosen: Selected<GuildRole>) -> Result {
    ctx.reply(chosen.0[0].name.to_string()).await?;
    Ok(())
}

fn picked(kind: u8, resolved: Value) -> impl FnOnce(&mut Value) {
    move |payload| {
        payload["data"]["component_type"] = json!(kind);
        payload["data"]["resolved"] = resolved;
    }
}

fn user(id: u64, name: &str) -> Value {
    json!({"id": id.to_string(), "username": name, "discriminator": "0"})
}

fn member() -> Value {
    json!({"roles": [], "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false,
        "flags": 0, "permissions": "0"})
}

#[tokio::test(start_paused = true)]
async fn a_menu_gives_the_objects_that_were_picked() {
    let bot = TestBot::new(|router| router.register_component(who).register_component(which));
    let resolved = json!({"users": {"7": user(7, "ada"), "8": user(8, "sam")},
        "members": {"7": member(), "8": member()}});
    let out = bot
        .select("who", 1, &["7", "8"])
        .guild(9)
        .edit(picked(5, resolved))
        .send()
        .await;
    out.assert_replied_with("ada, sam of 2");

    let role = json!({"id": "5", "name": "Mods", "color": 0, "hoist": false, "position": 1,
        "permissions": "0", "managed": false, "mentionable": false, "flags": 0,
        "colors": {"primary_color": 0}});
    let out = bot
        .select("which", 1, &["5"])
        .edit(picked(6, json!({"roles": {"5": role}})))
        .send()
        .await;
    out.assert_replied_with("Mods");
}

#[tokio::test(start_paused = true)]
async fn a_user_who_left_is_not_read_as_a_member() {
    let bot = TestBot::new(|router| router.register_component(who));
    let out = bot
        .select("who", 1, &["7"])
        .guild(9)
        .edit(picked(5, json!({"users": {"7": user(7, "ada")}})))
        .send()
        .await;
    let text = out.reply().unwrap().content().unwrap_or_default();
    assert!(!text.contains("ada"), "{text}");
}

#[derive(Debug, Modal)]
#[modal(title = "Setup")]
struct Setup {
    #[input(label = "Log channel", channel_types = [text, announcement])]
    log: ChannelId,
    #[input(label = "Tickets go to")]
    tickets: CategoryChannel,
}

#[rda::modal("setup")]
async fn setup(ctx: ModalCtx, form: Setup) -> Result {
    ctx.reply(format!("{} {}", form.log, form.tickets.id))
        .await?;
    Ok(())
}

#[test]
fn a_form_offers_only_the_kinds_of_channel_that_fit() {
    let form = Setup::form(setup::id());
    let form = serde_json::to_value(ModalInteractionCallbackRequest::from(form)).unwrap();
    let menus: Vec<&Value> = form["data"]["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|label| &label["component"]["channel_types"])
        .collect();
    assert_eq!(menus, [&json!([0, 5]), &json!([4])], "{form}");
}

/// Sets the place of new tickets
#[command]
async fn place(ctx: Ctx, #[option(desc = "Where")] category: CategoryChannel) -> Result {
    ctx.reply(category.id.to_string()).await?;
    Ok(())
}

#[test]
fn a_category_option_offers_categories() {
    let spec: Value = serde_json::from_str(&place.spec().normalized().to_json()).unwrap();
    assert_eq!(spec["options"][0]["channel_types"], json!([4]), "{spec}");
}

/// Shows the shards
#[command]
async fn status(ctx: Ctx) -> Result {
    let shards = ctx.shards();
    let numbers: Vec<_> = shards.iter().map(|shard| shard.id.number()).collect();
    ctx.reply(format!("{numbers:?} {}", shards[0].readiness))
        .await?;
    Ok(())
}

#[rda::test]
async fn a_command_sees_the_shards_it_runs_on() {
    let bot = TestClient::start_in([TestGuild::new(100)], |client| client.commands(status)).await;
    let out = bot.slash("status").guild(100).send().await;
    let text = out.reply().unwrap().content().unwrap().to_owned();
    assert!(text.starts_with("[0] "), "{text}");
    assert_eq!(bot.client().shards().len(), 1);
    bot.stop().await;
}

//! Views whose actions open forms, replace what they rendered before, or
//! close; and the message a click comes from.

#![cfg(feature = "gateway")]

use rda_model::interaction::InteractionCallbackType;
use std::sync::Arc;
use std::time::Duration;

use rda::interaction::view::{Ui, View};
use rda::prelude::*;
use rda_base::time::Wall;
use rda_http::route::Method;
use rda_rt::crypto::{CustomIdSigner, SigningKey};
use rda_rt::test::TestClock;
use rda_test::bot::{TestBot, TestOutcome};
use rda_test::mock::MockResponse;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Waits on the paused clock of the test.
async fn sleep(time: std::time::Duration) {
    use rda_base::time::Clock;
    rda_rt::tokio::RealClock::new().sleep(time).await;
}

const MESSAGE: u64 = 900;

#[derive(rda::Modal)]
#[modal(title = "Rename")]
struct Rename {
    #[input(label = "Name")]
    name: String,
}

#[derive(rda::Modal)]
#[modal(title = "Size")]
struct Size {
    #[input(label = "Size", max = 10)]
    size: u8,
}

#[derive(Serialize, Deserialize)]
struct Room {
    name: String,
    visits: u32,
}

impl View for Room {
    type Action = String;

    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("{}: {}", self.name, self.visits));
        ui.buttons([("Rename", "rename"), ("Visit", "visit"), ("Size", "size")]);
    }

    async fn on_action(&mut self, ctx: ComponentCtx, action: String) -> Result {
        match action.as_str() {
            "rename" => self.name = ctx.modal::<Rename>().await?.0.name,
            "size" => self.visits = ctx.modal::<Size>().await?.0.size.into(),
            _ => self.visits += 1,
        }
        Ok(())
    }
}

impl PersistentView for Room {
    const NAME: &'static str = "room";
}

fn hall() -> Room {
    Room {
        name: "Hall".to_owned(),
        visits: 0,
    }
}

/// A room whose state is kept in the store.
#[derive(Serialize, Deserialize)]
struct StoredRoom(Room);

impl View for StoredRoom {
    type Action = String;

    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("{}: {}", self.0.name, self.0.visits));
        ui.buttons([("Rename", "rename"), ("Visit", "visit"), ("Ask", "ask")]);
    }

    async fn on_action(&mut self, ctx: ComponentCtx, action: String) -> Result {
        match action.as_str() {
            "rename" => self.0.name = ctx.modal::<Rename>().await?.0.name,
            "ask" => drop(ctx.modal::<Rename>().await?),
            _ => self.0.visits += 1,
        }
        Ok(())
    }
}

impl PersistentView for StoredRoom {
    const NAME: &'static str = "stored-room";
    const STATE_IN_KV: bool = true;
}

/// Opens a room anyone may use
#[command]
async fn room(ctx: Ctx) -> Result {
    ctx.reply(ctx.views()?.open(hall(), None)?).await?;
    Ok(())
}

/// Opens a room that survives restarts
#[command]
async fn lasting_room(ctx: Ctx) -> Result {
    let reply = ctx.persistent_views()?.render(&hall(), None).await?;
    ctx.reply(reply).await?;
    Ok(())
}

/// Opens a room that is kept in the store
#[command]
async fn stored_room(ctx: Ctx) -> Result {
    ctx.reply_persistent_view(StoredRoom(hall()))
        .anyone()
        .await?;
    Ok(())
}

fn bot() -> TestBot {
    TestBot::new(|router| {
        let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
        let signer = CustomIdSigner::new(
            SigningKey::new('A', &[7; 32]).unwrap(),
            Arc::new(clock.clone()),
        );
        router
            .state(signer)
            .state(rda::store::Store::in_memory_with_clock(Arc::new(clock)))
            .view::<Room>()
            .view::<StoredRoom>()
            .register(stored_room)
            .register(room)
            .register(lasting_room)
    })
}

/// The custom ID of the button labeled `label` in the last message.
fn button(outcome: &TestOutcome, label: &str) -> String {
    let message = outcome.last_reply().and_then(|reply| reply.sent()).unwrap();
    message.button(label).unwrap().custom_id.clone().unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_closed_form_does_not_freeze_a_view() {
    let bot = bot();
    let opened = bot.slash("room").send().await;
    let (rename, visit) = (button(&opened, "Rename"), button(&opened, "Visit"));
    let form = bot.click(&rename, MESSAGE).answered().await;
    assert!(form.modal().is_some(), "{form:?}");

    // Another user is told at once instead of waiting for the form.
    sleep(Duration::from_secs(5)).await;
    let other = bot.click(&visit, MESSAGE).user(8).answered().await;
    let reply = other.reply().unwrap();
    assert!(reply.ephemeral());
    assert_eq!(
        reply.content(),
        Some("Someone else is filling in a form here. Try again in a moment.")
    );

    // The user closed the form, which Discord does not tell, and clicks on.
    let clicked = bot.click(&visit, MESSAGE).answered().await;
    assert_eq!(clicked.reply().unwrap().content(), Some("Hall: 1"));
}

#[tokio::test(start_paused = true)]
async fn a_form_on_a_persistent_view_holds_nobody_else_up() {
    for command in ["lasting_room", "stored_room"] {
        let bot = bot();
        let opened = bot.slash(command).send().await;
        let (rename, visit) = (button(&opened, "Rename"), button(&opened, "Visit"));
        let form = bot.click(&rename, MESSAGE).answered().await;
        assert!(form.modal().is_some(), "{command}: {form:?}");
        let other = bot.click(&visit, MESSAGE).user(8).answered().await;
        assert_eq!(
            other.reply().unwrap().content(),
            Some("Hall: 1"),
            "{command}"
        );
        // The user closed the form, which Discord does not tell, and clicks
        // on: on the message they saw, or on the state in the store.
        sleep(Duration::from_secs(5)).await;
        let own = bot.click(&visit, MESSAGE).answered().await;
        let expected = match command {
            "stored_room" => "Hall: 2",
            _ => "Hall: 1",
        };
        assert_eq!(own.reply().unwrap().content(), Some(expected), "{command}");
    }
}

/// The ID of the form in `outcome`.
fn form_id(outcome: &TestOutcome) -> String {
    let id = &outcome.modal().unwrap()["custom_id"];
    id.as_str().unwrap().to_owned()
}

/// The requests so far that carry `text`.
fn sent(bot: &TestBot, text: &str) -> usize {
    let calls = bot.discord().calls();
    calls
        .iter()
        .filter(|call| format!("{call:?}").contains(text))
        .count()
}

#[tokio::test(start_paused = true)]
async fn a_form_never_undoes_what_others_did_meanwhile() {
    let bot = bot();
    let opened = bot.slash("stored_room").send().await;
    let visit = button(&opened, "Visit");

    // Its action changes the state, which is another one by now.
    let form = bot
        .click(&button(&opened, "Rename"), MESSAGE)
        .answered()
        .await;
    for (user, text) in [(8, "Hall: 1"), (9, "Hall: 2")] {
        let other = bot.click(&visit, MESSAGE).user(user).answered().await;
        assert_eq!(other.reply().unwrap().content(), Some(text));
    }
    let sent_form = bot
        .submit(&form_id(&form), &[("name", "Kitchen")])
        .on_message(MESSAGE)
        .answered()
        .await;
    assert_eq!(
        sent_form.reply().unwrap().content(),
        Some("This menu changed in the meantime. Please try again.")
    );
    assert_eq!(sent(&bot, "Kitchen: 0"), 0);

    // Its action leaves the state alone: the message keeps what it shows.
    let form = bot.click(&button(&opened, "Ask"), MESSAGE).answered().await;
    let other = bot.click(&visit, MESSAGE).user(8).answered().await;
    assert_eq!(other.reply().unwrap().content(), Some("Hall: 3"));
    let shown = sent(&bot, "Hall: 2");
    bot.submit(&form_id(&form), &[("name", "Kitchen")])
        .on_message(MESSAGE)
        .answered()
        .await;
    sleep(Duration::from_secs(1)).await;
    assert_eq!(sent(&bot, "Hall: 2"), shown);
    assert_eq!(sent(&bot, "in the meantime"), 1);
    let last = bot.click(&visit, MESSAGE).answered().await;
    assert_eq!(last.reply().unwrap().content(), Some("Hall: 4"));
}

#[tokio::test(start_paused = true)]
async fn a_double_click_keeps_the_form() {
    let bot = bot();
    let opened = bot.slash("room").send().await;
    let rename = button(&opened, "Rename");
    let form = bot.click(&rename, MESSAGE).answered().await;
    let id = form.modal().unwrap()["custom_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let second = bot.click(&rename, MESSAGE).answered().await;
    assert_eq!(
        second.responses()[0].callback_type(),
        Some(InteractionCallbackType::DeferredUpdateMessage),
        "{second:?}"
    );
    assert!(second.modal().is_none());

    let sent = bot
        .submit(&id, &[("name", "Kitchen")])
        .on_message(MESSAGE)
        .answered()
        .await;
    assert!(!sent.responses().is_empty());
    sleep(Duration::from_secs(1)).await;
    let visit = button(&opened, "Visit");
    let clicked = bot.click(&visit, MESSAGE).answered().await;
    assert_eq!(clicked.reply().unwrap().content(), Some("Kitchen: 1"));
}

#[tokio::test(start_paused = true)]
async fn a_refused_value_is_told_once_where_it_was_sent() {
    let bot = bot();
    let opened = bot.slash("room").send().await;
    let click = bot.click(&button(&opened, "Size"), MESSAGE);
    let form = click.answered().await;
    let id = form.modal().unwrap()["custom_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let sent = bot
        .submit(&id, &[("size", "many")])
        .on_message(MESSAGE)
        .answered()
        .await;
    sleep(Duration::from_secs(5)).await;
    let text = sent.reply().unwrap().content().unwrap().to_owned();
    assert!(text.contains("many") || text.contains("number"), "{text}");
    let followups = bot
        .discord()
        .calls_to(Method::Post, "/webhooks/{webhook_id}/{webhook_token}");
    assert!(followups.is_empty(), "told twice: {followups:?}");
}

struct Shop {
    sold: bool,
}

#[view]
impl Shop {
    fn render(&self, ui: &mut Ui<Self>) {
        if self.sold {
            ui.embed(Embed::new().title("Sold out"));
        } else {
            ui.content("One hat left.");
            ui.button("Buy", Self::buy);
            ui.button("Close", Self::close);
            ui.button("Delete", Self::delete);
        }
    }

    #[action]
    async fn buy(&mut self, _ctx: ComponentCtx) -> Result {
        self.sold = true;
        Ok(())
    }

    #[action]
    async fn close(&mut self, ctx: ComponentCtx) -> Result {
        ctx.close_view()
    }

    #[action]
    async fn delete(&mut self, ctx: ComponentCtx) -> Result {
        ctx.defer_update().await?;
        Ok(())
    }
}

/// Opens the shop
#[command]
async fn shop(ctx: Ctx) -> Result {
    ctx.reply_view(Shop { sold: false }).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_render_replaces_the_one_before() {
    let bot = TestBot::new(|router| router.register(shop));
    let opened = bot.slash("shop").send().await;
    let bought = bot.click(&button(&opened, "Buy"), MESSAGE).send().await;
    let message = bought.reply().unwrap().message().unwrap();
    assert_eq!(message["content"], "", "the old text goes away: {message}");
    assert_eq!(message["components"], json!([]), "and the buttons");
    assert_eq!(message["embeds"][0]["title"], "Sold out");
}

#[tokio::test(start_paused = true)]
async fn an_action_closes_its_view() {
    let bot = TestBot::new(|router| router.register(shop));
    let opened = bot.slash("shop").send().await;
    let close = button(&opened, "Close");
    let closed = bot.click(&close, MESSAGE).send().await;
    let message = closed.reply().unwrap().message().unwrap();
    assert_eq!(message["content"], "One hat left.");
    for button in message["components"][0]["components"].as_array().unwrap() {
        assert_eq!(button["disabled"], true, "{button}");
    }
    let late = bot.click(&close, MESSAGE).send().await;
    assert_eq!(late.reply().unwrap().content(), Some("This menu expired."));
}

#[tokio::test(start_paused = true)]
async fn a_view_whose_message_is_gone_ends_quietly() {
    let bot = TestBot::new(|router| router.register(shop));
    let opened = bot.slash("shop").send().await;
    let delete = button(&opened, "Delete");
    bot.discord().respond_always(
        Method::Patch,
        "/webhooks/{webhook_id}/{webhook_token}/messages/@original",
        MockResponse::json(404, r#"{"message": "Unknown Message", "code": 10008}"#),
    );
    let clicked = bot.click(&delete, MESSAGE).send().await;
    // The edit that failed, but no note about it.
    assert!(
        clicked.replies().all(|reply| !reply.ephemeral()),
        "{clicked:?}"
    );
    let late = bot.click(&delete, MESSAGE).send().await;
    assert_eq!(late.reply().unwrap().content(), Some("This menu expired."));
}

/// The "Approve" button under a request
#[component("request:approve")]
async fn approve(ctx: ComponentCtx) -> Result {
    let message = ctx.message().ok_or_else(|| Error::internal("no message"))?;
    let title = message.embeds[0].title.clone().unwrap_or_default();
    ctx.update(format!("{title}: approved.")).await?;
    Ok(())
}

/// Takes the reason for turning a request down
#[modal("request:deny")]
async fn deny(ctx: ModalCtx, form: Rename) -> Result {
    let text = ctx.message().map(|message| message.content.to_string());
    ctx.reply(format!("{text:?} by {}", form.name)).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_handler_reads_the_message_that_was_clicked() {
    let bot = TestBot::new(|router| router.register_component(approve).register_modal(deny));
    let approved = bot
        .click("request:approve", MESSAGE)
        .message_fields(json!({"embeds": [{"title": "A new logo"}]}))
        .send()
        .await;
    assert_eq!(
        approved.reply().unwrap().content(),
        Some("A new logo: approved.")
    );
    let form = || bot.submit("request:deny", &[("name", "Ada")]);
    let denied = form()
        .message_fields(json!({"content": "Logo"}))
        .send()
        .await;
    assert_eq!(
        denied.reply().unwrap().content(),
        Some("Some(\"Logo\") by Ada")
    );
    let from_command = form().send().await;
    assert_eq!(from_command.reply().unwrap().content(), Some("None by Ada"));
}

/// Requests, one a page, each with a button of its own
#[command]
async fn requests(ctx: Ctx) -> Result {
    let page = |name: &str| {
        Reply::new()
            .content(format!("Request {name}"))
            .component(Component::row([Button::success(
                "Approve",
                "request:approve",
            )]))
    };
    ctx.paginate(vec![page("one"), page("two")]).await
}

#[tokio::test(start_paused = true)]
async fn the_end_of_a_pagination_keeps_what_a_page_wrote() {
    let bot = TestBot::new(|router| router.register(requests).register_component(approve));
    // The paginator needs the ID of its message, as Discord gives it.
    let message = json!({
        "id": MESSAGE.to_string(), "channel_id": "10", "content": "Request one",
        "author": {"id": "3", "username": "bot", "discriminator": "0"},
        "timestamp": "2026-01-01T00:00:00Z", "edited_timestamp": null, "tts": false,
        "mention_everyone": false, "mentions": [], "mention_roles": [], "attachments": [],
        "embeds": [], "pinned": false, "type": 0,
    });
    let created = json!({
        "interaction": {
            "id": "50", "type": 2, "activity_instance_id": null,
            "response_message_id": MESSAGE.to_string(), "response_message_loading": false,
            "response_message_ephemeral": false,
        },
        "resource": {"type": 4, "message": message},
    });
    bot.discord().respond(
        Method::Post,
        "/interactions/{interaction_id}/{interaction_token}/callback",
        MockResponse::json(200, created.to_string()),
    );
    let opened = bot.slash("requests").answered().await;
    let clicked = button(&opened, "Approve");
    let approved = bot
        .click(&clicked, MESSAGE)
        .message_fields(json!({"embeds": [{"title": "One"}]}))
        .answered()
        .await;
    assert_eq!(approved.reply().unwrap().content(), Some("One: approved."));
    sleep(Duration::from_secs(6 * 60)).await;
    let edits: Vec<_> = bot
        .discord()
        .calls()
        .into_iter()
        .filter(|call| call.method == Method::Patch && call.path_and_query.contains("@original"))
        .map(|call| serde_json::from_slice::<serde_json::Value>(&call.body).unwrap())
        .collect();
    assert_eq!(edits.len(), 1, "{edits:?}");
    assert_eq!(edits[0]["components"], json!([]));
    assert!(edits[0].get("content").is_none(), "{}", edits[0]);
}

struct Offer;

#[view(timeout = secs(30), disable_on_timeout)]
impl Offer {
    fn render(&self, ui: &mut Ui<Self>) {
        ui.content("Who wants it?").button("Me", Self::take);
    }

    #[action]
    async fn take(&mut self, ctx: ComponentCtx) -> Result {
        ctx.close_view()
    }
}

/// Offers something to everybody
#[command]
async fn offer(ctx: Ctx, followup: bool) -> Result {
    let shown = ctx.views()?.open(Offer, None)?;
    if followup {
        ctx.reply("Look:").await?;
        ctx.followup(shown).await?;
    } else {
        ctx.reply(shown).await?;
    }
    Ok(())
}

/// The View knows its message although nobody clicked it.
#[tokio::test(start_paused = true)]
async fn a_view_nobody_clicks_is_grayed_out_as_well() {
    let edited = async |followup: bool, route: &str| {
        let bot = TestBot::new(|router| router.register(offer));
        let opened = bot.slash("offer").option("followup", followup).send().await;
        assert!(opened.reply().is_some());
        assert!(bot.discord().calls_to(Method::Patch, route).is_empty());
        sleep(Duration::from_secs(40)).await;
        let edits = bot.discord().calls_to(Method::Patch, route);
        assert_eq!(edits.len(), 1, "{:?}", bot.discord().calls());
        let body = String::from_utf8(edits[0].body.to_vec()).unwrap();
        assert!(body.contains(r#""disabled":true"#), "{body}");
        assert!(body.contains("Who wants it?"), "{body}");
    };
    const MESSAGE: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/";
    edited(false, &format!("{MESSAGE}@original")).await;
    edited(true, &format!("{MESSAGE}{{message_id}}")).await;
}

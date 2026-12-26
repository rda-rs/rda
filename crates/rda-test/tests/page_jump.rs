//! Going to a page of a paginated message by its number.

#![cfg(feature = "gateway")]

use rda::interaction::prompt::Paginator;
use rda::prelude::*;
use rda_test::bot::{TestBot, TestOutcome};
use serde_json::Value;

const MESSAGE: u64 = 700;

/// Shows forty pages
#[command]
async fn book(ctx: Ctx) -> Result {
    ctx.paginate(Paginator::new((1..=40).map(|page| format!("Text {page}"))).jump())
        .await
}

/// The custom ID of the button in the middle, and its label.
fn indicator(shown: &Value) -> (String, String) {
    let button = &shown["components"][0]["components"][2];
    assert!(button.get("disabled").is_none(), "{button}");
    let text = |key: &str| button[key].as_str().unwrap().to_owned();
    (text("custom_id"), text("label"))
}

fn message(out: &TestOutcome) -> Value {
    out.last_reply().unwrap().message().unwrap().clone()
}

#[tokio::test(start_paused = true)]
async fn the_page_indicator_asks_for_a_number() {
    let bot = TestBot::new(|router| router.register(book));
    let shown = message(&bot.slash("book").answered().await);
    let (id, label) = indicator(&shown);
    assert_eq!(label, "Page 1 of 40");

    let asked = bot.click(&id, MESSAGE).answered().await;
    let form = asked.modal().unwrap();
    assert_eq!(form["title"], "Page 1 of 40");
    assert_eq!(form["components"][0]["label"], "Page number (1 to 40)");
    let form = form["custom_id"].as_str().unwrap().to_owned();

    let went = bot
        .submit(&form, &[("page", " 17 ")])
        .on_message(MESSAGE)
        .answered()
        .await;
    let shown = message(&went);
    assert_eq!(shown["content"], "Text 17");
    assert_eq!(indicator(&shown).1, "Page 17 of 40");

    // Not a number: a hint, and the page stays.
    let wrong = bot
        .submit(&form, &[("page", "x")])
        .on_message(MESSAGE)
        .answered()
        .await;
    let wrong = wrong.last_reply().unwrap();
    assert!(wrong.ephemeral());
    assert_eq!(wrong.content(), Some("Page number (1 to 40)"));

    // Past the end: the last page. The form works again and again.
    let last = bot
        .submit(&form, &[("page", "99")])
        .on_message(MESSAGE)
        .answered()
        .await;
    assert_eq!(message(&last)["content"], "Text 40");
}

//! Translations from Fluent sources: commands and replies.

use rda::client::Client;
use rda::i18n::Locales;
use rda::interaction::ctx::Ctx;
use rda_model::secret::Token;
use rda_test::bot::TestBot;

const EN: &str = "rolled = { $user } rolled { $number }.";
const DE: &str = "cmd-roll-name = wuerfeln
cmd-roll-desc = Wirf einen Wuerfel
cmd-roll-opt-sides-desc = Anzahl der Seiten
rolled = { $user } hat { $number } geworfen.";

fn locales() -> Locales {
    Locales::new("en-US")
        .unwrap()
        .add("en-US", EN)
        .unwrap()
        .add("de", DE)
        .unwrap()
}

/// Rolls a die
#[rda::command]
async fn roll(ctx: Ctx, #[option(desc = "Number of sides")] sides: Option<i64>) -> rda::Result {
    let number = sides.unwrap_or(6);
    ctx.reply(ctx.t(
        "rolled",
        &[("user", "Ana".into()), ("number", number.into())],
    ))
    .await?;
    Ok(())
}

#[test]
fn the_client_translates_its_commands() {
    let client = Client::builder(Token::new("test.token").unwrap())
        .commands(roll)
        .locales(locales())
        .build()
        .unwrap();
    let json = client.commands()[0].normalized();
    let json = json.as_value();
    assert_eq!(json["name"], "roll");
    assert_eq!(json["name_localizations"]["de"], "wuerfeln");
    assert_eq!(
        json["description_localizations"]["de"],
        "Wirf einen Wuerfel"
    );
    assert_eq!(
        json["options"][0]["description_localizations"]["de"],
        "Anzahl der Seiten"
    );
}

#[test]
fn a_translated_name_is_checked_like_the_default_one() {
    let bad = Locales::new("en-US")
        .unwrap()
        .add("fr", "cmd-roll-name = Lancer")
        .unwrap();
    let error = Client::builder(Token::new("test.token").unwrap())
        .commands(roll)
        .locales(bad)
        .build()
        .unwrap_err();
    assert!(error.to_string().contains("roll"), "{error}");
}

#[tokio::test(start_paused = true)]
async fn replies_follow_the_user_language() {
    let bot = TestBot::new(|router| router.state(locales()).register(roll));
    let german = bot
        .slash("roll")
        .option("sides", 20)
        .locale("de")
        .send()
        .await;
    assert_eq!(
        german.reply().unwrap().content(),
        Some("\u{2068}Ana\u{2069} hat \u{2068}20\u{2069} geworfen.")
    );
    let other = bot.slash("roll").locale("ja").send().await;
    assert_eq!(
        other.reply().unwrap().content(),
        Some("\u{2068}Ana\u{2069} rolled \u{2068}6\u{2069}.")
    );
}

//! Translations from Fluent sources: commands and replies.

use rda::client::Client;
use rda::i18n::Locales;
use rda::interaction::ctx::Ctx;
use rda_model::secret::Token;
use rda_test::bot::TestBot;

rda::i18n!("tests/locales");

fn locales() -> Locales {
    msg::locales().unwrap()
}

/// Rolls a die
#[rda::command]
async fn roll(ctx: Ctx, #[option(desc = "Number of sides")] sides: Option<i64>) -> rda::Result {
    let number = sides.unwrap_or(6);
    ctx.reply(ctx.t(msg::Rolled {
        user: "Ana",
        number,
    }))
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

#[tokio::test(start_paused = true)]
async fn run_time_keys_and_unit_messages_work_too() {
    /// Greets
    #[rda::command]
    async fn greet(ctx: Ctx) -> rda::Result {
        let typed = ctx.t(msg::Hello);
        assert_eq!(typed, ctx.t_key("hello", &[]));
        ctx.reply(typed).await?;
        Ok(())
    }
    let bot = TestBot::new(|router| router.state(locales()).register(greet));
    let outcome = bot.slash("greet").locale("de").send().await;
    assert_eq!(outcome.reply().unwrap().content(), Some("Hello!"));
}

/// Adds a song
#[rda::command]
async fn enqueue(_ctx: Ctx) -> rda::Result {
    rda::bail!(msg::QueueFull { count: 50 });
}

#[tokio::test(start_paused = true)]
async fn typed_user_errors_follow_the_user_language() {
    let bot = TestBot::new(|router| router.state(locales()).register(enqueue));
    let shown = |locale: &'static str| {
        let bot = &bot;
        async move {
            let out = bot.slash("enqueue").locale(locale).send().await;
            out.reply()
                .unwrap()
                .content()
                .unwrap()
                .replace(['\u{2068}', '\u{2069}'], "")
        }
    };
    assert_eq!(
        shown("de").await,
        "❌ Die Warteschlange hat schon 50 Lieder."
    );
    // No French translation: the client's default locale.
    assert_eq!(shown("fr").await, "❌ The queue already has 50 songs.");
}

#[test]
fn plain_text_still_works_in_bail() {
    fn check(full: bool) -> rda::Result<()> {
        rda::ensure!(!full, String::from("The queue is full."));
        rda::bail!("Not full");
    }
    assert_eq!(
        check(true).unwrap_err().user_message(),
        Some("The queue is full.")
    );
    let typed = rda::Error::user_t(msg::QueueFull { count: 2 });
    assert!(typed.is_user());
    assert_eq!(typed.user_message(), Some("queue-full"));
}

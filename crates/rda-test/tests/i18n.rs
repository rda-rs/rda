//! Translations from Fluent sources: commands and replies.

#![cfg(feature = "gateway")]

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
        Some("Ana hat 20 geworfen.")
    );
    let other = bot.slash("roll").locale("ja").send().await;
    assert_eq!(other.reply().unwrap().content(), Some("Ana rolled 6."));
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

#[tokio::test(start_paused = true)]
async fn guild_texts_follow_the_guild_language() {
    /// Announces
    #[rda::command]
    async fn announce(ctx: Ctx) -> rda::Result {
        let user = ctx.t(msg::Hello);
        let guild = ctx.t_guild(msg::Rolled {
            user: "Ana",
            number: 3,
        });
        ctx.reply(format!("{user} / {guild}")).await?;
        Ok(())
    }
    let bot = TestBot::new(|router| router.state(locales()).register(announce));
    let outcome = bot
        .slash("announce")
        .guild(41)
        .locale("ja")
        .guild_locale("de")
        .send()
        .await;
    let shown = |outcome: &rda_test::bot::TestOutcome| {
        let content = outcome.reply().unwrap().content().unwrap();
        content.replace(['\u{2068}', '\u{2069}'], "")
    };
    assert_eq!(shown(&outcome), "Hello! / Ana hat 3 geworfen.");
    // Without a guild locale: the client's default locale.
    let outcome = bot.slash("announce").locale("de").send().await;
    assert_eq!(shown(&outcome), "Hello! / Ana rolled 3.");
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

#[test]
fn a_folder_of_translations_is_read_at_start_up() {
    use rda::i18n::I18nError;

    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/locales");
    let read = Locales::from_dir(folder, "en-US").unwrap();
    let hello = |locale: &str| read.message(Some(&locale.into()), "hello", &[]);
    assert_eq!(hello("en-US"), "Hello!");
    assert_eq!(
        hello("de"),
        "Hello!",
        "what German lacks is said in English"
    );

    // The parent folder has test files next to a folder that is no locale.
    let wrong = concat!(env!("CARGO_MANIFEST_DIR"), "/tests");
    let error = Locales::from_dir(wrong, "en-US").unwrap_err();
    assert!(matches!(error, I18nError::UnknownLocale(_)), "{error}");
    let missing = Locales::from_dir("no-such-folder", "en-US").unwrap_err();
    assert!(matches!(missing, I18nError::Io { .. }), "{missing}");
}

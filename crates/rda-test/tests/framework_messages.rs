//! RDA's own texts (refusals, errors) in the user's language when the
//! client's translations define their `rda-` keys.

#![cfg(feature = "gateway")]

use rda::i18n::Locales;
use rda::interaction::ctx::Ctx;
use rda::texts;
use rda_model::permissions::Permissions;
use rda_test::bot::TestBot;

const GERMAN: &str = r#"
rda-missing-bot-permissions = { $count ->
    [one] Mir fehlt hier die Berechtigung { $permissions }.
   *[other] Mir fehlen hier die Berechtigungen { $permissions }.
}
rda-something-went-wrong = Etwas ist schiefgelaufen (Referenz { $reference }).
rda-not-available = Das ist gerade nicht verfuegbar.
"#;

fn locales() -> Locales {
    Locales::new("en-US").unwrap().add("de", GERMAN).unwrap()
}

/// Gives a member a role and pins the announcement
#[rda::command(bot_permissions = MANAGE_ROLES | PIN_MESSAGES)]
async fn promote(ctx: Ctx) -> rda::Result {
    ctx.reply("Promoted").await?;
    Ok(())
}

/// Always fails
#[rda::command]
async fn broken(_ctx: Ctx) -> rda::Result {
    Err(rda::Error::internal("the database is down"))
}

fn bot() -> TestBot {
    TestBot::new(|router| router.state(locales()).register(promote).register(broken))
}

/// Strips Fluent's direction isolation marks around variables.
fn plain(text: &str) -> String {
    text.replace(['\u{2068}', '\u{2069}'], "")
}

#[tokio::test(start_paused = true)]
async fn refusals_use_the_users_language() {
    let bot = bot();
    let out = bot
        .slash("promote")
        .guild(5)
        .locale("de")
        .app_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    assert_eq!(
        plain(out.reply().unwrap().content().unwrap()),
        "❌ Mir fehlen hier die Berechtigungen Manage Roles, Pin Messages."
    );

    let out = bot
        .slash("promote")
        .guild(5)
        .locale("de")
        .app_permissions(Permissions::SEND_MESSAGES | Permissions::MANAGE_ROLES)
        .send()
        .await;
    assert_eq!(
        plain(out.reply().unwrap().content().unwrap()),
        "❌ Mir fehlt hier die Berechtigung Pin Messages."
    );
}

#[tokio::test(start_paused = true)]
async fn errors_and_unknown_commands_use_the_users_language() {
    let bot = bot();
    let out = bot.slash("broken").locale("de").send().await;
    let text = plain(out.reply().unwrap().content().unwrap());
    assert!(
        text.starts_with("Etwas ist schiefgelaufen (Referenz "),
        "{text}"
    );

    let out = bot.slash("missing").locale("de").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("Das ist gerade nicht verfuegbar.")
    );
}

#[tokio::test(start_paused = true)]
async fn without_a_translation_the_english_text_is_shown() {
    let bot = bot();
    // Japanese has no translations, and the default locale lacks the key.
    let out = bot
        .slash("promote")
        .guild(5)
        .locale("ja")
        .app_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ I need the Manage Roles, Pin Messages permissions here to do that.")
    );

    // A client without translations shows RDA's built-in German to `de`
    // users and English to the rest.
    let plain_bot = TestBot::new(|router| router.register(promote));
    let out = plain_bot
        .slash("promote")
        .guild(5)
        .locale("de")
        .app_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ Mir fehlen hier die Berechtigungen Manage Roles, Pin Messages.")
    );
    let out = plain_bot
        .slash("promote")
        .guild(5)
        .locale("fr")
        .app_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    assert!(
        out.reply()
            .unwrap()
            .content()
            .unwrap()
            .starts_with("❌ I need")
    );
    assert_eq!(texts::COOLDOWN, "rda-cooldown");
}

/// Answers nothing
#[rda::command]
async fn quiet(_ctx: Ctx) -> rda::Result {
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_note_for_a_silent_handler_is_translated() {
    let bot = TestBot::new(|router| router.register(quiet));
    let german = bot.slash("quiet").locale("de").send().await;
    assert_eq!(
        german.reply().unwrap().content(),
        Some("Erledigt, aber es gab nichts anzuzeigen.")
    );
    let english = bot.slash("quiet").locale("fr").send().await;
    assert_eq!(
        english.reply().unwrap().content(),
        Some("Done, but there was nothing to show.")
    );
}

/// Starts a timer
#[rda::command]
async fn timer(ctx: Ctx, #[option(desc = "How long")] length: std::time::Duration) -> rda::Result {
    ctx.reply(format!("{} seconds", length.as_secs())).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn duration_options_parse_and_explain_mistakes() {
    let bot = TestBot::new(|router| router.register(timer));
    let out = bot.slash("timer").option("length", "1h 30m").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("5400 seconds"));

    let out = bot.slash("timer").option("length", "90").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ `length` is not a duration such as `10m`, `2h` or `1h30m`.")
    );
    assert!(out.reply().unwrap().ephemeral());

    let out = bot
        .slash("timer")
        .option("length", "soon")
        .locale("de")
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ `length` ist keine Dauer wie `10m`, `2h` oder `1h30m`.")
    );
}

/// Shows what the option types read
#[rda::command]
async fn read(
    ctx: Ctx,
    #[option(desc = "A time")] time: Option<rda::model::timestamp::Timestamp>,
    #[option(desc = "A color")] color: Option<rda::model::color::Color>,
    #[option(desc = "An invite")] invite: Option<rda::model::utils::args::InviteCode>,
    #[option(desc = "An emoji")] emoji: Option<rda::model::id::EmojiId>,
) -> rda::Result {
    let time = time.map(|time| time.as_unix_secs());
    let invite = invite.map(|invite| invite.as_str().to_owned());
    ctx.reply(format!("{time:?} {color:?} {invite:?} {emoji:?}"))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn times_colors_invites_and_emojis_are_options() {
    let bot = TestBot::new(|router| router.register(read));
    let ask = async |name: &str, text: &str, locale: &str| {
        let command = bot.slash("read").option(name, text).locale(locale);
        let out = command.send().await;
        out.reply().unwrap().content().unwrap().to_owned()
    };

    let time = ask("time", "<t:1766700000:R>", "en-US").await;
    assert!(time.starts_with("Some(1766700000) None"), "{time}");
    let color = ask("color", "#fff", "en-US").await;
    assert!(
        color.contains("16777215") || color.contains("FFFFFF"),
        "{color}"
    );
    let invite = ask("invite", "https://discord.gg/abc", "en-US").await;
    assert!(invite.contains(r#"Some("abc")"#), "{invite}");
    let emoji = ask("emoji", "<:a:392938283556143104>", "en-US").await;
    assert!(emoji.contains("392938283556143104"), "{emoji}");

    for (name, english, german) in [
        (
            "time",
            "`time` is not a time such as `<t:1766700000>`.",
            "`time` ist kein Zeitpunkt wie `<t:1766700000>`.",
        ),
        (
            "color",
            "`color` is not a color such as `#5865F2` or `blue`.",
            "`color` ist keine Farbe wie `#5865F2` oder `blue`.",
        ),
        (
            "invite",
            "`invite` is not an invite such as `https://discord.gg/abc`.",
            "`invite` ist keine Einladung wie `https://discord.gg/abc`.",
        ),
        (
            "emoji",
            "`emoji` is not a server's own emoji.",
            "`emoji` ist kein eigenes Emoji eines Servers.",
        ),
    ] {
        assert_eq!(ask(name, "a b", "en-US").await, format!("❌ {english}"));
        assert_eq!(ask(name, "a b", "de").await, format!("❌ {german}"));
    }
}

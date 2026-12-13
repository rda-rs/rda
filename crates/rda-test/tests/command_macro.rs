//! `#[rda::command]` end to end through `TestBot`.

use rda::interaction::Interaction;
use rda::interaction::command::Command;
use rda_http::builders::Reply;
use rda_test::bot::TestBot;

/// Rolls a die
///
/// Extra help that is not part of the description.
#[rda::command]
async fn roll(
    interaction: Interaction,
    #[option(desc = "Number of sides", min = 2, max = 100)] sides: Option<u8>,
) -> rda::Result {
    let sides = sides.unwrap_or(6);
    interaction
        .responder
        .reply(Reply::new().content(format!("d{sides}")))
        .await?;
    Ok(())
}

/// Bans a member
#[rda::command(name = "yasakla", guild_only)]
async fn ban(
    _interaction: Interaction,
    member: rda_model::id::UserId,
    #[option(desc = "Why", max_length = 512)] reason: Option<String>,
) -> rda::Result {
    rda::ensure!(reason.is_some(), "Give a reason for banning <@{member}>.");
    Ok(())
}

#[rda::command(user_menu = "Report user")]
async fn report(interaction: Interaction) -> rda::Result {
    interaction
        .responder
        .reply(Reply::new().content("Reported").ephemeral())
        .await?;
    Ok(())
}

#[test]
fn the_macro_builds_the_definition() {
    let spec = roll.spec();
    assert_eq!(spec.name(), "roll");
    assert_eq!(spec.validate(), Ok(()));
    let json = spec.normalized().to_json();
    assert!(json.contains(r#""description":"Rolls a die""#), "{json}");
    assert!(json.contains(r#""max_value":100,"min_value":2"#), "{json}");
    assert!(!json.contains(r#""required""#), "optional option: {json}");

    let ban_json = ban.spec().normalized().to_json();
    assert!(
        ban_json.contains(r#""name":"yasakla""#) && ban_json.contains(r#""contexts":[0]"#),
        "{ban_json}"
    );
    assert!(
        ban_json.contains(r#""max_length":512"#) && ban_json.contains(r#""required":true"#),
        "{ban_json}"
    );
    assert_eq!(report.spec().name(), "Report user");
}

#[tokio::test(start_paused = true)]
async fn macro_commands_run_with_typed_options() {
    let bot = TestBot::new(|router| router.register(roll).register(ban).register(report));
    let out = bot.slash("roll").option("sides", 20).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("d20"));
    let out = bot.slash("roll").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("d6"));
    let out = bot.slash("yasakla").option("member", "42").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ Give a reason for banning <@42>.")
    );
    // The original function is still callable.
    let _future = roll::run;
}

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
#[rda::command(name = "ban-member", guild_only)]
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
        ban_json.contains(r#""name":"ban-member""#) && ban_json.contains(r#""contexts":[0]"#),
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
    let out = bot.slash("ban-member").option("member", "42").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ Give a reason for banning <@42>.")
    );
    // The original function is still callable.
    let _future = roll::run;
}

#[derive(rda::Choice, Debug, PartialEq, Clone, Copy)]
enum Unit {
    Celsius,
    #[choice(name = "°F")]
    Fahrenheit,
    #[choice(name = "Kelvin", value = "k")]
    AbsoluteScale,
}

/// Converts a temperature
#[rda::command]
async fn convert(
    interaction: Interaction,
    #[option(desc = "Degrees")] degrees: f64,
    #[option(desc = "Target unit")] unit: Option<Unit>,
) -> rda::Result {
    let unit = unit.unwrap_or(Unit::Celsius);
    interaction
        .responder
        .reply(Reply::new().content(format!("{degrees} {}", unit.choice_name())))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn choice_enums_register_choices_and_parse_values() {
    let json = convert.spec().normalized().to_json();
    assert!(
        json.contains(r#"{"name":"°F","value":"fahrenheit"}"#),
        "{json}"
    );
    assert!(json.contains(r#"{"name":"Kelvin","value":"k"}"#), "{json}");
    assert_eq!(convert.spec().validate(), Ok(()));

    let bot = TestBot::new(|router| router.register(convert));
    let out = bot
        .slash("convert")
        .option("degrees", 1.5)
        .option("unit", "k")
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("1.5 Kelvin"));
    let out = bot.slash("convert").option("degrees", 2.5).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("2.5 Celsius"));
    let out = bot
        .slash("convert")
        .option("degrees", 2.5)
        .option("unit", "x")
        .send()
        .await;
    assert!(
        out.reply()
            .unwrap()
            .content()
            .unwrap()
            .starts_with("Something went wrong")
    );
}

const CITIES: [&str; 4] = ["Paris", "Parma", "Berlin", "Porto"];

async fn city_names(interaction: &Interaction, typed: String) -> Vec<String> {
    let country: Option<String> =
        rda::interaction::command::Options::of(interaction).partial("country");
    CITIES
        .iter()
        .filter(|city| city.to_lowercase().starts_with(&typed.to_lowercase()))
        .filter(|city| country.as_deref() != Some("de") || **city == "Berlin")
        .map(|city| (*city).to_owned())
        .collect()
}

/// Shows the weather
#[rda::command]
async fn weather(
    interaction: Interaction,
    #[option(desc = "City", autocomplete = city_names)] city: String,
    #[option(desc = "Country code")] country: Option<String>,
) -> rda::Result {
    let _ = country;
    interaction
        .responder
        .reply(Reply::new().content(format!("Sunny in {city}")))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn autocomplete_suggests_and_the_command_still_runs() {
    let json = weather.spec().normalized().to_json();
    assert!(json.contains(r#""autocomplete":true"#), "{json}");

    let bot = TestBot::new(|router| router.register(weather).register(roll));
    let out = bot
        .autocomplete("weather")
        .focused("city", "pa")
        .send()
        .await;
    let names: Vec<_> = out
        .suggestions()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(names, ["Paris", "Parma"]);

    let out = bot
        .autocomplete("weather")
        .option("country", "de")
        .focused("city", "")
        .send()
        .await;
    assert_eq!(
        out.suggestions().len(),
        1,
        "sibling options narrow the list"
    );

    // A command without completers answers with no suggestions.
    let out = bot.autocomplete("roll").focused("sides", "1").send().await;
    assert_eq!(out.responses().len(), 1);
    assert!(out.suggestions().is_empty());

    let out = bot.slash("weather").option("city", "Paris").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Sunny in Paris"));
}

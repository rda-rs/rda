//! `#[rda::command]` end to end through `TestBot`.

#![cfg(feature = "gateway")]

use rda::interaction::IncomingInteraction;
use rda::interaction::command::Command;
use rda_http::builders::Reply;
use rda_model::command::OptionKind;
use rda_model::interaction::InteractionCallbackType;
use rda_test::bot::TestBot;

/// Rolls a die
///
/// Extra help that is not part of the description.
#[rda::command]
async fn roll(
    interaction: IncomingInteraction,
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
    _interaction: IncomingInteraction,
    member: rda_model::id::UserId,
    #[option(desc = "Why", max_length = 512)] reason: Option<String>,
) -> rda::Result {
    rda::ensure!(reason.is_some(), "Give a reason for banning <@{member}>.");
    Ok(())
}

#[rda::command(user_menu = "Report user")]
async fn report(interaction: IncomingInteraction) -> rda::Result {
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
    interaction: IncomingInteraction,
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
    // The registered command and the code differ.
    assert_eq!(
        out.reply().unwrap().content(),
        Some("This command was changed. Please try again in a moment.")
    );
}

const CITIES: [&str; 4] = ["Paris", "Parma", "Berlin", "Porto"];

/// Paints the wall
#[rda::command]
async fn paint(
    ctx: rda::interaction::ctx::Ctx,
    #[option(choices = ["red", "dark blue"])] color: String,
    #[option(choices = [1, 2, 5])] coats: Option<u8>,
    #[option(choices = [0.5, 1], default = 1.0)] width: f64,
) -> rda::Result {
    let coats = coats.unwrap_or(1);
    ctx.reply(format!("{coats}x {color}, {width} wide")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn inline_choices_are_registered_and_checked() {
    let spec = paint.spec();
    assert_eq!(spec.validate(), Ok(()));
    let json = spec.normalized().to_json();
    for choice in [
        r#"{"name":"dark blue","value":"dark blue"}"#,
        r#"{"name":"5","value":5}"#,
        r#""name":"0.5","value":0.5"#,
    ] {
        assert!(json.contains(choice), "{choice}: {json}");
    }
    assert!(!json.contains("max_value"), "{json}");
    assert_eq!(json.matches(r#""required":true"#).count(), 1, "{json}");

    let bot = TestBot::new(|router| router.register(paint));
    let out = bot
        .slash("paint")
        .option("color", "dark blue")
        .option("coats", 5)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("5x dark blue, 1 wide"));
    let out = bot.slash("paint").option("color", "green").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("This command was changed. Please try again in a moment."),
        "a value of an older registration"
    );
}

async fn city_names(
    ctx: rda::interaction::autocomplete::AutocompleteCtx,
    typed: String,
) -> Vec<String> {
    assert_eq!(ctx.focused().raw, typed);
    let country: Option<String> = ctx.partial("country");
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
    interaction: IncomingInteraction,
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

#[derive(rda::Args)]
struct Location {
    /// City name
    #[option(autocomplete = city_names)]
    city: String,
    /// Two-letter country code
    #[option(max_length = 2)]
    country: Option<String>,
}

/// Shows the forecast
#[rda::command]
async fn forecast(
    interaction: IncomingInteraction,
    location: Location,
    #[option(desc = "Days ahead", min = 1, max = 7)] days: Option<i64>,
) -> rda::Result {
    let text = format!(
        "{} days in {} ({})",
        days.unwrap_or(1),
        location.city,
        location.country.as_deref().unwrap_or("any")
    );
    interaction
        .responder
        .reply(Reply::new().content(text))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn args_groups_flatten_into_the_command() {
    let spec = forecast.spec();
    assert_eq!(spec.validate(), Ok(()));
    let json = spec.normalized().to_json();
    let city = json.find(r#""name":"city""#).unwrap();
    let country = json.find(r#""name":"country""#).unwrap();
    let days = json.find(r#""name":"days""#).unwrap();
    assert!(
        city < country && country < days,
        "flattened in order: {json}"
    );
    assert!(json.contains(r#""description":"City name""#), "{json}");

    let bot = TestBot::new(|router| router.register(forecast));
    let out = bot
        .slash("forecast")
        .option("city", "Porto")
        .option("country", "pt")
        .option("days", 3)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("3 days in Porto (pt)"));

    let out = bot
        .autocomplete("forecast")
        .focused("city", "ber")
        .send()
        .await;
    let names: Vec<_> = out
        .suggestions()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(names, ["Berlin"], "the group's completer answers");
}

/// Manage tags
#[rda::group(subcommands(tag_add, tag_config), guild_only)]
pub struct tag;

/// Add a tag
#[rda::command(name = "add")]
async fn tag_add(
    interaction: IncomingInteraction,
    #[option(desc = "Tag name", autocomplete = tag_names)] name: String,
) -> rda::Result {
    interaction
        .responder
        .reply(Reply::new().content(format!("Added {name}")))
        .await?;
    Ok(())
}

async fn tag_names(
    _: rda::interaction::autocomplete::AutocompleteCtx,
    typed: String,
) -> Vec<String> {
    vec![format!("{typed}-1"), format!("{typed}-2")]
}

/// Tag settings
#[rda::group(name = "config", subcommands(tag_config_reset))]
pub struct tag_config;

/// Reset the settings
#[rda::command(name = "reset")]
async fn tag_config_reset(interaction: IncomingInteraction) -> rda::Result {
    interaction
        .responder
        .reply(Reply::new().content("Reset"))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn groups_nest_subcommands_and_route_down_the_path() {
    let spec = tag.spec();
    assert_eq!(spec.validate(), Ok(()));
    let json = spec.normalized().to_json();
    assert!(
        json.contains(r#""name":"add""#) && json.contains(r#""type":2"#),
        "{json}"
    );
    assert!(json.contains(r#""contexts":[0]"#), "{json}");

    let bot = TestBot::new(|router| router.register(tag));
    let out = bot
        .subcommand("tag", &["add"])
        .option("name", "faq")
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Added faq"));
    let out = bot.subcommand("tag", &["config", "reset"]).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Reset"));
    let out = bot.subcommand("tag", &["remove"]).send().await;
    assert!(
        out.reply()
            .unwrap()
            .content()
            .unwrap()
            .starts_with("This command was changed")
    );

    let out = bot
        .autocomplete_subcommand("tag", &["add"])
        .focused("name", "fa")
        .send()
        .await;
    let names: Vec<_> = out
        .suggestions()
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(names, ["fa-1", "fa-2"]);
}

struct Counter(std::sync::atomic::AtomicU64);

/// The guild of the user, or a user error in DMs.
struct InGuild(rda_model::id::GuildId);

impl rda::interaction::ctx::Extract for InGuild {
    async fn extract(ctx: &rda::interaction::ctx::Ctx) -> rda::Result<Self> {
        Ok(Self(ctx.guild_id()?))
    }
}

/// Counts uses
#[rda::command]
async fn count(
    ctx: rda::interaction::ctx::Ctx,
    rda::interaction::ctx::State(counter): rda::interaction::ctx::State<Counter>,
    guild: Option<InGuild>,
    #[option(desc = "How much to add")] step: Option<i64>,
) -> rda::Result {
    let step =
        u64::try_from(step.unwrap_or(1)).map_err(|_| rda::Error::user("Use a positive step."))?;
    let total = counter
        .0
        .fetch_add(step, std::sync::atomic::Ordering::Relaxed)
        + step;
    let place = if guild.is_some() { "server" } else { "DM" };
    ctx.reply(format!("{total} ({place}, by {})", ctx.user_id()))
        .await?;
    Ok(())
}

/// Server only
#[rda::command]
async fn server_only(ctx: rda::interaction::ctx::Ctx, guild: InGuild) -> rda::Result {
    ctx.reply(format!("Guild {}", guild.0)).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn ctx_and_extractors_fill_parameters() {
    let spec = count.spec();
    assert_eq!(spec.validate(), Ok(()));
    let json = spec.normalized().to_json();
    assert!(json.contains(r#""name":"step""#), "{json}");
    assert!(
        !json.contains("counter") && !json.contains("guild"),
        "extractors add no options: {json}"
    );

    let bot = TestBot::new(|router| {
        router
            .state(Counter(std::sync::atomic::AtomicU64::new(0)))
            .register(count)
            .register(server_only)
    });
    let out = bot.slash("count").option("step", 2).send().await;
    let first = out.reply().unwrap().content().unwrap().to_owned();
    assert!(first.starts_with("2 ("), "{first}");
    assert!(first.contains("DM"), "no guild by default: {first}");
    let out = bot.slash("count").user(42).guild(7).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("3 (server, by 42)"));

    let out = bot.slash("server_only").guild(7).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Guild 7"));
    let out = bot.slash("server_only").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ This only works in a server."),
        "a failed extractor's user error reaches the user"
    );
}

#[rda::component("vote:{poll}:{choice}")]
async fn vote(
    ctx: rda::interaction::component::ComponentCtx,
    rda::interaction::ctx::State(counter): rda::interaction::ctx::State<Counter>,
    poll: u64,
    choice: bool,
) -> rda::Result {
    counter.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let answer = if choice { "yes" } else { "no" };
    ctx.reply(format!("Voted {answer} in poll {poll}")).await?;
    Ok(())
}

#[rda::component("note:{user}:{text}", unbounded)]
async fn note(
    ctx: rda::interaction::component::ComponentCtx,
    user: rda_model::id::UserId,
    text: String,
) -> rda::Result {
    ctx.update(format!("{user}: {text}")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn components_route_by_template_and_parse_placeholders() {
    assert_eq!(vote::id(42, true).as_str(), "vote:42:1");
    let note_id = note::id(rda_model::id::UserId::new(9).unwrap(), "a:b".to_owned());
    assert_eq!(note_id.as_str(), "note:9:a:b");

    let bot = TestBot::new(|router| {
        router
            .state(Counter(std::sync::atomic::AtomicU64::new(0)))
            .register_component(vote)
            .register_component(note)
    });
    let out = bot.click(vote::id(42, false).as_str(), 100).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Voted no in poll 42"));

    let out = bot.click(note_id.as_str(), 100).send().await;
    assert_eq!(
        out.reply().unwrap().callback_type(),
        Some(InteractionCallbackType::UpdateMessage),
        "update edits the message"
    );
    assert_eq!(out.reply().unwrap().content(), Some("9: a:b"));

    // A button of another version of the bot.
    let out = bot.click("vote:42:maybe", 100).send().await;
    let told = out.reply().unwrap().content().unwrap();
    assert!(told.contains("This button is no longer valid."), "{told}");
}

#[rda::component("units")]
async fn pick_units(
    ctx: rda::interaction::component::ComponentCtx,
    rda::interaction::component::Selected(units): rda::interaction::component::Selected<Unit>,
) -> rda::Result {
    let names: Vec<_> = units.iter().map(Unit::choice_name).collect();
    ctx.reply(names.join(", ")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn selected_values_parse_into_choices() {
    assert_eq!("fahrenheit".parse::<Unit>().ok(), Some(Unit::Fahrenheit));
    assert_eq!(Unit::Celsius.choice_value(), "celsius");
    let bot = TestBot::new(|router| router.register_component(pick_units));
    let out = bot
        .select("units", 5, &["celsius", "fahrenheit"])
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Celsius, °F"));
    let out = bot.select("units", 5, &["kelvin"]).send().await;
    assert!(
        out.reply()
            .unwrap()
            .content()
            .unwrap()
            .starts_with("Something went wrong")
    );
}

#[derive(rda::Modal)]
#[modal(title = "Feedback")]
struct Feedback {
    #[input(label = "Subject", max_length = 100)]
    subject: String,
    #[input(label = "Details", description = "Steps to reproduce", paragraph)]
    details: Option<String>,
}

#[rda::modal("feedback:{ticket}")]
async fn feedback_sent(
    ctx: rda::interaction::modal::ModalCtx,
    form: Feedback,
    ticket: u64,
) -> rda::Result {
    let details = form.details.as_deref().unwrap_or("none");
    ctx.reply(format!("#{ticket}: {} ({details})", form.subject))
        .await?;
    Ok(())
}

/// Sends feedback
#[rda::command]
async fn feedback(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    use rda::interaction::modal::Modal as _;
    ctx.show_modal(Feedback::form(feedback_sent::id(7))).await
}

#[tokio::test(start_paused = true)]
async fn modals_open_and_route_submissions_into_the_form() {
    let bot = TestBot::new(|router| router.register(feedback).register_modal(feedback_sent));
    let out = bot.slash("feedback").send().await;
    let modal = out.modal().expect("a modal").to_string();
    assert!(modal.contains(r#""custom_id":"feedback:7""#), "{modal}");
    assert!(modal.contains(r#""title":"Feedback""#), "{modal}");
    assert!(
        modal.contains(r#""custom_id":"subject""#) && modal.contains(r#""max_length":100"#),
        "{modal}"
    );

    let out = bot
        .submit("feedback:7", &[("subject", "Crash"), ("details", "")])
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("#7: Crash (none)"));
    let out = bot
        .submit(
            "feedback:7",
            &[("subject", "Typo"), ("details", "On page 2")],
        )
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("#7: Typo (On page 2)"));
}

/// Removes a member
#[rda::command(
    name = "kick-member",
    default_permissions = KICK_MEMBERS | BAN_MEMBERS,
    contexts = [guild, private_channel],
    install = [guild, user]
)]
async fn kick_member(interaction: IncomingInteraction) -> rda::Result {
    let _ = interaction;
    Ok(())
}

/// Server settings
#[rda::group(subcommands(tag_config_reset), default_permissions = admins_only)]
pub struct settings;

#[test]
fn top_level_keys_reach_the_definition() {
    let json = kick_member.spec().normalized().to_json();
    assert!(
        json.contains(r#""default_member_permissions":"6""#),
        "{json}"
    );
    assert!(json.contains(r#""contexts":[0,2]"#), "{json}");
    assert!(json.contains(r#""integration_types":[0,1]"#), "{json}");
    let json = settings.spec().normalized().to_json();
    assert!(
        json.contains(r#""default_member_permissions":"0""#),
        "{json}"
    );
}

async fn in_guild(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.guild_id().map(|_| ())
}

async fn not_user_13(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    if ctx.user_id().get() == 13 {
        return Err(rda::Error::user("You are not allowed to do that."));
    }
    Ok(())
}

/// Checked command
#[rda::command(check = in_guild, check = not_user_13)]
async fn checked(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Allowed").await?;
    Ok(())
}

/// Checked group
#[rda::group(subcommands(tag_config_reset), check = not_user_13)]
pub struct guarded;

#[tokio::test(start_paused = true)]
async fn checks_run_before_commands_and_groups() {
    let bot = TestBot::new(|router| router.register(checked).register(guarded));
    let out = bot.slash("checked").guild(1).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Allowed"));
    let out = bot.slash("checked").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ This only works in a server.")
    );
    let out = bot.slash("checked").guild(1).user(13).send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ You are not allowed to do that.")
    );

    let out = bot.subcommand("guarded", &["reset"]).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Reset"));
    let out = bot.subcommand("guarded", &["reset"]).user(13).send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ You are not allowed to do that.")
    );
}

async fn wait_five_seconds() {
    use rda_base::time::Clock as _;
    rda_rt::tokio::RealClock::new()
        .sleep(std::time::Duration::from_secs(5))
        .await;
}

/// Answers slowly
#[rda::command]
async fn slow(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    wait_five_seconds().await;
    ctx.reply("Done").await?;
    Ok(())
}

/// Answers slowly, never deferred
#[rda::command(defer = off)]
async fn patient(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    wait_five_seconds().await;
    ctx.reply("Done").await?;
    Ok(())
}

/// Answers only the user
#[rda::command(ephemeral)]
async fn secret(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Only you see this").await?;
    ctx.followup("And this").await?;
    Ok(())
}

/// Answers only the user, slowly
#[rda::command(name = "secret-slow", ephemeral)]
async fn secret_slow(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    wait_five_seconds().await;
    ctx.reply("Only you see this").await?;
    Ok(())
}

/// Shows the settings
#[rda::command(name = "show")]
async fn settings_show(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Settings").await?;
    Ok(())
}

/// Server settings
#[rda::group(subcommands(settings_show), ephemeral)]
pub struct preferences;

#[tokio::test(start_paused = true)]
async fn defer_and_ephemeral_keys_shape_the_answer() {
    let bot = TestBot::new(|router| {
        router
            .register(slow)
            .register(patient)
            .register(secret)
            .register(secret_slow)
            .register(preferences)
    });
    let out = bot.slash("slow").send().await;
    assert!(out.deferred(), "a slow command is deferred");
    assert!(!out.responses()[0].body["data"]["flags"].is_u64());

    let out = bot.slash("patient").send().await;
    assert!(!out.deferred(), "`defer = off` is never deferred");
    assert_eq!(out.reply().unwrap().content(), Some("Done"));

    let out = bot.slash("secret").send().await;
    let replies: Vec<_> = out.replies().collect();
    assert!(replies.iter().all(|reply| reply.ephemeral()), "{replies:?}");
    assert_eq!(replies.len(), 2);

    let out = bot.slash("secret-slow").send().await;
    assert!(out.deferred());
    assert_eq!(
        out.responses()[0].body["data"]["flags"],
        64,
        "the placeholder is ephemeral"
    );

    let out = bot.subcommand("preferences", &["show"]).send().await;
    assert!(out.reply().unwrap().ephemeral(), "inherited from the group");
}

/// Rolls once per minute
#[rda::command(cooldown = per_user(mins(1)))]
async fn daily(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Rolled").await?;
    Ok(())
}

/// Gives nothing the first time
#[rda::command(cooldown = per_user(mins(1)).uses(2).shared())]
async fn claim(ctx: rda::interaction::ctx::Ctx, empty: bool) -> rda::Result {
    if empty {
        ctx.reset_cooldowns().await?;
    }
    ctx.reply("Claimed").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_command_gives_a_use_back() {
    let clock = rda_rt::test::TestClock::new(rda_base::time::Wall::from_unix_millis(0));
    let store = rda::store::Store::in_memory_with_clock(std::sync::Arc::new(clock));
    // Counted in the store, then in the process.
    for store in [Some(store), None] {
        let bot = TestBot::new(|router| {
            let router = router.register(claim);
            match store.clone() {
                Some(store) => router.state(store),
                None => router,
            }
        });
        for (empty, answer) in [
            (false, "Claimed"),
            (true, "Claimed"),
            (false, "Claimed"),
            (false, "Claimed"),
            (true, "Slow down"),
        ] {
            let out = bot.slash("claim").option("empty", empty).send().await;
            let content = out.reply().unwrap().content().unwrap().to_owned();
            assert!(content.contains(answer), "{content}");
        }
    }
}

/// Busy server command
#[rda::command(cooldown = per_guild(secs(10)).uses(2), check = in_guild)]
async fn busy(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Busy").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cooldowns_reject_early_uses_after_checks() {
    let bot = TestBot::new(|router| router.register(daily).register(busy));
    let out = bot.slash("daily").user(1).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Rolled"));
    let out = bot.slash("daily").user(1).send().await;
    let reply = out.reply().unwrap();
    assert_eq!(
        reply.content(),
        Some("❌ Slow down! You can use this again in 60 seconds.")
    );
    assert!(reply.ephemeral());
    let out = bot.slash("daily").user(2).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Rolled"), "per user");

    // A use the check rejects (outside a server) costs nothing.
    let out = bot.slash("busy").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ This only works in a server.")
    );
    for user in [1, 2] {
        let out = bot.slash("busy").guild(9).user(user).send().await;
        assert_eq!(out.reply().unwrap().content(), Some("Busy"));
    }
    let out = bot.slash("busy").guild(9).user(3).send().await;
    assert!(
        out.reply()
            .unwrap()
            .content()
            .unwrap()
            .contains("Slow down")
    );
}

/// Asks a question, twice a minute per user and three times per server
#[rda::command(
    cooldown = per_user(mins(1)).uses(2),
    cooldown = per_guild(mins(10)).uses(3)
)]
async fn quiz(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Asked").await?;
    Ok(())
}

/// Draws a card, counted in the store
#[rda::command(
    cooldown = per_user(secs(10)).shared(),
    cooldown = per_user(mins(1)).uses(2).shared()
)]
async fn card(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Drawn").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_use_must_be_within_every_cooldown() {
    let bot = TestBot::new(|router| router.register(quiz));
    let ask = async |user: u64| {
        let out = bot.slash("quiz").guild(9).user(user).send().await;
        out.reply().unwrap().content().unwrap().to_owned()
    };
    for _ in 0..2 {
        assert_eq!(ask(1).await, "Asked");
    }
    // Refused by the first cooldown, so the server keeps its third use.
    for _ in 0..3 {
        let refused = ask(1).await;
        assert!(refused.contains("30 seconds"), "{refused}");
    }
    assert_eq!(ask(2).await, "Asked");
    // Refused by the second one, whose wait is the longer one.
    let refused = ask(1).await;
    assert!(refused.contains("4 minutes"), "{refused}");
    // User 3 lost nothing by being refused for the server's sake.
    let refused = ask(3).await;
    assert!(refused.contains("4 minutes"), "{refused}");
    let other = bot.slash("quiz").guild(10).user(3).send().await;
    assert_eq!(other.reply().unwrap().content(), Some("Asked"));
    let other = bot.slash("quiz").guild(10).user(3).send().await;
    assert_eq!(other.reply().unwrap().content(), Some("Asked"));
}

#[tokio::test(start_paused = true)]
async fn shared_cooldowns_of_one_command_are_counted_apart() {
    use std::sync::Arc;

    use rda_base::time::{Wall, secs};
    use rda_rt::test::TestClock;

    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let store = rda::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let bot = TestBot::new(|router| router.register(card).state(store.clone()));
    let answer = async || {
        let out = bot.slash("card").user(1).send().await;
        out.reply().unwrap().content().unwrap().to_owned()
    };
    assert_eq!(answer().await, "Drawn");
    let refused = answer().await;
    assert!(refused.contains("10 seconds"), "{refused}");
    clock.advance(secs(10)).await;
    assert_eq!(answer().await, "Drawn");
    clock.advance(secs(10)).await;
    let refused = answer().await;
    assert!(refused.contains("10 seconds"), "{refused}");
    clock.advance(secs(10)).await;
    assert_eq!(answer().await, "Drawn");
}

/// User 1 pays, user 3 has no limit, user 4 cannot be looked up.
async fn by_user(
    ctx: rda::interaction::ctx::Ctx,
) -> rda::Result<rda::interaction::cooldown::CooldownLimit> {
    use rda::interaction::cooldown::CooldownLimit;
    Ok(match ctx.user_id().get() {
        1 => CooldownLimit::every(rda_base::time::secs(5)),
        3 => CooldownLimit::Exempt,
        4 => return Err(rda::Error::user("Try again later.")),
        _ => CooldownLimit::Usual,
    })
}

/// Draws a picture
#[rda::command(cooldown = per_user(secs(30)).limit_by(by_user).owners_exempt())]
async fn draw(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Drawn").await?;
    Ok(())
}

/// Draws a picture, counted in the store
#[rda::command(name = "draw-shared", cooldown = per_user(secs(30)).limit_by(by_user).shared())]
async fn draw_shared(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Drawn").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_cooldown_can_depend_on_the_user() {
    use std::sync::Arc;

    use rda::interaction::command::Owners;
    use rda_base::time::Wall;
    use rda_rt::test::TestClock;

    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let store = rda::store::Store::in_memory_with_clock(Arc::new(clock.clone()));
    let owner = rda_model::id::UserId::new(9).unwrap();
    let bot = TestBot::new(|router| {
        router
            .state(Owners::new([owner]))
            .state(store.clone())
            .register(draw)
            .register(draw_shared)
    });
    let content = async |command: &str, user: u64| {
        let out = bot.slash(command).user(user).send().await;
        out.reply()
            .and_then(|reply| reply.content().map(str::to_owned))
            .unwrap_or_default()
    };
    for command in ["draw", "draw-shared"] {
        for (user, wait) in [(1, "5 seconds"), (2, "30 seconds")] {
            assert_eq!(content(command, user).await, "Drawn");
            let again = content(command, user).await;
            assert!(again.contains(wait), "{command} {user}: {again}");
        }
        for _ in 0..3 {
            assert_eq!(content(command, 3).await, "Drawn");
        }
        assert!(content(command, 4).await.contains("Try again later."));
    }
    for _ in 0..3 {
        assert_eq!(content("draw", 9).await, "Drawn", "an owner");
    }
    assert_eq!(content("draw-shared", 9).await, "Drawn");
    let again = content("draw-shared", 9).await;
    assert!(again.contains("Slow down"), "owners count here: {again}");
}

/// Asks for feedback and waits for it
#[rda::command(name = "ask-feedback")]
async fn ask_feedback(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    let (form, ctx) = ctx
        .modal::<Feedback>()
        .form(|form| form.title("Your view").relabel("subject", "In short"))
        .timeout(rda_base::time::mins(1))
        .await?;
    ctx.reply(format!("Got “{}”", form.subject)).await?;
    Ok(())
}

/// The custom ID of the first modal the bot opened, once it has.
async fn opened_modal(bot: &TestBot) -> String {
    use rda_base::time::Clock as _;
    let clock = rda_rt::tokio::RealClock::new();
    loop {
        let opened = bot.discord().calls().into_iter().find_map(|call| {
            let body: serde_json::Value = serde_json::from_slice(&call.body).ok()?;
            (body["type"] == 9).then(|| body["data"]["custom_id"].as_str().unwrap().to_owned())
        });
        if let Some(custom_id) = opened {
            return custom_id;
        }
        clock.sleep(std::time::Duration::from_millis(10)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn a_command_can_await_its_modal() {
    let bot = TestBot::new(|router| router.register(ask_feedback));
    let submit = async {
        let custom_id = opened_modal(&bot).await;
        assert!(custom_id.starts_with("rda:modal:"), "{custom_id}");
        bot.submit(&custom_id, &[("subject", "Crash on start")])
            .deliver();
    };
    let (out, ()) = tokio::join!(bot.slash("ask-feedback").send(), submit);
    assert_eq!(
        out.responses()[0].callback_type(),
        Some(InteractionCallbackType::Modal)
    );
    let form = String::from_utf8_lossy(&bot.discord().calls()[0].body).into_owned();
    assert!(
        form.contains("Your view") && form.contains("In short"),
        "{form}"
    );
    assert_eq!(out.reply().unwrap().content(), Some("Got “Crash on start”"));

    // Closed without sending: the wait times out and nothing is shown.
    let bot = TestBot::new(|router| router.register(ask_feedback));
    let out = bot.slash("ask-feedback").send().await;
    assert_eq!(out.responses().len(), 1, "only the modal was sent");
}

async fn is_user_1(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    if ctx.user_id().get() != 1 {
        return Err(rda::Error::user("Only user 1 may do that."));
    }
    Ok(())
}

/// Either user 1 or anyone in a server who is not user 13
#[rda::command(check = any(is_user_1, all(in_guild, not_user_13)))]
async fn combined(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Allowed").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn check_combinators_pick_the_right_rejection() {
    let bot = TestBot::new(|router| router.register(combined));
    let content =
        |out: rda_test::bot::TestOutcome| out.reply().unwrap().content().unwrap().to_owned();
    assert_eq!(
        content(bot.slash("combined").user(1).send().await),
        "Allowed"
    );
    assert_eq!(
        content(bot.slash("combined").user(2).guild(5).send().await),
        "Allowed"
    );
    // `any` shows its last branch's rejection; `all` its first.
    assert_eq!(
        content(bot.slash("combined").user(2).send().await),
        "❌ This only works in a server."
    );
    assert_eq!(
        content(bot.slash("combined").user(13).guild(5).send().await),
        "❌ You are not allowed to do that."
    );
}

/// Runs one at a time per server
#[rda::command(concurrency = per_guild(1))]
async fn exclusive(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    wait_five_seconds().await;
    ctx.reply("Finished").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_full_concurrency_limit_rejects_the_second_use() {
    let bot = TestBot::new(|router| router.register(exclusive));
    // The first use takes the slot and keeps running.
    bot.slash("exclusive").guild(3).user(1).deliver();
    tokio::task::yield_now().await;
    let second = bot.slash("exclusive").guild(3).user(2).send().await;
    assert_eq!(
        second.reply().unwrap().content(),
        Some("❌ This is already running here. Try again when it finishes.")
    );
    wait_five_seconds().await;
    wait_five_seconds().await;
    let finished = bot
        .discord()
        .calls()
        .iter()
        .any(|call| String::from_utf8_lossy(&call.body).contains("Finished"));
    assert!(finished, "the first use ran to the end");
}

/// Edits a bug report
#[rda::command(name = "edit-report")]
async fn edit_report(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    let previous = Feedback {
        subject: "Crash on start".into(),
        details: None,
    };
    let (form, ctx) = ctx
        .modal::<Feedback>()
        .prefill(previous)
        .timeout(rda_base::time::mins(1))
        .await?;
    ctx.reply(format!("Now “{}”", form.subject)).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_modal_can_open_filled_in() {
    let bot = TestBot::new(|router| router.register(edit_report));
    // Nobody submits: only the opened form matters here.
    let out = bot.slash("edit-report").send().await;
    let form = &out.responses()[0].body["data"];
    let inputs: Vec<_> = form["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|label| label["component"].clone())
        .collect();
    assert_eq!(inputs[0]["value"], "Crash on start");
    assert!(inputs[1].get("value").is_none(), "empty values stay empty");
}

#[rda::command(user_menu = "Show name")]
async fn show_name(ctx: rda::interaction::ctx::Ctx, target: Target<User>) -> rda::Result {
    let id = ctx.target_id().map(|id| id.get());
    ctx.reply(format!("{} ({id:?})", target.username)).await?;
    Ok(())
}

#[rda::command(message_menu = "Count words")]
async fn count_words(ctx: rda::interaction::ctx::Ctx, target: Target<Message>) -> rda::Result {
    let words = target.content.split_whitespace().count();
    ctx.reply(format!("{words} words")).await?;
    Ok(())
}

use rda::interaction::ctx::Target;
use rda_model::message::Message;
use rda_model::user::User;

#[tokio::test]
async fn context_menus_read_their_target() {
    let bot = TestBot::new(|router| router.register(show_name).register(count_words));
    let out = bot.user_menu("Show name", 77).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("user-77 (Some(77))"));
    let out = bot
        .message_menu("Count words", 88, "one two three")
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("3 words"));
}

/// Open the game
#[rda::command(entry_point, name = "Launch")]
async fn launch(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.launch_activity().await?;
    Ok(())
}

#[tokio::test]
async fn an_entry_point_launches_the_activity() {
    use rda::interaction::command::Command;

    let spec = launch.spec();
    let value = spec.normalized();
    assert_eq!(value.kind().value(), 4);
    assert_eq!(value.name(), "Launch");
    assert_eq!(value.as_value()["description"], "Open the game");
    assert_eq!(value.as_value()["handler"], 1, "the app answers it");

    let bot = TestBot::new(|router| router.register(launch));
    let out = bot.entry_point("Launch").send().await;
    assert_eq!(out.responses().len(), 1);
    assert_eq!(
        out.responses()[0].callback_type(),
        Some(InteractionCallbackType::LaunchActivity)
    );
}

#[tokio::test]
async fn a_target_outside_its_menu_is_an_internal_error() {
    #[rda::command(user_menu = "Wrong kind")]
    async fn wrong_kind(ctx: rda::interaction::ctx::Ctx, target: Target<Message>) -> rda::Result {
        ctx.reply(target.content.to_string()).await?;
        Ok(())
    }
    let bot = TestBot::new(|router| router.register(wrong_kind));
    let out = bot.user_menu("Wrong kind", 77).send().await;
    let reply = out.reply().unwrap();
    assert!(reply.ephemeral(), "the default error answer is ephemeral");
    assert_ne!(reply.content(), Some(""));
}

/// Buys items
#[rda::command]
async fn buy(
    _interaction: IncomingInteraction,
    #[option(desc = "How many", min = 1)] amount: u8,
    #[option(desc = "A comment", min_length = 3)] comment: String,
) -> rda::Result {
    let _ = (amount, comment);
    Ok(())
}

#[test]
fn one_bound_keeps_the_other() {
    let json = buy.spec().normalized().to_json();
    assert!(json.contains(r#""max_value":255,"min_value":1"#), "{json}");
    assert!(json.contains(r#""min_length":3"#), "{json}");
    assert!(!json.contains(r#""max_length""#), "{json}");
}

/// How large a pizza is
#[derive(Clone, Copy, Debug, PartialEq, Eq, rda::Choice)]
#[choice(integer)]
enum Size {
    Small = 25,
    #[choice(name = "Family size")]
    Large = 40,
}

/// How spicy a dish is
#[derive(Clone, Copy, Debug, PartialEq, rda::Choice)]
#[choice(number)]
enum Heat {
    #[choice(value = 0.5)]
    Mild,
    #[choice(value = 2)]
    Hot,
}

#[derive(Clone, Copy, Debug, PartialEq, rda::Choice)]
enum Tone {
    Friendly,
    VeryFormal,
    #[choice(name = "Like a pirate", value = "ahoy")]
    Pirate,
}

#[test]
fn a_typed_choice_is_its_value_or_its_name_in_any_case() {
    use rda_model::utils::args::{ArgErrorKind, FromArg as _};

    for text in ["very_formal", "VERY_FORMAL", "VeryFormal", "veryformal"] {
        assert_eq!(Tone::from_arg(text), Ok(Tone::VeryFormal), "{text}");
    }
    assert_eq!(Tone::from_arg("like a Pirate"), Ok(Tone::Pirate));
    assert_eq!(
        Tone::from_arg("rude"),
        Err(ArgErrorKind::invalid(
            "one of `friendly`, `very_formal`, `ahoy`"
        ))
    );
    for text in ["40", "family size"] {
        assert_eq!(Size::from_arg(text), Ok(Size::Large), "{text}");
    }
    for text in ["2", "2.0", "hot"] {
        assert_eq!(Heat::from_arg(text), Ok(Heat::Hot), "{text}");
    }
    assert_eq!(
        Heat::from_arg("3"),
        Err(ArgErrorKind::invalid("one of `Mild`, `Hot`"))
    );
}

#[test]
fn a_choice_lists_itself_and_fits_in_a_custom_id() {
    use rda::interaction::component::IdSegment;
    use rda_http::builders::component::SelectOption;

    assert_eq!(
        Tone::CHOICES,
        [Tone::Friendly, Tone::VeryFormal, Tone::Pirate]
    );
    assert_eq!(
        Tone::select_options()[2],
        SelectOption::new("Like a pirate", "ahoy")
    );
    assert_eq!(Tone::MAX_LEN, "very_formal".len());
    for tone in Tone::CHOICES {
        let mut text = String::new();
        tone.write(&mut text);
        assert_eq!(text, tone.choice_value());
        assert_eq!(Tone::parse(&text), Some(*tone));
    }
    assert_eq!(
        Size::select_options()[1],
        SelectOption::new("Family size", "40")
    );
    assert_eq!("40".parse::<Size>().ok(), Some(Size::Large));
    assert_eq!(<Size as IdSegment>::parse("25"), Some(Size::Small));
}

/// Orders a pizza
#[rda::command]
async fn pizza(interaction: IncomingInteraction, size: Size, heat: Heat) -> rda::Result {
    interaction
        .responder
        .reply(Reply::new().content(format!(
            "{} cm, {}",
            size.choice_value(),
            heat.choice_value()
        )))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn integer_and_number_choices() {
    let json = pizza.spec().normalized().to_json();
    assert!(
        json.contains(r#""type":4"#) && json.contains(r#""type":10"#),
        "{json}"
    );
    assert!(
        json.contains(r#"{"name":"Family size","value":40}"#),
        "{json}"
    );
    assert!(json.contains(r#"{"name":"Mild","value":0.5}"#), "{json}");
    let bot = TestBot::new(|router| router.register(pizza));
    let out = bot
        .slash("pizza")
        .typed_option("size", OptionKind::Integer, 40)
        .typed_option("heat", OptionKind::Number, 2.0)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("40 cm, 2"));
    let unknown = bot
        .slash("pizza")
        .typed_option("size", OptionKind::Integer, 33)
        .typed_option("heat", OptionKind::Number, 0.5)
        .send()
        .await;
    assert!(
        unknown
            .reply()
            .unwrap()
            .content()
            .unwrap()
            .contains("This command was changed")
    );
}

/// Builds a report after a click; slow, and answered with a new message.
#[rda::component("report:{week}", defer = reply)]
async fn weekly_report(ctx: rda::interaction::ctx::Ctx, week: u32) -> rda::Result {
    let clock = std::sync::Arc::clone(ctx.http().clock());
    clock.sleep(std::time::Duration::from_secs(3)).await;
    ctx.reply(format!("Report for week {week}")).await?;
    Ok(())
}

/// Refreshes slowly, changing the clicked message.
#[rda::component("refresh-slow")]
async fn slow_refresh(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    let clock = std::sync::Arc::clone(ctx.http().clock());
    clock.sleep(std::time::Duration::from_secs(3)).await;
    let _ = ctx;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn defer_reply_opens_a_new_message_for_a_slow_click() {
    let bot = TestBot::new(|router| {
        router
            .register_component(weekly_report)
            .register_component(slow_refresh)
    });
    let out = bot.click("report:7", 77).send().await;
    assert_eq!(
        out.responses()[0].callback_type(),
        Some(InteractionCallbackType::DeferredChannelMessageWithSource),
        "deferred with a message"
    );
    let out = bot.click("refresh-slow", 77).send().await;
    assert_eq!(
        out.responses()[0].callback_type(),
        Some(InteractionCallbackType::DeferredUpdateMessage),
        "the default acknowledges"
    );
}

/// Spins once per minute, counted across processes
#[rda::command(cooldown = per_user(mins(1)).shared())]
async fn spin(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Spun").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn shared_cooldowns_hold_across_processes() {
    use std::sync::Arc;

    use rda::store::Store;
    use rda_base::time::{Wall, mins};
    use rda_rt::test::TestClock;

    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
    // Two processes of one bot, sharing the store.
    let one = TestBot::new(|router| router.register(spin).state(store.clone()));
    let two = TestBot::new(|router| router.register(spin).state(store.clone()));
    let content = |out: &rda_test::bot::TestOutcome| {
        out.reply()
            .and_then(|reply| reply.content().map(str::to_owned))
            .unwrap_or_default()
    };
    assert_eq!(content(&one.slash("spin").user(1).send().await), "Spun");
    let out = two.slash("spin").user(1).send().await;
    assert!(content(&out).contains("Slow down"), "{}", content(&out));
    assert_eq!(content(&two.slash("spin").user(2).send().await), "Spun");
    // The entry is named after the command and its type, and expires
    // with the cooldown.
    let key = format!(
        "rda:cooldown:spin/{}:u:1",
        std::any::type_name_of_val(&spin)
    );
    let entry = store.kv().get(&key).await.unwrap();
    assert!(entry.is_some());
    clock.advance(mins(1)).await;
    assert!(store.kv().get(&key).await.unwrap().is_none());
    assert_eq!(content(&two.slash("spin").user(1).send().await), "Spun");

    // Without a store the cooldown still holds in the process.
    let alone = TestBot::new(|router| router.register(spin));
    assert_eq!(content(&alone.slash("spin").user(1).send().await), "Spun");
    let out = alone.slash("spin").user(1).send().await;
    assert!(content(&out).contains("Slow down"), "{}", content(&out));
}

/// Shows information about the bot
#[rda::command(name = "info")]
async fn info_slash(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("About the bot").await?;
    Ok(())
}

#[rda::command(user_menu = "info")]
async fn info_user(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("About the member").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_slash_command_and_a_user_menu_share_a_name() {
    let bot = TestBot::new(|router| router.register(info_slash).register(info_user));
    let out = bot.slash("info").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("About the bot"));
    let out = bot.user_menu("info", 42).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("About the member"));
}

#[rda::command(user_menu = "spin", cooldown = per_user(mins(1)).shared())]
async fn spin_member(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Spun the member").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_user_menu_keeps_its_own_shared_cooldown() {
    use std::sync::Arc;

    use rda::store::Store;
    use rda_base::time::Wall;
    use rda_rt::test::TestClock;

    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let store = Store::in_memory_with_clock(Arc::new(clock));
    let bot = TestBot::new(|router| {
        router
            .register(spin)
            .register(spin_member)
            .state(store.clone())
    });
    let out = bot.slash("spin").user(1).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Spun"));
    // The slash command's use does not count against the menu entry.
    let out = bot.user_menu("spin", 42).user(1).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Spun the member"));
    let key = format!(
        "rda:cooldown:user/spin/{}:u:1",
        std::any::type_name_of_val(&spin_member)
    );
    let entry = store.kv().get(&key).await.unwrap();
    assert!(entry.is_some());
}

/// Claims the daily reward
#[rda::command(name = "claim", cooldown = per_user(mins(60)).shared())]
async fn daily_claim(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Claimed").await?;
    Ok(())
}

/// Shows the daily reward
#[rda::command(name = "info", cooldown = per_user(secs(5)).shared())]
async fn daily_info(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Info").await?;
    Ok(())
}

/// Daily rewards
#[rda::group(name = "daily", subcommands(daily_claim, daily_info), cooldown = per_user(secs(1)).shared())]
pub struct rewards;

#[tokio::test(start_paused = true)]
async fn a_group_and_its_subcommands_keep_their_own_shared_cooldowns() {
    use std::sync::Arc;

    use rda::store::Store;
    use rda_base::time::{Wall, secs};
    use rda_rt::test::TestClock;

    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let store = Store::in_memory_with_clock(Arc::new(clock.clone()));
    let bot = TestBot::new(|router| router.register(rewards).state(store.clone()));
    let content = |out: &rda_test::bot::TestOutcome| {
        out.reply()
            .and_then(|reply| reply.content().map(str::to_owned))
            .unwrap_or_default()
    };
    assert_eq!(
        content(&bot.subcommand("daily", &["claim"]).user(1).send().await),
        "Claimed"
    );
    clock.advance(secs(2)).await;
    // The hour-long cooldown of `claim` does not hold `info`, and the
    // group's own one-second cooldown has passed.
    assert_eq!(
        content(&bot.subcommand("daily", &["info"]).user(1).send().await),
        "Info"
    );
    clock.advance(secs(2)).await;
    let out = bot.subcommand("daily", &["claim"]).user(1).send().await;
    assert!(content(&out).contains("Slow down"), "{}", content(&out));
}

#[rda::command(user_menu = "weather")]
async fn weather_for_member(ctx: rda::interaction::ctx::Ctx) -> rda::Result {
    ctx.reply("Weather for the member").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_user_menu_leaves_the_slash_command_autocomplete_alone() {
    // The context menu entry is registered last, so it would replace the
    // slash command's autocomplete if both were kept under one name.
    let bot = TestBot::new(|router| router.register(weather).register(weather_for_member));
    let out = bot
        .autocomplete("weather")
        .focused("city", "pa")
        .send()
        .await;
    assert_eq!(out.suggestions().len(), 2);
    let out = bot.user_menu("weather", 42).send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("Weather for the member")
    );
}

/// Picks a language
#[rda::command]
async fn language(
    interaction: IncomingInteraction,
    #[option(desc = "Language code", default = "en")] code: String,
    #[option(desc = "How many", min = 1, max = 5, default = 1)] copies: u8,
    place: Region,
) -> rda::Result {
    interaction
        .responder
        .reply(Reply::new().content(format!(
            "{code} x{copies} in {} ({})",
            place.region, place.zone
        )))
        .await?;
    Ok(())
}

#[derive(rda::Args)]
struct Region {
    /// Region name
    #[option(default = "eu")]
    region: String,
    /// Time zone offset
    #[option(default = 0)]
    zone: i64,
}

#[tokio::test(start_paused = true)]
async fn defaults_fill_options_that_are_left_out() {
    let spec = language.spec();
    assert_eq!(spec.validate(), Ok(()));
    let json = spec.normalized().to_json();
    assert!(!json.contains(r#""required""#), "defaulted options: {json}");
    assert!(json.contains(r#""max_value":5,"min_value":1"#), "{json}");

    let bot = TestBot::new(|router| router.register(language));
    let out = bot.slash("language").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("en x1 in eu (0)"));
    let out = bot
        .slash("language")
        .option("code", "de")
        .option("copies", 3)
        .option("zone", 2)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("de x3 in eu (2)"));
}

#[derive(rda::Choice, Debug, PartialEq, Clone, Copy)]
enum Produce {
    Fruit,
    Vegetable,
}

async fn produce_names(
    ctx: rda::interaction::autocomplete::AutocompleteCtx,
    typed: String,
) -> Vec<&'static str> {
    let list: &[&'static str] = match ctx.partial::<Produce>("kind") {
        Some(Produce::Vegetable) => &["Carrot", "Leek", "Pepper"],
        _ => &["Apple", "Pineapple", "Apricot"],
    };
    let limit = ctx
        .partial::<i64>("limit")
        .map_or(25, |limit| limit as usize);
    let mut found = rda::interaction::autocomplete::filter(list.iter().copied(), &typed);
    found.truncate(limit);
    found
}

/// Picks produce
#[rda::command]
async fn produce(
    interaction: IncomingInteraction,
    #[option(desc = "Kind")] kind: Produce,
    #[option(desc = "Name", autocomplete = produce_names)] name: String,
    #[option(desc = "Limit")] limit: Option<i64>,
) -> rda::Result {
    let _ = (kind, limit);
    interaction
        .responder
        .reply(Reply::new().content(name))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn completers_read_sibling_options_typed() {
    let bot = TestBot::new(|router| router.register(produce));
    let names = |out: &rda_test::bot::TestOutcome| -> Vec<String> {
        out.suggestions()
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    };
    let out = bot
        .autocomplete("produce")
        .focused("name", "ap")
        .send()
        .await;
    assert_eq!(names(&out), ["Apple", "Apricot", "Pineapple"]);
    let out = bot
        .autocomplete("produce")
        .option("kind", "vegetable")
        .option("limit", 1)
        .focused("name", "e")
        .send()
        .await;
    assert_eq!(names(&out), ["Leek"]);
    // A value the choice does not know reads as not filled in.
    let out = bot
        .autocomplete("produce")
        .option("kind", "mineral")
        .focused("name", "")
        .send()
        .await;
    assert_eq!(names(&out), ["Apple", "Pineapple", "Apricot"]);
}

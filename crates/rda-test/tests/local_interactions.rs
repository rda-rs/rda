//! Interactions the program makes itself, and commands without a handler of
//! their own.

#![cfg(feature = "gateway")]

mod support;

use std::time::Duration;

use rda::interaction::local::{
    Interactor, LocalAnswer, LocalAnswerKind, LocalInteraction, LocalUser,
};
use rda::prelude::*;
use rda_base::time::Clock as _;
use rda_http::builders::upload::Upload;
use rda_http::route::Method;
use rda_model::id::{ChannelId, GuildId, UserId};
use rda_model::permissions::Permissions;
use rda_rt::tokio::RealClock;
use rda_test::mock::MockResponse;
use support::{LIMIT, connected};
use tokio::time::timeout;

/// Greets someone
#[rda::command]
async fn greet(ctx: Ctx, who: String, times: Option<i64>) -> Result {
    let first = ctx.reply(format!("Hello {who}")).await?;
    ctx.followup(format!("{} times", times.unwrap_or(1)))
        .await?;
    first.edit("Hello again").await?;
    first.delete().await?;
    Ok(())
}

#[rda::component("settings:{part}", unbounded, user_permissions = MANAGE_GUILD)]
async fn settings(ctx: ComponentCtx, part: String) -> Result {
    match part.as_str() {
        "page" => {
            ctx.update(Reply::new().content("The page")).await?;
        }
        "secret" => {
            ctx.defer_ephemeral().await?;
            ctx.reply(format!("Only for {}", ctx.user().display_name()))
                .await?;
        }
        "slow" => {
            ctx.defer_update().await?;
            ctx.update(Reply::new().content("Loaded")).await?;
        }
        "report" => {
            ctx.defer().await?;
            let file = Upload::bytes("report.txt", "all well");
            ctx.reply(Reply::new().content("The report").file(file))
                .await?;
        }
        _ => {
            let chosen: Vec<String> = ctx.values()?;
            ctx.reply(format!("Chosen: {}", chosen.join(", "))).await?;
        }
    }
    Ok(())
}

#[derive(rda::Modal)]
#[modal(title = "Note")]
struct Note {
    #[input(label = "Text")]
    text: String,
}

#[rda::modal("note")]
async fn note(ctx: ModalCtx, form: Note) -> Result {
    ctx.reply(format!("Noted: {}", form.text)).await?;
    Ok(())
}

/// Clears the channel
#[rda::command(default_permissions = MANAGE_MESSAGES)]
async fn clear(ctx: Ctx) -> Result {
    ctx.reply("Cleared").await?;
    Ok(())
}

/// Stops the bot
#[rda::command(default_permissions = admins_only)]
async fn halt(ctx: Ctx) -> Result {
    ctx.reply("Stopped").await?;
    Ok(())
}

/// Says how to behave
#[rda::command(guild_only)]
async fn manners(ctx: Ctx) -> Result {
    ctx.reply("Be kind").await?;
    Ok(())
}

/// Shows your notes
#[rda::command(contexts = [bot_dm])]
async fn notes(ctx: Ctx) -> Result {
    ctx.reply("No notes").await?;
    Ok(())
}

async fn custom(ctx: Ctx) -> Result {
    let who: Option<String> = ctx.option("who")?;
    let name = ctx.command_name().unwrap_or_default().to_owned();
    ctx.reply(format!("{name} for {}", who.as_deref().unwrap_or("all")))
        .await?;
    Ok(())
}

fn client() -> Client {
    Client::builder(Token::new("test.token").unwrap())
        .dev_guild(GuildId::new(1).unwrap())
        .commands((greet, clear, halt, manners, notes))
        .components(settings)
        .modals(note)
        .unknown_command(custom)
        .build()
        .unwrap()
}

fn staff() -> LocalUser {
    LocalUser::new(UserId::new(42).unwrap(), "mia")
        .in_guild(GuildId::new(5).unwrap(), Permissions::MANAGE_GUILD)
}

async fn all(bot: &Interactor, interaction: LocalInteraction) -> Vec<LocalAnswer> {
    let answers = bot.interact(interaction).unwrap();
    timeout(LIMIT, answers.all())
        .await
        .expect("the answers end with the handler")
}

/// What `make` panics with.
fn panic_of(make: impl FnOnce() -> LocalInteraction + std::panic::UnwindSafe) -> String {
    let panic = std::panic::catch_unwind(make).expect_err("it panics");
    let text = panic.downcast_ref::<&str>().map(ToString::to_string);
    text.or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap()
}

#[test]
fn options_and_fields_are_never_lost() {
    let on_a_button = panic_of(|| LocalInteraction::button(staff(), "page").option("page", 2));
    assert!(on_a_button.contains("`option` is for"), "{on_a_button}");
    let on_a_command = panic_of(|| LocalInteraction::command(staff(), "greet").field("who", "Mia"));
    assert!(on_a_command.contains("`field` is for"), "{on_a_command}");
    let no_object = panic_of(|| {
        LocalInteraction::command(staff(), "greet")
            .data(serde_json::json!([]))
            .option("who", "Mia")
    });
    assert!(no_object.contains("`data`"), "{no_object}");
}

fn seen(answers: &[LocalAnswer]) -> Vec<(LocalAnswerKind, &str)> {
    answers
        .iter()
        .map(|answer| (answer.kind, answer.content().unwrap_or_default()))
        .collect()
}

#[tokio::test]
async fn a_website_uses_the_handlers_and_gets_every_answer() {
    use LocalAnswerKind::{Defer, DeferUpdate, Delete, Edit, Message, Update};
    let client = client();
    let bot = client.interactor();
    let early = bot.interact(LocalInteraction::button(staff(), "settings:page"));
    let error = early.unwrap_err().to_string();
    assert!(error.contains("running client"), "{error}");
    let running = connected(&client).await;

    // The gateway is ready before the worker is: wait for the first answer.
    let clock = RealClock::new();
    while bot
        .interact(LocalInteraction::button(staff(), "settings:page"))
        .is_err()
    {
        clock.sleep(Duration::from_millis(10)).await;
    }

    let command = LocalInteraction::command(staff(), "greet")
        .option("who", "Ada")
        .option("times", 3)
        .channel(ChannelId::new(20).unwrap());
    let answers = all(&bot, command).await;
    assert_eq!(
        seen(&answers),
        [
            (Message, "Hello Ada"),
            (Message, "3 times"),
            (Edit, "Hello again"),
            (Delete, "")
        ]
    );
    assert_eq!(answers[0].message, answers[2].message);
    assert_ne!(answers[0].message, answers[1].message);

    let click = |id: &str| LocalInteraction::button(staff(), format!("settings:{id}"));
    assert_eq!(
        seen(&all(&bot, click("page")).await),
        [(Update, "The page")]
    );
    assert_eq!(
        seen(&all(&bot, click("slow")).await),
        [(DeferUpdate, ""), (Update, "Loaded")]
    );
    let report = all(&bot, click("report")).await;
    assert_eq!(seen(&report), [(Defer, ""), (Message, "The report")]);
    assert_eq!(report[1].files, [Upload::bytes("report.txt", "all well")]);

    let choice = LocalInteraction::select(staff(), "settings:colour", ["red", "blue"]);
    assert_eq!(
        seen(&all(&bot, choice).await),
        [(Message, "Chosen: red, blue")]
    );
    let form = LocalInteraction::modal(staff(), "note").field("text", "buy milk");
    assert_eq!(seen(&all(&bot, form).await), [(Message, "Noted: buy milk")]);

    // The checks see the permissions given, and errors are answers too.
    let visitor = staff().in_guild(GuildId::new(5).unwrap(), Permissions::empty());
    let refused = all(&bot, LocalInteraction::button(visitor, "settings:page")).await;
    assert_eq!(refused.len(), 1);
    assert!(refused[0].is_ephemeral() && refused[0].kind == Message);
    assert!(refused[0].content().unwrap().contains("Manage Server"));

    // Nothing of all this went to Discord.
    assert!(
        running
            .discord
            .calls_to(Method::Post, support::CALLBACK)
            .is_empty()
    );
    running.stop_within(LIMIT).await;
    assert!(bot.interact(click("page")).is_err(), "the client stopped");
}

#[tokio::test]
async fn a_command_is_only_for_those_its_definition_allows() {
    let client = client();
    let bot = client.interactor();
    let running = connected(&client).await;
    let member = |permissions| staff().in_guild(GuildId::new(5).unwrap(), permissions);
    let alone = || LocalUser::new(UserId::new(42).unwrap(), "mia");
    let clock = RealClock::new();
    while bot
        .interact(LocalInteraction::command(alone(), "notes"))
        .is_err()
    {
        clock.sleep(Duration::from_millis(10)).await;
    }
    for (name, user, expected) in [
        ("clear", member(Permissions::empty()), "Manage Messages"),
        ("clear", member(Permissions::MANAGE_MESSAGES), "Cleared"),
        ("clear", member(Permissions::ADMINISTRATOR), "Cleared"),
        ("halt", member(Permissions::MANAGE_GUILD), "Administrator"),
        ("halt", member(Permissions::ADMINISTRATOR), "Stopped"),
        ("manners", member(Permissions::empty()), "Be kind"),
        ("manners", alone(), "only works in a server"),
        ("notes", alone(), "No notes"),
        (
            "notes",
            member(Permissions::ADMINISTRATOR),
            "only works in DMs",
        ),
    ] {
        let answers = all(&bot, LocalInteraction::command(user, name)).await;
        assert_eq!(answers.len(), 1, "{name}");
        let content = answers[0].content().unwrap();
        assert!(content.contains(expected), "{name}: {content}");
    }
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn a_command_without_a_handler_goes_to_the_one_for_unknown_commands() {
    let client = client();
    let mut running = connected(&client).await;
    running
        .interaction(
            r#"{"id": "80", "application_id": "3", "type": 2, "token": "tok", "guild_id": "5",
            "channel_id": "20", "member": {"user": {"id": "7", "username": "t",
            "discriminator": "0"}, "roles": [], "joined_at": "2026-01-01T00:00:00Z",
            "deaf": false, "mute": false, "flags": 0, "permissions": "0"},
            "data": {"id": "1", "name": "rules", "type": 1,
            "options": [{"name": "who", "type": 3, "value": "Ada"}]}}"#,
        )
        .await;
    let callbacks = running.callbacks(1).await;
    assert!(callbacks[0].contains("rules for Ada"), "{}", callbacks[0]);
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn a_private_answer_after_a_defer_stays_private() {
    let client = client();
    let bot = client.interactor();
    let running = connected(&client).await;
    let user = staff().display_name("Mia M.");
    let answers = all(&bot, LocalInteraction::button(user, "settings:secret")).await;
    assert_eq!(
        seen(&answers),
        [
            (LocalAnswerKind::Defer, ""),
            (LocalAnswerKind::Message, "Only for Mia M.")
        ]
    );
    assert!(answers[1].is_ephemeral(), "{:?}", answers[1].body);
    running.stop_within(LIMIT).await;
}

#[cfg(feature = "cache")]
#[tokio::test]
async fn a_visitor_has_the_permissions_of_the_member() {
    const MEMBER: &str = "/guilds/{guild_id}/members/{user_id}";
    /// Discord's documented guild 197038439483310086, whose only member
    /// owns it.
    const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
    let client = client();
    let bot = client.interactor();
    let guild = GuildId::new(197_038_439_483_310_086).unwrap();
    let owner = UserId::new(80_351_110_224_678_912).unwrap();
    assert!(bot.member(guild, owner).await.is_err(), "not running");
    let mut running = connected(&client).await;
    let connection = &mut running.connection;
    let everyone = r#"{"id": "197038439483310086", "name": "@everyone", "color": 0,
        "colors": {"primary_color": 0, "secondary_color": null, "tertiary_color": null},
        "hoist": false, "position": 0, "permissions": "0", "managed": false,
        "mentionable": false, "flags": 0}"#;
    let roles = format!("\n  \"roles\": [{everyone}],");
    let found = FIXTURE.replacen("\n  \"roles\": [],", &roles, 1);
    connection.dispatch("GUILD_CREATE", &found).await.unwrap();
    let member = |user: &str| {
        format!(
            r#"{{"user": {{"id": "{user}", "username": "nelly", "discriminator": "0"}},
            "roles": [], "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false,
            "flags": 0}}"#
        )
    };
    // The cache keeps only the bot, so both members are asked for.
    running.discord.respond(
        Method::Get,
        MEMBER,
        MockResponse::json(200, member("80351110224678912")),
    );
    running
        .discord
        .respond(Method::Get, MEMBER, MockResponse::json(200, member("4")));
    running.discord.respond(
        Method::Get,
        MEMBER,
        MockResponse::json(404, r#"{"code": 10007, "message": "Unknown Member"}"#),
    );
    let clock = RealClock::new();
    let cache = client.cache().unwrap();
    timeout(LIMIT, async {
        while cache.guild(guild).is_none() {
            clock.sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let use_page = async |user: UserId| {
        let visitor = bot.member(guild, user).await.unwrap()?;
        let answers = all(&bot, LocalInteraction::button(visitor, "settings:page")).await;
        Some(answers[0].content().unwrap().to_owned())
    };
    assert_eq!(use_page(owner).await.unwrap(), "The page");
    let other = UserId::new(4).unwrap();
    assert!(use_page(other).await.unwrap().contains("Manage Server"));
    assert!(use_page(other).await.is_none(), "not a member any more");
    running.stop_within(LIMIT).await;
}

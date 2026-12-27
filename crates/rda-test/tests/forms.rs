//! Filling in the form the bot opened, with `submit_form`.

#![cfg(feature = "gateway")]

use rda::interaction::modal::ModalCtx;
use rda::interaction::resolved::Member;
use rda::model::color::Color;
use rda::model::message::Attachment;
use rda::prelude::*;
use rda_test::bot::TestBot;
use rda_test::client::{TestClient, TestGuild};
use serde_json::json;

#[derive(Debug, rda::Choice)]
enum Severity {
    #[choice(name = "Not so bad")]
    Low,
    High,
}

#[derive(Debug, rda::Choice)]
enum Area {
    Chat,
    Voice,
}

#[derive(rda::Modal)]
#[modal(title = "Report")]
struct Report {
    #[input(label = "What happened", max_length = 20)]
    text: String,
    #[input(label = "How bad")]
    severity: Severity,
    #[input(label = "Where")]
    areas: Vec<Area>,
    #[input(label = "Call me back")]
    call: bool,
    #[input(label = "Screenshots")]
    files: Vec<Attachment>,
}

#[derive(rda::Modal)]
#[modal(title = "Team")]
struct Team {
    #[input(label = "Who")]
    who: Vec<UserId>,
    #[input(label = "Roles")]
    roles: Vec<RoleId>,
    #[input(label = "Channel")]
    channel: Option<ChannelId>,
    #[input(label = "Color")]
    color: Option<Color>,
}

/// Reports something
#[command]
async fn report(ctx: Ctx) -> Result {
    let (answers, form) = ctx.modal::<Report>().await?;
    let files: Vec<_> = answers.files.iter().map(|file| &*file.filename).collect();
    form.reply(format!(
        "{} {:?} {:?} {} {files:?}",
        answers.text, answers.severity, answers.areas, answers.call,
    ))
    .await?;
    Ok(())
}

/// Makes a team
#[command]
async fn team(ctx: Ctx) -> Result {
    let (answers, form) = ctx.modal::<Team>().await?;
    form.reply(format!(
        "{:?} {:?} {:?} {:?}",
        answers.who.iter().map(|id| id.get()).collect::<Vec<_>>(),
        answers.roles.iter().map(|id| id.get()).collect::<Vec<_>>(),
        answers.channel.map(ChannelId::get),
        answers.color.map(|color| color.to_string()),
    ))
    .await?;
    Ok(())
}

#[derive(rda::Modal)]
#[modal(title = "Rename")]
struct Rename {
    #[input(label = "New name", max_length = 5)]
    name: String,
    #[input(label = "Owner")]
    owner: Option<Member>,
}

#[rda::modal("rename")]
async fn renamed(ctx: ModalCtx, form: Rename) -> Result {
    let on = ctx.message().map(|message| message.id.get());
    let owner = form.owner.map(|owner| owner.user.username.to_string());
    ctx.reply(format!(
        "{} by {} in {:?} on {on:?}, owner {owner:?}",
        form.name,
        ctx.user_id(),
        ctx.guild_id().ok().map(GuildId::get),
    ))
    .await?;
    Ok(())
}

#[component("rename")]
async fn rename(ctx: ComponentCtx) -> Result {
    let now = Rename {
        name: "old".to_owned(),
        owner: None,
    };
    ctx.show_modal(now.prefilled(renamed::id())).await
}

fn bot() -> TestBot {
    TestBot::new(|router| {
        router
            .register(report)
            .register(team)
            .register_component(rename)
            .register_modal(renamed)
    })
}

#[tokio::test(start_paused = true)]
async fn every_kind_of_field_is_filled_in() {
    let bot = bot();
    let opened = bot.slash("report").answered().await;
    let out = bot
        .submit_form(&opened)
        .field("What happened", "Spam")
        .field("How bad", "Not so bad")
        .field("Where", ["Chat", "Voice"])
        .field("Call me back", true)
        .upload("Screenshots", "a.png", "image/png")
        .upload("Screenshots", "b.png", "image/png")
        .answered()
        .await;
    out.assert_replied_with(r#"Spam Low [Chat, Voice] true ["a.png", "b.png"]"#);

    let opened = bot.slash("team").answered().await;
    let out = bot
        .submit_form(&opened)
        .field("Who", [7, 8])
        .field("Roles", RoleId::new(30).unwrap())
        .field("Channel", 20)
        .field("Color", Color::BLURPLE)
        .answered()
        .await;
    out.assert_replied_with(r##"[7, 8] [30] Some(20) Some("#5865F2")"##);
}

#[tokio::test(start_paused = true)]
async fn what_may_stay_empty_does() {
    let bot = bot();
    let opened = bot.slash("report").answered().await;
    let form = bot.submit_form(&opened).field("What happened", "Spam");
    let out = form.field("How bad", "High").answered().await;
    out.assert_replied_with("Spam High [] false []");
}

#[tokio::test(start_paused = true)]
async fn the_user_who_opened_a_form_submits_it() {
    let bot = bot();
    let click = bot.click("rename", 900).message_fields(json!({}));
    let opened = click.guild(1).user(7).send().await;
    let same = bot.submit_form(&opened).send().await;
    same.assert_replied_with("old by 7 in Some(1) on Some(900), owner None");
    let form = bot.submit_form(&opened).field("New name", "new");
    let out = form.field("Owner", 9).send().await;
    out.assert_replied_with(r#"new by 7 in Some(1) on Some(900), owner Some("user-9")"#);
}

#[rda::test]
async fn it_works_with_a_whole_client() {
    let build = |client: ClientBuilder| client.components(rename).modals(renamed);
    let bot = TestClient::start_in([TestGuild::new(100).member(7)], build).await;
    let click = bot.click("rename", 900).message_fields(json!({}));
    let opened = click.guild(100).user(7).send().await;
    let form = bot.submit_form(&opened).field("New name", "new");
    let out = form.send().await;
    out.assert_replied_with("new by 7 in Some(100) on Some(900), owner None");
    bot.stop().await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "the field `What happened` is required")]
async fn a_required_field_must_be_filled_in() {
    let bot = bot();
    let opened = bot.slash("report").answered().await;
    let form = bot.submit_form(&opened).field("How bad", "High");
    form.answered().await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "takes 1 to 5, but 6 are characters long")]
async fn a_text_cannot_be_too_long() {
    let bot = bot();
    let opened = bot.click("rename", 900).send().await;
    let form = bot.submit_form(&opened).field("New name", "longer");
    form.send().await;
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "has no option \"Awful\"")]
async fn an_option_must_exist() {
    let bot = bot();
    let opened = bot.slash("report").answered().await;
    let _ = bot.submit_form(&opened).field("How bad", "Awful");
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "the form has no field `Nickname`")]
async fn a_field_must_exist() {
    let bot = bot();
    let opened = bot.click("rename", 900).send().await;
    let _ = bot.submit_form(&opened).field("Nickname", "x");
}

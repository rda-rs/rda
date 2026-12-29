//! `TestClient`: a whole bot against the fake gateway and the mock.

#![cfg(all(feature = "gateway", feature = "cache"))]

use rda_model::interaction::InteractionCallbackType;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use rda::event::{EventCtx, GuildCreate, GuildMemberAdd, MessageCreate};
use rda::interaction::prefix::PrefixConfig;
use rda::model::gateway::{self, Intents};
use rda::prelude::*;
use rda::tasks::TaskCtx;
use rda_base::time::Clock as _;
use rda_rt::tokio::RealClock;
use rda_test::client::{TestClient, TestGuild};
use serde_json::{Value, json};

const LOG: u64 = 20;

async fn log(ctx: &EventCtx, text: String) -> Result {
    ChannelId::new(LOG).unwrap().send(ctx, text).await?;
    Ok(())
}

async fn welcome(member: GuildMemberAdd, ctx: EventCtx) -> Result {
    // Long after the event has arrived.
    RealClock::new().sleep(Duration::from_secs(5)).await;
    log(&ctx, format!("Welcome, {}!", member.user.username)).await
}

async fn echo(message: MessageCreate, ctx: EventCtx) -> Result {
    log(&ctx, format!("echo: {}", message.content)).await
}

async fn joined(guild: GuildCreate, ctx: EventCtx) -> Result {
    let gateway::GuildCreate::Available(guild) = &*guild else {
        return Ok(());
    };
    log(&ctx, format!("in {}", guild.name)).await
}

/// Resets everything
#[command]
async fn reset(ctx: Ctx) -> Result {
    if ctx.confirm("Really?").await? {
        ctx.channel_id().send(&ctx, "Reset.").await?;
    }
    Ok(())
}

/// Counts its runs
#[task(every = hours(1), start_after = hours(1))]
async fn count(ctx: TaskCtx) -> Result {
    RealClock::new().sleep(Duration::from_millis(20)).await;
    ctx.state::<Arc<AtomicU32>>()?
        .fetch_add(1, Ordering::Relaxed);
    Ok(())
}

fn texts(bot: &TestClient) -> Vec<String> {
    let sent = bot.discord().sent_messages();
    sent.into_iter()
        .filter_map(|message| message.content)
        .collect()
}

fn ada() -> Value {
    json!({"guild_id": "100", "roles": [], "joined_at": "2026-01-01T00:00:00Z",
        "deaf": false, "mute": false, "flags": 0,
        "user": {"id": "7", "username": "ada", "discriminator": "0"}})
}

#[rda::test]
async fn an_event_is_over_when_its_handlers_are() {
    let guild = TestGuild::new(100).channel(LOG, "log");
    let bot = TestClient::start_in([guild], |client| client.on(welcome).on(joined)).await;
    assert_eq!(texts(&bot), ["in Test server"]);
    bot.dispatch("GUILD_MEMBER_ADD", &ada()).await;
    assert_eq!(texts(&bot), ["in Test server", "Welcome, ada!"]);
    bot.join(TestGuild::new(101).name("Second")).await;
    assert_eq!(texts(&bot).last().unwrap(), "in Second");
    bot.stop().await;
}

#[tokio::test]
async fn it_works_on_the_real_clock() {
    let guild = TestGuild::new(100).channel(LOG, "log");
    let bot = TestClient::start_in([guild], |client| {
        client.on(echo).intents(Intents::MESSAGE_CONTENT)
    })
    .await;
    bot.say(100, LOG, 7, "hi").await;
    assert_eq!(texts(&bot), ["echo: hi"]);
    for number in 0..50 {
        let member = json!({"n": number});
        bot.deliver("SOMETHING_NEW", &member);
    }
    bot.idle().await;
    bot.stop().await;
}

#[rda::test]
async fn a_command_can_wait_for_a_click() {
    let bot = TestClient::start(|client| client.commands(reset)).await;
    let out = bot.slash("reset").answered().await;
    let question = out.reply().unwrap().sent().unwrap();
    let yes = question.button("Yes").unwrap().custom_id.clone().unwrap();
    let click = bot.click(&yes, 900).send().await;
    assert_eq!(
        click.responses()[0].callback_type(),
        Some(InteractionCallbackType::UpdateMessage)
    );
    bot.idle().await;
    assert_eq!(texts(&bot), ["Reset."]);
}

#[rda::test]
async fn a_task_runs_when_the_test_says() {
    let runs = Arc::new(AtomicU32::new(0));
    let state = Arc::clone(&runs);
    let bot = TestClient::start(|client| client.tasks(count).state(state)).await;
    bot.run_task("count").await;
    assert_eq!(runs.load(Ordering::Relaxed), 1);
    bot.run_task("count").await;
    assert_eq!(runs.load(Ordering::Relaxed), 2);
}

#[rda::test]
async fn servers_are_in_the_cache() {
    let guild = TestGuild::new(100)
        .role(201, "Moderator", Permissions::KICK_MEMBERS)
        .role(202, "Admin", Permissions::ADMINISTRATOR)
        .member(7)
        .member_role(7, 201)
        .owner(8);
    let bot = TestClient::start_in([guild], |client| client).await;
    let cache = bot.client().cache().unwrap();
    let guild = cache.guild(GuildId::new(100).unwrap()).unwrap();
    let guild = guild.structure();
    assert_eq!(guild.owner_id(), UserId::new(8));
    let positions: Vec<_> = [100, 201, 202, 4]
        .map(|id| guild.role(RoleId::new(id).unwrap()).unwrap().position)
        .into();
    assert_eq!(positions, [0, 1, 2, 3]);
}

#[rda::test]
#[should_panic(expected = "the bot cannot be built")]
async fn a_bot_that_cannot_be_built_says_why() {
    let _ = TestClient::start(|client| client.commands((reset, reset))).await;
}

#[rda::test]
#[should_panic(expected = "the bot has stopped: it was shut down")]
async fn a_bot_that_stopped_says_why() {
    let bot = TestClient::start(|client| client.commands(drinks)).await;
    bot.client().shutdown();
    // The bot may still take some while it shuts down.
    for _ in 0..1000 {
        bot.slash("drinks").send().await;
    }
}

/// Kicks nobody
#[command(prefix, user_permissions = KICK_MEMBERS)]
async fn kick(ctx: Ctx) -> Result {
    ctx.reply("Kicked.").await?;
    Ok(())
}

/// Bans nobody
#[command(bot_permissions = BAN_MEMBERS)]
async fn ban(ctx: Ctx) -> Result {
    ctx.reply("Banned.").await?;
    Ok(())
}

fn moderated() -> TestGuild {
    TestGuild::new(100)
        .channel(LOG, "log")
        .role(201, "Moderator", Permissions::KICK_MEMBERS)
        .member(7)
        .member_role(7, 201)
        .member(8)
}

#[rda::test]
async fn members_may_do_what_their_roles_allow() {
    let bot = TestClient::start_in([moderated()], |client| {
        client
            .commands(kick)
            .prefix(PrefixConfig::new().prefix("!"))
    })
    .await;
    let slash = |user| bot.slash("kick").guild(100).user(user).send();
    slash(7).await.assert_replied_with("Kicked.");
    assert_ne!(slash(8).await.reply().unwrap().content(), Some("Kicked."));

    let kicked = || texts(&bot).iter().filter(|text| *text == "Kicked.").count();
    bot.say(100, LOG, 8, "<@3> kick").await;
    assert_eq!(kicked(), 0);
    bot.say(100, LOG, 7, "<@3> kick").await;
    assert_eq!(kicked(), 1);

    // The events of the test count.
    let mut promoted = ada();
    promoted["roles"] = json!(["201"]);
    promoted["user"]["id"] = json!("8");
    bot.dispatch("GUILD_MEMBER_UPDATE", &promoted).await;
    slash(8).await.assert_replied_with("Kicked.");
    // What the test says itself wins.
    let out = bot.slash("kick").guild(100).user(7);
    let out = out.member_permissions(Permissions::empty()).send().await;
    assert_ne!(out.reply().unwrap().content(), Some("Kicked."));
}

#[rda::test]
async fn the_bot_may_do_what_its_role_allows() {
    let start = |guild| TestClient::start_in([guild], |client| client.commands(ban));
    let bot = start(moderated()).await;
    let out = bot.slash("ban").guild(100).send().await;
    out.assert_replied_with("Banned.");
    let bot = start(moderated().bot_permissions(Permissions::SEND_MESSAGES)).await;
    let out = bot.slash("ban").guild(100).send().await;
    assert_ne!(out.reply().unwrap().content(), Some("Banned."));
}

#[rda::test]
async fn texts_arrive_as_the_intents_allow() {
    let bot = TestClient::start_in([moderated()], |client| client.on(echo)).await;
    bot.say(100, LOG, 7, "hi").await;
    bot.say(100, LOG, 7, "hi <@3>").await;
    assert_eq!(texts(&bot), ["echo: ", "echo: hi <@3>"]);
}

/// Names another command
#[command]
async fn hint(ctx: Ctx) -> Result {
    ctx.reply(ctx.mention_command(ban)?).await?;
    Ok(())
}

#[rda::test]
async fn registered_commands_have_ids() {
    let bot = TestClient::start(|client| client.commands((ban, hint))).await;
    let out = bot.slash("hint").send().await;
    let text = out.reply().unwrap().content().unwrap().to_owned();
    assert!(text.starts_with("</ban:"), "{text}");
}

/// Shows the settings
#[command(name = "show")]
async fn settings_show(ctx: Ctx) -> Result {
    ctx.reply(ctx.mention_subcommand(settings, "show")?).await?;
    Ok(())
}

/// Settings of the server
#[rda::group(subcommands(settings_show))]
struct settings;

#[rda::test]
async fn a_subcommand_is_mentioned_by_its_path() {
    let bot = TestClient::start(|client| client.commands(settings)).await;
    let out = bot.subcommand("settings", &["show"]).send().await;
    let text = out.reply().unwrap().content().unwrap().to_owned();
    assert!(text.starts_with("</settings show:"), "{text}");
}

/// Reads its own answers
#[command]
async fn reads(ctx: Ctx) -> Result {
    let first = ctx.reply("first").await?;
    let second = ctx.followup("second").await?;
    let (first, second) = (first.message().await?, second.message().await?);
    assert_ne!(first.id, second.id);
    let line = format!("{} {} {}", first.content, second.content, second.channel_id);
    ctx.channel_id().send(&ctx, line).await?;
    Ok(())
}

#[rda::test]
async fn answers_come_back_as_they_were_sent() {
    let bot = TestClient::start(|client| client.commands(reads)).await;
    bot.slash("reads").channel(77).send().await;
    assert_eq!(texts(&bot), ["first second 77"]);
}

/// Asks something
#[command]
async fn quiz(ctx: Ctx) -> Result {
    ctx.reply("Ready?").await?;
    let button = Button::primary("Four", answer::id());
    let question = Reply::new().content("2 + 2?");
    ctx.followup(question.component(Component::row([button])))
        .await?;
    Ok(())
}

#[component("answer")]
async fn answer(ctx: ComponentCtx) -> Result {
    use rda::model::component::InteractiveComponent;
    let label = match ctx.component() {
        Some(InteractiveComponent::Button(button)) => button.label.as_deref(),
        _ => None,
    };
    let to = &ctx.message().unwrap().content;
    let text = match label {
        Some(label) => format!("{label} to {to}"),
        None => format!("To {to}"),
    };
    ctx.reply(text).await?;
    Ok(())
}

#[rda::test]
async fn a_click_brings_the_message_it_is_on() {
    let bot = TestClient::start(|client| client.commands(quiz).components(answer)).await;
    let out = bot.slash("quiz").send().await;
    let first = out.reply().unwrap().sent().unwrap();
    let question = out.last_reply().unwrap().sent().unwrap();
    let (first, question) = (first.id.unwrap().get(), question.id.unwrap().get());
    assert_eq!(first, 900);
    assert_ne!(question, 900);
    let click = async |message| bot.click("answer", message).send().await;
    // The answer to a click is message 900 from then on.
    click(first).await.assert_replied_with("To Ready?");
    click(question).await.assert_replied_with("Four to 2 + 2?");
}

/// Orders a drink
#[command]
async fn drinks(ctx: Ctx) -> Result {
    use rda::http::builders::component::{Select, SelectOption};
    let options = [("Green tea", "tea"), ("Coffee", "coffee")]
        .map(|(label, value)| SelectOption::new(label, value));
    let menu = Select::string(drink::id()).options(options);
    ctx.reply(Reply::new().content("What?").select(menu))
        .await?;
    Ok(())
}

#[component("drink")]
async fn drink(ctx: ComponentCtx) -> Result {
    let text = ctx.selected_labels().join(", ");
    ctx.reply(text).await?;
    Ok(())
}

#[rda::test]
async fn a_menu_tells_the_labels_that_were_chosen() {
    let bot = TestClient::start(|client| client.commands(drinks).components(drink)).await;
    let menu = bot.slash("drinks").send().await;
    let menu = menu.reply().unwrap().sent().unwrap().id.unwrap().get();
    let chosen = bot.select("drink", menu, &["tea"]).send().await;
    chosen.assert_replied_with("Green tea");
}

/// Manages the commands of the server
#[command]
async fn custom(ctx: Ctx, remove: bool) -> Result {
    use rda::model::command::{CommandKind, CommandSpec};
    let commands = ctx.guild_commands().await?;
    if remove {
        commands.remove(CommandKind::Slash, "rules").await?;
    } else {
        commands
            .set(&CommandSpec::slash("rules", "Our rules"))
            .await?;
    }
    let names: Vec<_> = commands
        .list()
        .await?
        .iter()
        .map(|one| one.name.to_string())
        .collect();
    ctx.reply(format!("{names:?}")).await?;
    Ok(())
}

#[rda::test]
async fn a_server_can_have_commands_of_its_own() {
    let bot = TestClient::start_in([moderated()], |client| client.commands(custom)).await;
    let run = |remove: bool| {
        bot.slash("custom")
            .guild(100)
            .option("remove", remove)
            .send()
    };
    run(false).await.assert_replied_with(r#"["rules"]"#);
    run(true).await.assert_replied_with("[]");
}

async fn starred(reaction: rda::event::ReactionAdd, ctx: EventCtx) -> Result {
    let name = reaction.emoji.name.clone().unwrap_or_default();
    log(&ctx, format!("{} {name}", reaction.user_id)).await
}

async fn left(member: rda::event::GuildMemberRemove, ctx: EventCtx) -> Result {
    log(&ctx, format!("{} left", member.user.id)).await
}

async fn uploaded(message: MessageCreate, ctx: EventCtx) -> Result {
    let files = message.attachments.len();
    log(&ctx, format!("{files} file from {}", message.author.id)).await
}

#[rda::test]
async fn everyday_events_have_a_method() {
    let server = TestGuild::new(100).channel(LOG, "log");
    let bot = TestClient::start_in([server], |client| {
        client.on(welcome).on(left).on(starred).on(uploaded)
    })
    .await;
    bot.member_join(100, 7).await;
    let post = MessageId::new(5).unwrap();
    bot.react(100, LOG, 7, post, "⭐").await;
    bot.react(100, LOG, 7, post, "<:blob:77>").await;
    bot.say_with(100, LOG, 7, "look", |message| {
        message["attachments"] = json!([{"id": "1", "filename": "a.png", "size": 9,
            "url": "https://example.com/a.png", "proxy_url": "https://example.com/a.png"}]);
    })
    .await;
    bot.member_leave(100, 7).await;
    assert_eq!(
        texts(&bot),
        [
            "Welcome, user-7!",
            "7 ⭐",
            "7 blob",
            "1 file from 7",
            "7 left"
        ]
    );
    bot.stop().await;
}

#[rda::test]
async fn an_event_without_its_intent_does_not_arrive() {
    let server = TestGuild::new(100).channel(LOG, "log");
    let bot = TestClient::start_in([server], |client| client.on(joined)).await;
    bot.member_join(100, 7).await;
    let post = MessageId::new(5).unwrap();
    bot.react(100, LOG, 7, post, "⭐").await;
    assert_eq!(texts(&bot).len(), 1, "the one for the server");
    bot.stop().await;
}

/// Marks what it is on as seen
#[component("seen")]
async fn seen(ctx: ComponentCtx) -> Result {
    ctx.update(Reply::new().content("Seen.")).await?;
    Ok(())
}

/// Marks what it is on as done, later
#[component("done")]
async fn done(ctx: ComponentCtx) -> Result {
    ctx.defer_update().await?;
    ctx.update(Reply::new().content("Done.")).await?;
    Ok(())
}

#[rda::test]
async fn a_click_can_change_the_message_it_is_on() {
    let bot = TestClient::start(|client| client.commands(quiz).components((seen, done, answer)));
    let bot = bot.await;
    let out = bot.slash("quiz").send().await;
    let question = out.last_reply().unwrap().sent().unwrap().id.unwrap();
    bot.click("seen", question).send().await;
    let shows = async || {
        let out = bot.click("answer", question).send().await;
        out.reply().unwrap().content().unwrap().to_owned()
    };
    assert_eq!(shows().await, "Four to Seen.");
    bot.click("done", question).send().await;
    assert_eq!(shows().await, "Four to Done.");
}

/// Kicks somebody
#[command]
async fn throw_out(ctx: Ctx, target: Member) -> Result {
    use rda::helpers::moderation::check_target;
    use rda::model::permissions::ModerationAction;
    check_target(&ctx, &target, ModerationAction::Kick).await?;
    let api = ctx.http().api();
    api.delete_guild_member(ctx.guild_id()?, target.user.id)
        .await?;
    ctx.reply("Kicked.").await?;
    Ok(())
}

#[rda::test]
async fn a_chosen_member_has_the_roles_of_the_server() {
    let server = moderated()
        .role(202, "Admin", Permissions::ADMINISTRATOR)
        .member(9)
        .member_role(9, 202);
    let bot = TestClient::start_in([server], |client| client.commands(throw_out)).await;
    let used_on = |target: u64| {
        let command = bot.slash("throw_out").guild(100).user(7);
        command.member_option("target", target)
    };
    let refused = used_on(9).send().await;
    assert_ne!(refused.reply().unwrap().content(), Some("Kicked."));
    let one = json!({"roles": [], "joined_at": "2026-01-01T00:00:00Z", "flags": 0,
        "permissions": "0"});
    let given = used_on(9).resolved("members", 9, one).send().await;
    given.assert_replied_with("Kicked.");
    used_on(8).send().await.assert_replied_with("Kicked.");
}

/// Works with what the server and its channels have
async fn chores(message: MessageCreate, ctx: EventCtx) -> Result {
    let (guild, api) = (message.guild_id.unwrap(), ctx.http().api());
    let author = message.author.id;
    let known = api.get_message(message.channel_id, message.id).await?;
    let role = RoleId::new(201).unwrap();
    api.add_guild_member_role(guild, author, role).await?;
    let member = api.get_guild_member(guild, author).await?;
    let own = message.channel_id.send(&ctx, "...").await?;
    let text = format!("{} has {} role", known.content, member.roles.len());
    own.edit(&ctx, text).await?;
    own.react(&ctx, "⭐").await?;
    author.send(&ctx, "Welcome!").await?;
    let missing = api.get_message(message.channel_id, MessageId::new(5).unwrap());
    let error = missing.await.unwrap_err().to_string();
    assert!(error.contains("Unknown Message"), "{error}");
    Ok(())
}

#[rda::test]
async fn everyday_requests_are_answered_from_what_the_test_knows() {
    let start = TestClient::start_in([moderated()], |client| {
        client.intents(Intents::MESSAGE_CONTENT).on(chores)
    });
    let bot = start.await;
    bot.say(100, LOG, 8, "Ada").await;
    let edit = "/channels/{channel_id}/messages/{message_id}";
    let edits = bot
        .discord()
        .calls_to(rda::http::route::Method::Patch, edit);
    assert_eq!(edits[0].json()["content"], "Ada has 1 role");
    assert_eq!(texts(&bot), ["...", "Welcome!"]);
}

/// Changes what the bot is called here
#[command]
async fn rename(ctx: Ctx, name: Option<String>) -> Result {
    use rda::http::api::UpdateMyGuildMemberRequest;
    let (guild, api) = (ctx.guild_id()?, ctx.http().api());
    let change = match name {
        Some(name) => UpdateMyGuildMemberRequest::new().nick(name),
        None => UpdateMyGuildMemberRequest::new().clear_nick(),
    };
    let own = api.update_my_guild_member(guild, change).await?;
    let known = api.get_guild_member(guild, own.user.id).await?;
    let shown = known.nick.as_deref().unwrap_or("nothing").to_owned();
    ctx.reply(format!("I am {shown}.")).await?;
    Ok(())
}

#[rda::test]
async fn the_bot_can_change_its_own_name_in_a_server() {
    let bot = TestClient::start_in([moderated()], |client| client.commands(rename)).await;
    let called = bot.slash("rename").guild(100).option("name", "Dice");
    called.send().await.assert_replied_with("I am Dice.");
    let cleared = bot.slash("rename").guild(100).send().await;
    cleared.assert_replied_with("I am nothing.");
    let elsewhere = bot.slash("rename").guild(101).send().await;
    assert!(elsewhere.error().unwrap().contains("Unknown Guild"));
}

/// Sends a picture without a description
#[command]
async fn picture(ctx: Ctx) -> Result {
    use rda::http::builders::upload::Upload;
    ctx.reply(Reply::new().file(Upload::bytes("cat.png", vec![1])))
        .await?;
    Ok(())
}

#[rda::test]
async fn the_settings_of_the_bot_count() {
    let strict = |client: ClientBuilder| client.commands(picture).strict_accessibility();
    let bot = TestClient::start(strict).await;
    let out = bot.slash("picture").send().await;
    assert!(
        out.replies()
            .all(|reply| reply.sent().unwrap().files.is_empty())
    );
    let bot = TestClient::start(|client| client.commands(picture)).await;
    let out = bot.slash("picture").send().await;
    assert_eq!(out.reply().unwrap().sent().unwrap().files.len(), 1);

    let dry = |client: ClientBuilder| client.dry_run(rda::http::dry_run::DryRun::new());
    TestClient::start(dry).await.stop().await;
}

/// Says hello
#[command]
async fn hello(ctx: Ctx) -> Result {
    ctx.reply("Hello!").await?;
    Ok(())
}

/// The main thread has no more than that on Windows, where a debug build of a
/// bot under `#[tokio::main]` runs on it.
#[test]
fn a_bot_runs_on_a_stack_of_one_mebibyte() {
    let bot = || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let bot = TestClient::start(|client| client.commands(hello)).await;
            let out = bot.slash("hello").send().await;
            out.assert_replied_with("Hello!");
            bot.stop().await;
        });
    };
    let thread = std::thread::Builder::new().stack_size(1024 * 1024);
    thread.spawn(bot).unwrap().join().unwrap();
}

#[rda::test]
async fn what_the_bot_sends_over_the_gateway_is_kept() {
    let bot = TestClient::start(|client| {
        client.on(async |_: MessageCreate, ctx: EventCtx| {
            ctx.set_presence(rda::client::BotPresence::idle().competing("the finals"))
                .await
        })
    })
    .await;
    assert_eq!(bot.gateway_requests(), Vec::<Value>::new());
    bot.say(100, LOG, 7, "hi").await;
    bot.idle().await;
    let sent = bot.gateway_requests();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["op"], 3);
    // discord: events/gateway-events.mdx, "Activity Types": 5 is competing.
    assert_eq!(
        sent[0]["d"]["activities"],
        json!([{"name": "the finals", "type": 5}])
    );
    bot.stop().await;
}

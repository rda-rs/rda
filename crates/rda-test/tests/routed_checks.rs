//! Who may click a button or send a form, and handlers that take turns.
#![cfg(feature = "gateway")]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use rda::interaction::component::ComponentCtx;
use rda::interaction::ctx::{Ctx, Target};
use rda::interaction::modal::ModalCtx;
use rda::interaction::resolved::Member;
use rda::interaction::router::ErrorCtx;
use rda::middleware::{self, Next, point};
use rda_base::time::{Clock as _, secs};
use rda_model::permissions::Permissions;
use rda_rt::tokio::RealClock;
use rda_test::bot::TestBot;
use serde_json::json;

const GUILD: u64 = 41;

async fn is_open(ctx: Ctx) -> rda::Result {
    if ctx.user_id().get() == 13 {
        rda::bail!("Not today.");
    }
    Ok(())
}

#[rda::component("panel:{page}", guild_only, user_permissions = MANAGE_GUILD, check = is_open)]
async fn panel(ctx: ComponentCtx, page: u8) -> rda::Result {
    ctx.reply(format!("Page {page}")).await?;
    Ok(())
}

#[rda::modal("panel:save", bot_permissions = MANAGE_ROLES)]
async fn save(ctx: ModalCtx) -> rda::Result {
    ctx.reply("Saved").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn only_those_a_handler_names_get_through() {
    let bot = TestBot::new(|router| router.register_component(panel).register_modal(save));
    let click = async |user: u64, permissions: Permissions| {
        let click = bot.click("panel:3", 900).guild(GUILD).user(user);
        let out = click.member_permissions(permissions).send().await;
        out.reply().unwrap().content().unwrap().to_owned()
    };
    assert_eq!(click(7, Permissions::MANAGE_GUILD).await, "Page 3");
    let refused = click(7, Permissions::SEND_MESSAGES).await;
    assert!(refused.contains("You need the Manage"), "{refused}");
    let closed = click(13, Permissions::ADMINISTRATOR).await;
    assert!(closed.contains("Not today."), "{closed}");
    let out = bot.click("panel:3", 900).user(7).send().await;
    let outside = out.reply().unwrap().content().unwrap();
    assert!(outside.contains("only works in a server"), "{outside}");

    let submit = bot.submit("panel:save", &[]).guild(GUILD);
    let out = submit
        .app_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    let refused = out.reply().unwrap().content().unwrap();
    assert!(
        refused.contains("I need the Manage Roles permission"),
        "{refused}"
    );
}

/// What the two handlers below did, in order.
static STEPS: Mutex<Vec<String>> = Mutex::new(Vec::new());

async fn slowly(what: &str) {
    STEPS.lock().unwrap().push(format!("{what} starts"));
    RealClock::new().sleep(secs(1)).await;
    STEPS.lock().unwrap().push(format!("{what} ends"));
}

#[rda::component("role:give", concurrency = per_user(1).queue().named("roles"))]
async fn give(ctx: ComponentCtx) -> rda::Result {
    slowly("give").await;
    ctx.reply("Given").await?;
    Ok(())
}

#[rda::component("role:take", concurrency = per_user(1).queue().named("roles"))]
async fn take(ctx: ComponentCtx) -> rda::Result {
    slowly("take").await;
    ctx.reply("Taken").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn buttons_with_one_named_limit_take_turns() {
    let bot = TestBot::new(|router| router.register_component(give).register_component(take));
    let (first, second) = tokio::join!(
        bot.click("role:give", 900).user(7).send(),
        bot.click("role:take", 900).user(7).send(),
    );
    assert!(first.reply().is_some() && second.reply().is_some());
    let steps = STEPS.lock().unwrap().join(", ");
    assert!(
        [
            "give starts, give ends, take starts, take ends",
            "take starts, take ends, give starts, give ends"
        ]
        .contains(&steps.as_str()),
        "{steps}"
    );
}

#[rda::command(user_menu = "Roles")]
async fn roles(ctx: Ctx, target: Target<Member>) -> rda::Result {
    ctx.reply(format!("{} has {}", target.id(), target.roles().len()))
        .await?;
    Ok(())
}

#[rda::command(user_menu = "Joined")]
async fn joined(ctx: Ctx, target: Option<Target<Member>>) -> rda::Result {
    ctx.reply(if target.is_some() { "Here" } else { "Gone" })
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_user_menu_gets_the_membership_discord_sends() {
    let bot = TestBot::new(|router| router.register(roles).register(joined));
    let member = json!({"nick": null, "roles": ["5", "6"], "joined_at": "2026-01-01T00:00:00Z",
        "flags": 0, "pending": false, "permissions": "0"});
    let answer = async |menu: &str, here: bool| {
        let mut used = bot.user_menu(menu, 77).guild(GUILD);
        if here {
            used = used.resolved("members", 77, member.clone());
        }
        used.send()
            .await
            .reply()
            .unwrap()
            .content()
            .unwrap()
            .to_owned()
    };
    assert_eq!(answer("Roles", true).await, "77 has 2");
    assert_eq!(
        answer("Roles", false).await,
        "❌ This user is not in this server."
    );
    assert_eq!(answer("Joined", true).await, "Here");
    assert_eq!(answer("Joined", false).await, "Gone");
}

/// Draws a picture
#[rda::command(concurrency = per_user(1), cooldown = per_user(mins(1)))]
async fn paint(ctx: Ctx) -> rda::Result {
    RealClock::new().sleep(secs(1)).await;
    ctx.reply("Drawn").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_use_that_finds_no_slot_costs_no_cooldown() {
    use rda::interaction::builder::CommandBuilder;
    use rda::interaction::concurrency::Concurrency;
    use rda::interaction::cooldown::Cooldown;

    // Two uses a minute: the refused one between them must not count.
    let built = CommandBuilder::slash("built", "Draws a picture")
        .concurrency(Concurrency::per_user(1))
        .cooldown(Cooldown::per_user(rda_base::time::mins(1)).uses(2))
        .handler(async |ctx: Ctx| {
            RealClock::new().sleep(secs(1)).await;
            ctx.reply("Drawn").await?;
            Ok(())
        });
    let bot = TestBot::new(|router| router.register(built).register(paint));
    let texts = async |name: &str| -> Vec<String> {
        let out = bot.slash(name).user(7).send().await;
        let texts = out.responses().iter().filter_map(|one| one.content());
        texts.map(ToOwned::to_owned).collect()
    };
    // Of two uses at once, each sees the answers to both.
    let (first, second) = tokio::join!(texts("built"), texts("built"));
    let both = [first, second].concat();
    assert!(both.contains(&"Drawn".to_owned()), "{both:?}");
    assert!(
        both.iter().any(|text| text.contains("already running")),
        "{both:?}"
    );
    assert_eq!(texts("built").await, ["Drawn"]);
    assert!(texts("built").await[0].contains("Slow down"));

    // The macro says the same: "already running", not "slow down".
    let (first, second) = tokio::join!(texts("paint"), texts("paint"));
    let both = [first, second].concat();
    assert!(
        both.iter().any(|text| text.contains("already running")),
        "{both:?}"
    );
}

#[rda::component("page:{page}", cooldown = per_user(mins(1)))]
async fn show_page(ctx: ComponentCtx, page: u8) -> rda::Result {
    ctx.reply(format!("Page {page}")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_button_of_an_old_template_says_so_and_costs_nothing() {
    let bot = TestBot::new(|router| router.register_component(show_page));
    let click = async |id: &str| {
        let out = bot.click(id, 900).user(7).send().await;
        out.reply().unwrap().content().unwrap().to_owned()
    };
    for old in ["page:next", "page:3:asc"] {
        let text = click(old).await;
        assert!(text.contains("This button is no longer valid."), "{text}");
    }
    assert_eq!(click("page:3").await, "Page 3");
}

/// Marks that it ran, then goes on.
async fn counted_click(ctx: ComponentCtx, next: Next<point::Component>) -> rda::Result {
    AROUND.lock().unwrap().push("click".to_owned());
    next.run(ctx).await
}

async fn counted_form(ctx: ModalCtx, next: Next<point::Modal>) -> rda::Result {
    AROUND.lock().unwrap().push("form".to_owned());
    next.run(ctx).await
}

/// What ran around the handlers below.
static AROUND: Mutex<Vec<String>> = Mutex::new(Vec::new());

async fn explain(ctx: ErrorCtx) -> rda::Result {
    ctx.reply(format!("Handled: {}", ctx.error())).await?;
    Ok(())
}

#[rda::component("around:click", ephemeral, middleware = counted_click, on_error = explain)]
async fn around_click(_ctx: ComponentCtx) -> rda::Result {
    rda::bail!("no seat left")
}

#[rda::modal("around:form", ephemeral, middleware = counted_form)]
async fn around_form(ctx: ModalCtx) -> rda::Result {
    ctx.reply("Saved").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_routed_handler_has_its_own_middleware_errors_and_visibility() {
    let bot = TestBot::new(|router| {
        router
            .register_component(around_click)
            .register_modal(around_form)
    });
    let out = bot.click("around:click", 900).send().await;
    let reply = out.reply().unwrap();
    assert_eq!(reply.content(), Some("Handled: no seat left"));
    assert!(reply.ephemeral());
    let out = bot.submit("around:form", &[]).send().await;
    let reply = out.reply().unwrap();
    assert_eq!(reply.content(), Some("Saved"));
    assert!(reply.ephemeral());
    assert_eq!(*AROUND.lock().unwrap(), ["click", "form"]);
}

#[tokio::test(start_paused = true)]
async fn a_built_handler_has_its_own_middleware_errors_and_visibility() {
    use rda::interaction::builder::{ComponentBuilder, ModalHandlerBuilder};

    let ran = Arc::new(AtomicU32::new(0));
    let (clicks, forms) = (Arc::clone(&ran), Arc::clone(&ran));
    let click = ComponentBuilder::new("built")
        .ephemeral()
        .on_error(explain)
        .middleware(middleware::component(
            move |ctx: ComponentCtx, next: Next<point::Component>| {
                clicks.fetch_add(1, Ordering::Relaxed);
                next.run(ctx)
            },
        ))
        .handler(async |_: ComponentCtx| rda::bail!("no seat left"));
    let form = ModalHandlerBuilder::new("built")
        .owners_only()
        .middleware(middleware::modal(
            move |ctx: ModalCtx, next: Next<point::Modal>| {
                forms.fetch_add(10, Ordering::Relaxed);
                next.run(ctx)
            },
        ))
        .handler(async |ctx: ModalCtx| {
            ctx.reply("Saved").await?;
            Ok(())
        });
    let bot = TestBot::new(|router| router.register_component(click).register_modal(form));
    let out = bot.click("built", 900).send().await;
    let reply = out.reply().unwrap();
    assert_eq!(reply.content(), Some("Handled: no seat left"));
    assert!(reply.ephemeral());
    let out = bot.submit("built", &[]).send().await;
    assert_ne!(out.reply().unwrap().content(), Some("Saved"));
    assert_eq!(ran.load(Ordering::Relaxed), 11);
}

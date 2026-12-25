//! Handlers with a parameter that is called like the handler itself.

#![cfg(feature = "gateway")]

use rda::prelude::*;
use rda_test::bot::TestBot;

/// A shared value.
struct Pages {
    count: u32,
}

/// Paints something
#[command(prefix)]
async fn color(ctx: Ctx, #[option(desc = "Its name")] color: String) -> Result {
    ctx.reply(format!("Painted {color}, {} letters.", color.len()))
        .await?;
    Ok(())
}

/// Counts to a number
#[command]
async fn count(ctx: Ctx, #[option(max = 9, default = 3)] mut count: u8) -> Result {
    count += 1;
    ctx.reply(format!("{count}")).await?;
    Ok(())
}

/// Tells how many pages there are
#[command]
async fn pages(ctx: Ctx, State(pages): State<Pages>) -> Result {
    ctx.reply(format!("{} pages", pages.count)).await?;
    Ok(())
}

/// A name that the code of the macro would like, too
#[command(prefix)]
async fn result(ctx: Ctx) -> Result {
    ctx.reply("The result.").await?;
    Ok(())
}

#[command(user_menu = "Greet")]
async fn someone(ctx: Ctx, Target(someone): Target<User>) -> Result {
    ctx.reply(format!("Hello, {}!", someone.username)).await?;
    Ok(())
}

/// A button for a page
#[component("page:{page}")]
async fn page(ctx: ComponentCtx, page: u32) -> Result {
    ctx.update(format!("Page {page}")).await?;
    Ok(())
}

/// A form about a topic
#[modal("topic:{topic}")]
async fn topic(ctx: ModalCtx, topic: u32) -> Result {
    ctx.reply(format!("Topic {topic}")).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_parameter_may_have_the_name_of_its_handler() {
    let bot = TestBot::new(|router| {
        router
            .state(Pages { count: 7 })
            .register(color)
            .register(count)
            .register(pages)
            .register(result)
            .register(someone)
            .register_component(page)
            .register_modal(topic)
    });
    let painted = bot.slash("color").option("color", "red").send().await;
    painted.assert_replied_with("Painted red, 3 letters.");
    bot.slash("count").send().await.assert_replied_with("4");
    let told = bot.slash("pages").send().await;
    told.assert_replied_with("7 pages");
    let told = bot.slash("result").send().await;
    told.assert_replied_with("The result.");

    // The handler is still a value and a type of that name.
    let id = page::id(12);
    assert_eq!(id.as_str(), "page:12");
    let clicked = bot.click(id.as_str(), 900).send().await;
    assert_eq!(clicked.reply().unwrap().content(), Some("Page 12"));
    let sent = bot.submit(topic::id(3).as_str(), &[]).send().await;
    sent.assert_replied_with("Topic 3");
}

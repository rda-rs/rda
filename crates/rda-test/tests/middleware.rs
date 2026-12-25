//! Middleware at the command, component, modal, autocomplete and outgoing
//! points, driven through `TestBot`.

#![cfg(feature = "gateway")]

use std::sync::{Arc, Mutex};

use rda::interaction::IncomingInteraction;
use rda::interaction::component::ComponentCtx;
use rda::interaction::ctx::Ctx;
use rda::interaction::router::ErrorCtx;
use rda::middleware::{self, Middleware, Next, point};
use rda::{Error, Result};
use rda_http::builders::Reply;
use rda_test::bot::TestBot;

type Log = Arc<Mutex<Vec<String>>>;

fn entries(log: &Log) -> Vec<String> {
    log.lock().unwrap().clone()
}

/// A command middleware that logs around the rest of the chain.
fn around(log: &Log, name: &'static str) -> impl Middleware<point::Command> {
    let log = Arc::clone(log);
    middleware::command(move |ctx: Ctx, next: Next<point::Command>| {
        let log = Arc::clone(&log);
        async move {
            log.lock().unwrap().push(format!("{name} before"));
            let result = next.run(ctx).await;
            log.lock().unwrap().push(format!("{name} after"));
            result
        }
    })
}

/// A route handler that logs and replies `text`.
fn answer(
    log: &Log,
    text: &'static str,
) -> impl Fn(IncomingInteraction) -> rda_base::rt::BoxFuture<'static, Result> + Send + Sync + 'static
{
    let log = Arc::clone(log);
    move |interaction: IncomingInteraction| {
        let log = Arc::clone(&log);
        Box::pin(async move {
            log.lock().unwrap().push("handler".to_owned());
            interaction
                .responder
                .reply(Reply::new().content(text))
                .await?;
            Ok(())
        })
    }
}

async fn deny(_: Ctx) -> Result {
    Err(Error::user("Only moderators can do that."))
}

/// Shows the server's info
#[rda::command(check = deny)]
async fn info(ctx: Ctx) -> Result {
    ctx.reply("Server info").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn command_middleware_run_in_order_around_the_handler() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .middleware(around(&log, "first"))
            .middleware(around(&log, "second"))
            .command("ping", answer(&log, "Pong!"))
            .component("vote:", answer(&log, "Vote counted"))
    });

    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
    assert_eq!(
        entries(&log),
        [
            "first before",
            "second before",
            "handler",
            "second after",
            "first after"
        ]
    );

    log.lock().unwrap().clear();
    let out = bot.click("vote:yes", 77).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Vote counted"));
    assert_eq!(entries(&log), ["handler"], "clicks are not commands");
}

#[tokio::test(start_paused = true)]
async fn a_command_middleware_can_reject_a_use() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .middleware(around(&log, "outer"))
            .middleware(middleware::command(async |ctx: Ctx, next| {
                if ctx.user_id().get() == 666 {
                    return Err(Error::user("Commands are paused for you."));
                }
                next.run(ctx).await
            }))
            .command("ping", answer(&log, "Pong!"))
    });

    let out = bot.slash("ping").user(666).send().await;
    let reply = out.reply().unwrap();
    assert_eq!(reply.content(), Some("❌ Commands are paused for you."));
    assert!(reply.ephemeral());
    assert_eq!(
        entries(&log),
        ["outer before", "outer after"],
        "the handler did not run"
    );

    log.lock().unwrap().clear();
    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
    assert_eq!(entries(&log), ["outer before", "handler", "outer after"]);
}

#[tokio::test(start_paused = true)]
async fn command_middleware_run_outside_the_command_checks() {
    let log = Log::default();
    let bot = TestBot::new(|router| router.middleware(around(&log, "outer")).register(info));

    let out = bot.slash("info").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ Only moderators can do that.")
    );
    assert_eq!(entries(&log), ["outer before", "outer after"]);
}

/// A component middleware with configuration, as its own type.
struct Locked {
    suffix: &'static str,
    log: Log,
}

impl Middleware<point::Component> for Locked {
    async fn call(&self, ctx: ComponentCtx, next: Next<point::Component>) -> Result {
        self.log
            .lock()
            .unwrap()
            .push(format!("clicked {}", ctx.custom_id()));
        if ctx.custom_id().ends_with(self.suffix) {
            // Stops quietly, without an answer.
            return Ok(());
        }
        next.run(ctx).await
    }
}

#[tokio::test(start_paused = true)]
async fn component_middleware_see_and_can_stop_clicks() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .middleware(Locked {
                suffix: ":locked",
                log: Arc::clone(&log),
            })
            .component("vote:", answer(&log, "Vote counted"))
            .command("ping", answer(&log, "Pong!"))
    });

    let out = bot.click("vote:yes", 77).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Vote counted"));
    assert_eq!(entries(&log), ["clicked vote:yes", "handler"]);

    log.lock().unwrap().clear();
    let out = bot.click("vote:locked", 77).send().await;
    assert_eq!(entries(&log), ["clicked vote:locked"], "no handler");
    let reply = out.reply().unwrap();
    assert!(
        reply.ephemeral(),
        "the unanswered click gets the short note"
    );
    assert_ne!(reply.content(), Some("Vote counted"));

    log.lock().unwrap().clear();
    let _ = bot.slash("ping").send().await;
    assert_eq!(entries(&log), ["handler"], "commands are not clicks");
}

#[tokio::test(start_paused = true)]
async fn outgoing_middleware_change_replies_in_order() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .middleware(middleware::outgoing(async |reply: Reply, next| {
                next.run(reply.content("from the first")).await
            }))
            .middleware(middleware::outgoing(async |reply: Reply, next| {
                // Runs after the first one: its change wins.
                next.run(reply.content("from the second").ephemeral()).await
            }))
            .command("ping", answer(&log, "Pong!"))
    });

    let out = bot.slash("ping").send().await;
    let reply = out.reply().unwrap();
    assert_eq!(reply.content(), Some("from the second"));
    assert!(reply.ephemeral());
}

#[tokio::test(start_paused = true)]
async fn an_outgoing_middleware_can_stop_a_reply() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .middleware(middleware::outgoing(async |reply: Reply, next| {
                if reply == Reply::new().content("secret") {
                    return Err(Error::user("That message can't be sent."));
                }
                next.run(reply).await
            }))
            .command("leak", answer(&log, "secret"))
            .command("ping", answer(&log, "Pong!"))
    });

    // The handler's reply is stopped; its error, a user error, gets the
    // default answer, which passes.
    let out = bot.slash("leak").send().await;
    assert_eq!(out.responses().len(), 1);
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ That message can't be sent.")
    );

    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
}

/// Waits longer than any limit below.
#[rda::command]
async fn slow(ctx: Ctx) -> rda::Result {
    let clock = std::sync::Arc::clone(ctx.http().clock());
    clock.sleep(std::time::Duration::from_secs(60)).await;
    ctx.reply("done").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_timeout_middleware_stops_slow_commands() {
    use rda::middleware::{LogCommands, Timeout};

    let kinds = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&kinds);
    let bot = TestBot::new(move |router| {
        router
            .middleware(LogCommands)
            .middleware(Timeout(std::time::Duration::from_secs(2)))
            .on_error(move |error: ErrorCtx| {
                let seen = Arc::clone(&seen);
                async move {
                    seen.lock()
                        .unwrap()
                        .push(format!("{:?}", error.error().kind()));
                    error.propagate()
                }
            })
            .register(slow)
    });
    let out = bot.slash("slow").send().await;
    let content = out.reply().unwrap().content().unwrap().to_owned();
    assert!(content.contains("Something went wrong"), "{content}");
    let kinds = kinds.lock().unwrap();
    assert_eq!(kinds.len(), 1);
    assert!(kinds[0].starts_with("HandlerTimeout"), "{kinds:?}");
}

#[tokio::test(start_paused = true)]
async fn modal_middleware_see_and_can_stop_submissions() {
    use rda::interaction::modal::ModalCtx;
    use rda::interaction::scope::Scope;

    let log = Log::default();
    let global = Arc::clone(&log);
    let scoped = Arc::clone(&log);
    let reports = Scope::new().middleware(middleware::modal(move |ctx: ModalCtx, next| {
        let log = Arc::clone(&scoped);
        async move {
            log.lock().unwrap().push("scoped".to_owned());
            if ctx
                .data()
                .is_some_and(|data| data.custom_id.ends_with(":closed"))
            {
                return Err(Error::user("Reports are closed."));
            }
            next.run(ctx).await
        }
    }));
    let bot = TestBot::new(|router| {
        router
            .middleware(middleware::modal(move |ctx: ModalCtx, next| {
                let log = Arc::clone(&global);
                async move {
                    log.lock().unwrap().push("global".to_owned());
                    next.run(ctx).await
                }
            }))
            .scoped(reports, |router| {
                router.modal("report:", answer(&log, "Report sent"))
            })
            .modal("feedback:", answer(&log, "Thanks"))
            .component("vote:", answer(&log, "Vote counted"))
    });

    let out = bot.submit("report:1", &[("text", "spam")]).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Report sent"));
    assert_eq!(entries(&log), ["global", "scoped", "handler"]);

    log.lock().unwrap().clear();
    let out = bot
        .submit("report:closed", &[("text", "spam")])
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ Reports are closed.")
    );
    assert_eq!(entries(&log), ["global", "scoped"], "no handler");

    log.lock().unwrap().clear();
    let out = bot.submit("feedback:1", &[("text", "nice")]).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Thanks"));
    assert_eq!(entries(&log), ["global", "handler"], "outside the scope");

    log.lock().unwrap().clear();
    let _ = bot.click("vote:yes", 77).send().await;
    assert_eq!(entries(&log), ["handler"], "clicks are not submissions");
}

#[tokio::test(start_paused = true)]
async fn autocomplete_middleware_can_withhold_suggestions() {
    use rda::interaction::autocomplete::{AutocompleteCtx, suggest};

    let log = Log::default();
    let record = Arc::clone(&log);
    let handled = Arc::clone(&log);
    let bot = TestBot::new(|router| {
        router
            .middleware(middleware::autocomplete(
                move |ctx: AutocompleteCtx, next| {
                    let log = Arc::clone(&record);
                    async move {
                        log.lock().unwrap().push("middleware".to_owned());
                        if ctx.guild_id().is_err() {
                            return Ok(());
                        }
                        next.run(ctx).await
                    }
                },
            ))
            .autocomplete("tag", move |interaction: IncomingInteraction| {
                let log = Arc::clone(&handled);
                async move {
                    log.lock().unwrap().push("handler".to_owned());
                    suggest(&interaction.responder, vec!["release"]).await?;
                    Ok(())
                }
            })
    });

    let out = bot
        .autocomplete("tag")
        .guild(5)
        .focused("name", "re")
        .send()
        .await;
    assert_eq!(out.suggestions().len(), 1);
    assert_eq!(entries(&log), ["middleware", "handler"]);

    log.lock().unwrap().clear();
    let out = bot.autocomplete("tag").focused("name", "re").send().await;
    assert!(out.suggestions().is_empty());
    assert_eq!(entries(&log), ["middleware"], "no handler outside servers");
}

/// An interaction middleware that blocks user 666 and logs the rest.
fn doorkeeper(log: &Log) -> impl Middleware<point::Interaction> {
    let log = Arc::clone(log);
    middleware::interaction(move |ctx: Ctx, next: Next<point::Interaction>| {
        let log = Arc::clone(&log);
        async move {
            if ctx.user_id().get() == 666 {
                return Err(Error::user("You can't use this bot."));
            }
            log.lock().unwrap().push("enter".to_owned());
            let result = next.run(ctx).await;
            log.lock().unwrap().push("leave".to_owned());
            result
        }
    })
}

#[tokio::test(start_paused = true)]
async fn interaction_middleware_run_around_everything() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .middleware(doorkeeper(&log))
            .middleware(around(&log, "command"))
            .command("ping", answer(&log, "Pong!"))
            .component("vote:", answer(&log, "Vote counted"))
    });

    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
    assert_eq!(
        entries(&log),
        [
            "enter",
            "command before",
            "handler",
            "command after",
            "leave"
        ]
    );
    log.lock().unwrap().clear();
    let out = bot.click("vote:yes", 77).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Vote counted"));
    assert_eq!(entries(&log), ["enter", "handler", "leave"]);

    log.lock().unwrap().clear();
    for out in [
        bot.slash("ping").user(666).send().await,
        bot.click("vote:yes", 77).user(666).send().await,
    ] {
        assert_eq!(
            out.reply().unwrap().content(),
            Some("❌ You can't use this bot.")
        );
    }
    assert!(entries(&log).is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_interaction_middleware_that_stops_or_fails_leaves_an_answer() {
    let log = Log::default();
    let seen = Arc::clone(&log);
    let bot = TestBot::new(|router| {
        router
            .middleware(middleware::interaction(async |ctx: Ctx, next| {
                match ctx.command_name() {
                    Some("silent") => Ok(()),
                    Some("broken") => panic!("a middleware panics"),
                    Some("late") => {
                        next.run(ctx).await?;
                        Err(Error::internal("after the answer"))
                    }
                    _ => next.run(ctx).await,
                }
            }))
            .on_error(move |ctx: ErrorCtx| {
                seen.lock().unwrap().push(ctx.error().to_string());
                async move { ctx.propagate() }
            })
            .command("late", answer(&log, "Done"))
    });
    // The note a handler without an answer gets.
    assert_eq!(bot.slash("silent").send().await.responses().len(), 1);
    // A panic is shown like any internal error.
    assert!(
        bot.slash("broken")
            .send()
            .await
            .reply()
            .unwrap()
            .content()
            .is_some()
    );
    assert_eq!(entries(&log).len(), 1, "{:?}", entries(&log));
    // Too late to answer again.
    let late = bot.slash("late").send().await;
    assert_eq!(late.reply().unwrap().content(), Some("Done"));
    assert_eq!(entries(&log)[1..], ["handler"]);
}

#[tokio::test(start_paused = true)]
async fn a_value_a_middleware_stores_reaches_the_handler() {
    use rda::interaction::ctx::Extension;

    #[derive(Debug)]
    struct Account(u32);

    async fn has_account(ctx: Ctx) -> Result {
        let account = ctx.extension::<Account>()?;
        ctx.insert_extension(Account(account.0.0 + 1));
        Ok(())
    }

    /// Shows the coins
    #[rda::command(check = has_account)]
    async fn coins(
        ctx: Ctx,
        account: Extension<Account>,
        other: Option<Extension<String>>,
    ) -> Result {
        ctx.reply(format!("{} {}", account.0.0, other.is_some()))
            .await?;
        Ok(())
    }

    let bot = TestBot::new(|router| {
        router
            .register(coins)
            .middleware(middleware::command(async |ctx: Ctx, next| {
                assert!(ctx.extension::<Account>().is_err(), "each use starts empty");
                ctx.insert_extension(Account(4));
                next.run(ctx).await
            }))
    });
    for _ in 0..2 {
        let out = bot.slash("coins").send().await;
        assert_eq!(out.reply().unwrap().content(), Some("5 false"));
    }
}

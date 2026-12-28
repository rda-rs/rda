//! Error handlers and middleware per scope, and handler timeouts reaching
//! the error handlers, driven through `TestBot`.

#![cfg(feature = "gateway")]

use std::sync::{Arc, Mutex};

use rda::error::ErrorKind;
use rda::interaction::IncomingInteraction;
use rda::interaction::autocomplete::AutocompleteCtx;
use rda::interaction::builder::{CommandBuilder, GroupBuilder};
use rda::interaction::command::Command;
use rda::interaction::ctx::Ctx;
use rda::interaction::router::{ErrorCtx, ErrorHandler};
use rda::interaction::scope::Scope;
use rda::middleware::{self, Middleware, Next, point};
use rda::{Error, Result};
use rda_http::builders::Reply;
use rda_model::command::{CommandOption, OptionKind};
use rda_test::bot::TestBot;

type Log = Arc<Mutex<Vec<String>>>;

fn entries(log: &Log) -> Vec<String> {
    log.lock().unwrap().clone()
}

/// A handler that never finishes on its own.
async fn stuck(_: IncomingInteraction) -> Result {
    std::future::pending::<()>().await;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_timed_out_handler_reaches_the_error_handler() {
    let log = Log::default();
    let seen = Arc::clone(&log);
    let bot = TestBot::new(move |router| {
        router
            .command("export", stuck)
            .on_error(move |ctx: ErrorCtx| {
                let seen = Arc::clone(&seen);
                async move {
                    if let ErrorKind::HandlerTimeout { limit, .. } = ctx.error().kind() {
                        seen.lock()
                            .unwrap()
                            .push(format!("timeout after {limit:?}"));
                        ctx.reply(Reply::new().content("The export took too long."))
                            .await?;
                        return Ok(());
                    }
                    ctx.propagate()
                }
            })
    });

    let out = bot.slash("export").send().await;
    assert_eq!(entries(&log), ["timeout after 840s"]);
    let last = out.replies().last().unwrap();
    assert_eq!(last.content(), Some("The export took too long."));
}

#[tokio::test(start_paused = true)]
async fn a_timeout_without_an_error_handler_gets_the_default_answer() {
    let bot = TestBot::new(|router| router.command("export", stuck));
    let out = bot.slash("export").send().await;
    let last = out.replies().last().unwrap();
    assert!(
        last.content().unwrap().starts_with("Something went wrong"),
        "{:?}",
        last.content()
    );
}

async fn failing(_: IncomingInteraction) -> Result {
    Err(Error::user("Not now."))
}

#[tokio::test(start_paused = true)]
async fn a_panicking_error_handler_falls_back_to_the_default_answer() {
    let bot = TestBot::new(|router| {
        router
            .command("report", failing)
            .command("ping", async |interaction: IncomingInteraction| {
                interaction
                    .responder
                    .reply(Reply::new().content("Pong!"))
                    .await?;
                Ok(())
            })
            .on_error(async |_: ErrorCtx| -> Result { panic!("error handler bug") })
    });

    let out = bot.slash("report").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("❌ Not now."));
    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
}

#[tokio::test(start_paused = true)]
async fn an_error_handler_failing_by_itself_leaves_the_original_error() {
    let bot = TestBot::new(|router| {
        router
            .command("report", failing)
            .on_error(async |_: ErrorCtx| Err(Error::internal("the log store is down")))
    });

    let out = bot.slash("report").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("❌ Not now."));
}

/// An error handler that logs `name` and hands the error on.
fn passing(log: &Log, name: &'static str) -> impl ErrorHandler {
    let log = Arc::clone(log);
    move |ctx: ErrorCtx| {
        let log = Arc::clone(&log);
        async move {
            let message = ctx.error().user_message().unwrap_or("?").to_owned();
            log.lock().unwrap().push(format!("{name}: {message}"));
            ctx.propagate()
        }
    }
}

/// An error handler that logs `name` and answers `text`.
fn answering(log: &Log, name: &'static str, text: &'static str) -> impl ErrorHandler {
    let log = Arc::clone(log);
    move |ctx: ErrorCtx| {
        let log = Arc::clone(&log);
        async move {
            log.lock().unwrap().push(name.to_owned());
            ctx.reply(Reply::new().content(text)).await?;
            Ok(())
        }
    }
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

#[tokio::test(start_paused = true)]
async fn a_scoped_error_handler_covers_the_scope_only() {
    let log = Log::default();
    let bot = TestBot::new(|router| {
        router
            .scoped(
                Scope::new().on_error(answering(&log, "plugin", "Reports are offline.")),
                |router| router.command("report", failing),
            )
            .command("ping", failing)
    });

    let out = bot.slash("report").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Reports are offline."));
    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("❌ Not now."));
    assert_eq!(entries(&log), ["plugin"]);
}

#[tokio::test(start_paused = true)]
async fn nested_scopes_wrap_middleware_and_errors_in_order() {
    let log = Log::default();
    let outer = Scope::new()
        .middleware(around(&log, "outer"))
        .on_error(passing(&log, "outer"));
    let inner = Scope::new()
        .middleware(around(&log, "inner"))
        .on_error(passing(&log, "inner"));
    let bot = TestBot::new(|router| {
        router
            .middleware(around(&log, "global"))
            .on_error(passing(&log, "global"))
            .scoped(outer, |router| {
                router.scoped(inner, |router| router.command("report", failing))
            })
    });

    let out = bot.slash("report").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("❌ Not now."));
    assert_eq!(
        entries(&log),
        [
            "global before",
            "outer before",
            "inner before",
            "inner after",
            "outer after",
            "global after",
            "inner: Not now.",
            "outer: Not now.",
            "global: Not now.",
        ]
    );
}

/// `/tag add`, failing with a user error; `add` and `group` set up the
/// subcommand and the group.
fn tag(
    add: impl FnOnce(CommandBuilder) -> CommandBuilder,
    group: impl FnOnce(GroupBuilder) -> GroupBuilder,
) -> impl Command {
    let add = add(CommandBuilder::slash("add", "Adds a tag"))
        .handler(async |_: Ctx| Err(Error::user("That tag exists already.")));
    group(GroupBuilder::new("tag", "Manages tags").subcommand(add)).build()
}

#[tokio::test(start_paused = true)]
async fn errors_pass_from_the_command_to_the_global_handler_in_order() {
    let log = Log::default();
    let command = tag(
        |add| add.on_error(passing(&log, "command")),
        |group| group.on_error(passing(&log, "group")),
    );
    let bot = TestBot::new(|router| {
        router
            .scoped(Scope::new().on_error(passing(&log, "plugin")), |router| {
                router.register(command)
            })
            .on_error(passing(&log, "global"))
    });

    let out = bot.subcommand("tag", &["add"]).send().await;
    assert_eq!(
        entries(&log),
        [
            "command: That tag exists already.",
            "group: That tag exists already.",
            "plugin: That tag exists already.",
            "global: That tag exists already.",
        ]
    );
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ That tag exists already."),
        "nobody handled it, so the default presentation answered"
    );
}

#[tokio::test(start_paused = true)]
async fn the_first_handler_returning_ok_ends_the_chain() {
    let log = Log::default();
    let command = tag(
        |add| add.on_error(passing(&log, "command")),
        |group| group.on_error(answering(&log, "group", "Pick another name.")),
    );
    let bot = TestBot::new(|router| router.register(command).on_error(passing(&log, "global")));

    let out = bot.subcommand("tag", &["add"]).send().await;
    assert_eq!(
        entries(&log),
        ["command: That tag exists already.", "group"]
    );
    let replies: Vec<_> = out.replies().map(|reply| reply.content()).collect();
    assert_eq!(replies, [Some("Pick another name.")]);
}

#[tokio::test(start_paused = true)]
async fn a_propagated_error_can_be_replaced() {
    let log = Log::default();
    let command = tag(
        |add| {
            add.on_error(async |ctx: ErrorCtx| {
                let error = ctx.into_error();
                Err(Error::user(format!(
                    "Tag error: {}",
                    error.user_message().unwrap()
                )))
            })
        },
        |group| group.on_error(passing(&log, "group")),
    );
    let bot = TestBot::new(|router| router.register(command));

    let out = bot.subcommand("tag", &["add"]).send().await;
    assert_eq!(
        entries(&log),
        ["group: Tag error: That tag exists already."]
    );
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ Tag error: That tag exists already.")
    );
}

#[tokio::test(start_paused = true)]
async fn a_panicking_error_handler_is_skipped_and_the_bot_keeps_working() {
    let log = Log::default();
    let command = tag(
        |add| add.on_error(async |_: ErrorCtx| -> Result { panic!("error handler bug") }),
        |group| group,
    );
    let bot = TestBot::new(|router| {
        router
            .register(command)
            .command("ping", async |interaction: IncomingInteraction| {
                interaction
                    .responder
                    .reply(Reply::new().content("Pong!"))
                    .await?;
                Ok(())
            })
            .on_error(passing(&log, "global"))
    });

    let out = bot.subcommand("tag", &["add"]).send().await;
    assert_eq!(
        entries(&log),
        ["global: That tag exists already."],
        "the global handler got the original error"
    );
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ That tag exists already.")
    );

    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
}

#[tokio::test(start_paused = true)]
async fn an_error_handler_failing_by_itself_passes_the_original_error_on() {
    let log = Log::default();
    let command = tag(
        |add| add.on_error(async |_: ErrorCtx| Err(Error::internal("the log store is down"))),
        |group| group.on_error(passing(&log, "group")),
    );
    let bot = TestBot::new(|router| router.register(command));

    let out = bot.subcommand("tag", &["add"]).send().await;
    assert_eq!(entries(&log), ["group: That tag exists already."]);
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ That tag exists already.")
    );
}

#[tokio::test(start_paused = true)]
async fn scoped_middleware_run_inside_the_global_ones_in_scope_order() {
    let log = Log::default();
    let command = tag(
        |add| add.middleware(around(&log, "command")),
        |group| group.middleware(around(&log, "group")),
    );
    let bot = TestBot::new(|router| {
        router
            .middleware(around(&log, "global"))
            .scoped(Scope::new().middleware(around(&log, "plugin")), |router| {
                router.register(command)
            })
    });

    bot.subcommand("tag", &["add"]).send().await;
    assert_eq!(
        entries(&log),
        [
            "global before",
            "plugin before",
            "group before",
            "command before",
            "command after",
            "group after",
            "plugin after",
            "global after",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn group_middleware_do_not_run_for_other_commands() {
    let log = Log::default();
    let command = tag(|add| add, |group| group.middleware(around(&log, "group")));
    let ping = CommandBuilder::slash("ping", "Checks the bot").handler(async |ctx: Ctx| {
        ctx.reply("Pong!").await?;
        Ok(())
    });
    let bot = TestBot::new(|router| router.register(command).register(ping));

    let out = bot.slash("ping").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong!"));
    assert!(entries(&log).is_empty(), "{:?}", entries(&log));

    bot.subcommand("tag", &["add"]).send().await;
    assert_eq!(entries(&log), ["group before", "group after"]);
}

/// Prefixes the error with `prefix` and hands it on.
fn prefixed(ctx: ErrorCtx, prefix: &str) -> Result {
    let error = ctx.into_error();
    Err(Error::user(format!(
        "{prefix}: {}",
        error.user_message().unwrap_or("?")
    )))
}

async fn note_command(ctx: ErrorCtx) -> Result {
    prefixed(ctx, "command")
}

async fn note_group(ctx: ErrorCtx) -> Result {
    prefixed(ctx, "group")
}

async fn members_only(ctx: Ctx, next: Next<point::Command>) -> Result {
    if ctx.user_id().get() == 666 {
        return Err(Error::user("Members only."));
    }
    next.run(ctx).await
}

/// Removes a note
#[rda::command(name = "remove", on_error = note_command)]
async fn note_remove(_ctx: Ctx) -> Result {
    Err(Error::user("No such note."))
}

/// Manages notes
#[rda::group(subcommands(note_remove), on_error = note_group, middleware = members_only)]
pub struct note;

/// Shows the time
#[rda::command]
async fn time(ctx: Ctx) -> Result {
    ctx.reply("It is noon.").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn macro_error_handlers_run_from_the_command_to_the_group() {
    let bot = TestBot::new(|router| router.register(note).register(time));

    let out = bot.subcommand("note", &["remove"]).send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ group: command: No such note.")
    );
}

#[tokio::test(start_paused = true)]
async fn macro_group_middleware_cover_the_group_only() {
    let bot = TestBot::new(|router| router.register(note).register(time));

    let out = bot.subcommand("note", &["remove"]).user(666).send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ group: command: Members only."),
        "the group middleware refused the use; the error went through the whole chain"
    );
    let out = bot.slash("time").user(666).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("It is noon."));
}

#[tokio::test(start_paused = true)]
async fn a_timed_out_autocomplete_request_gets_no_message() {
    let bot = TestBot::new(|router| router.autocomplete("tag", stuck));
    let out = bot.autocomplete("tag").focused("name", "re").send().await;
    // Only choices can answer an autocomplete request: no error message
    // and no "something went wrong" note is attempted.
    assert!(out.responses().is_empty(), "{:?}", out.responses());
    assert_eq!(bot.stats().timeouts, 1);
}

#[derive(rda::Args)]
struct Search {
    /// The tag
    #[option(autocomplete = tags)]
    tag: String,
}

/// Fails for one input, as a query to a database may.
async fn tags(_: AutocompleteCtx, typed: String) -> Result<Vec<(&'static str, &'static str)>> {
    if typed == "?" {
        return Err(Error::internal("the database is down"));
    }
    Ok(vec![("Rules", "rules")])
}

/// Shows a tag
#[rda::command]
async fn show(ctx: Ctx, #[option(desc = "Name", autocomplete = tags)] name: String) -> Result {
    ctx.reply(name).await?;
    Ok(())
}

/// Finds a tag
#[rda::command]
async fn find(ctx: Ctx, search: Search) -> Result {
    ctx.reply(search.tag).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_error_of_a_completer_reaches_the_error_handlers_and_suggests_nothing() {
    let log = Log::default();
    let seen = Arc::clone(&log);
    let built = CommandBuilder::slash("built", "Shows a tag")
        .option(
            CommandOption::new(OptionKind::String, "name", "The name")
                .required()
                .autocomplete(),
        )
        .autocomplete("name", tags)
        .handler(async |_: Ctx| Ok(()));
    let bot = TestBot::new(move |router| {
        router
            .register(show)
            .register(find)
            .register(built)
            .on_error(move |ctx: ErrorCtx| {
                seen.lock().unwrap().push(ctx.error().to_string());
                async move { ctx.propagate() }
            })
    });
    for (command, option) in [("show", "name"), ("find", "tag"), ("built", "name")] {
        let ask = async |typed: &str| {
            bot.autocomplete(command)
                .focused(option, typed)
                .send()
                .await
        };
        let out = ask("r").await;
        assert_eq!(out.suggestions().len(), 1, "{command}");
        assert!(entries(&log).is_empty(), "{command}");
        let out = ask("?").await;
        assert_eq!(out.responses().len(), 1, "{command} answers with a list");
        assert!(out.suggestions().is_empty(), "{command}");
        let errors = std::mem::take(&mut *log.lock().unwrap());
        assert_eq!(errors.len(), 1, "{command}: {errors:?}");
        assert!(errors[0].contains("the database is down"), "{errors:?}");
    }
}

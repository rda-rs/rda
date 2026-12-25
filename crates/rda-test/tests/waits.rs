//! Handlers waiting for clicks through their context, end to end: a
//! `Client` against a mock Discord and a fake gateway.

#![cfg(feature = "gateway")]

mod support;

use std::time::Duration;

use rda::client::Client;
use rda::interaction::ctx::{Ctx, State};
use rda_base::time::{Clock as _, mins, ms, secs};
use rda_gateway::waiter::EndReason;
use rda_model::id::GuildId;
use rda_model::secret::Token;
use support::{LIMIT, click, connected, slash};
use tokio::sync::mpsc;
use tokio::time::timeout;

/// The client's shutdown allowance: how long it waits for handlers before
/// cancelling them.
const SHUTDOWN_ALLOWANCE: Duration = Duration::from_secs(10);

/// Where handlers report what they saw.
struct Report(mpsc::UnboundedSender<String>);

impl Report {
    fn send(&self, line: impl Into<String>) {
        let _ = self.0.send(line.into());
    }
}

fn client_with(
    command: impl rda::client::IntoCommands,
) -> (Client, mpsc::UnboundedReceiver<String>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let client = Client::builder(Token::new("test.token").unwrap())
        .commands(command)
        .state(Report(sender))
        // Reaction waits need the reactions intent; a wait for an event
        // the intents never deliver fails at once.
        .listen::<rda::event::ReactionAdd>()
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    (client, receiver)
}

async fn next(received: &mut mpsc::UnboundedReceiver<String>) -> String {
    timeout(LIMIT, received.recv())
        .await
        .expect("the handler reports in time")
        .expect("the handler reports")
}

/// Asks for a confirmation
#[rda::command]
async fn confirm(ctx: Ctx, State(report): State<Report>) -> rda::Result {
    let sent = ctx.reply("Are you sure?").await?.message().await?;
    let wait = ctx
        .wait_for_component(&sent)
        .only_invoker()
        .timeout(secs(5));
    report.send("waiting");
    match wait.await? {
        Some(click) => {
            report.send(format!("clicked by {}", click.user_id()));
            click.update("Confirmed").await?;
        }
        None => report.send("timed out"),
    }
    Ok(())
}

#[tokio::test]
async fn a_command_waits_for_the_invokers_click_on_its_message() {
    let (client, mut received) = client_with(confirm);
    let mut bot = connected(&client).await;
    bot.interaction(&slash(50, 7, "confirm")).await;
    assert_eq!(next(&mut received).await, "waiting");
    // Another user's click is not taken: it goes on to the router, which
    // knows no handler for it.
    bot.interaction(&click(51, 8, 900, "confirm-yes")).await;
    bot.interaction(&click(52, 7, 900, "confirm-yes")).await;
    assert_eq!(next(&mut received).await, "clicked by 7");
    let callbacks = bot.callbacks(3).await;
    assert!(callbacks[0].contains("Are you sure?"));
    assert!(
        callbacks
            .iter()
            .any(|body| body.contains("Confirmed") && body.contains(r#""type":7"#)),
        "the click is answered with an update: {callbacks:?}"
    );
    bot.stop_within(LIMIT).await;
}

/// Asks through the reply's handle
#[rda::command]
async fn handled(ctx: Ctx, State(report): State<Report>) -> rda::Result {
    let question = ctx.reply("Proceed?").await?;
    let wait = question.wait_for_click().only_invoker().timeout(secs(5));
    report.send("waiting");
    match wait.await? {
        Some(click) => {
            report.send(format!("clicked by {}", click.user_id()));
            click.update("Proceeding").await?;
        }
        None => report.send("timed out"),
    }
    Ok(())
}

#[tokio::test]
async fn a_reply_handle_waits_for_a_click_on_its_message() {
    let (client, mut received) = client_with(handled);
    let mut bot = connected(&client).await;
    bot.interaction(&slash(50, 7, "handled")).await;
    assert_eq!(next(&mut received).await, "waiting");
    // A click on another message is not this wait's, nor is another
    // user's click on this one.
    bot.interaction(&click(51, 7, 901, "handled-yes")).await;
    bot.interaction(&click(52, 8, 900, "handled-yes")).await;
    bot.interaction(&click(53, 7, 900, "handled-yes")).await;
    assert_eq!(next(&mut received).await, "clicked by 7");
    let callbacks = bot.callbacks(4).await;
    assert!(
        callbacks
            .iter()
            .any(|body| body.contains("Proceeding") && body.contains(r#""type":7"#)),
        "the click is answered with an update: {callbacks:?}"
    );
    bot.stop_within(LIMIT).await;
}

/// Tallies clicks through the reply's handle
#[rda::command]
async fn tally(ctx: Ctx, State(report): State<Report>) -> rda::Result {
    let votes = ctx.reply("Votes: 0").await?;
    let clicks = votes.clicks().max(2).timeout(secs(5));
    report.send("waiting");
    let clicks = clicks.await?;
    for click in &clicks {
        click.defer_update().await?;
    }
    report.send(format!("{} clicks", clicks.len()));
    Ok(())
}

#[tokio::test]
async fn a_reply_handle_collects_clicks_on_its_message() {
    let (client, mut received) = client_with(tally);
    let mut bot = connected(&client).await;
    bot.interaction(&slash(50, 7, "tally")).await;
    assert_eq!(next(&mut received).await, "waiting");
    for (id, user) in [(51, 7), (52, 8)] {
        bot.interaction(&click(id, user, 900, "tally-vote")).await;
    }
    assert_eq!(next(&mut received).await, "2 clicks");
    bot.stop_within(LIMIT).await;
}

/// Asks with reactions
#[rda::command(name = "react-vote")]
async fn react_vote(ctx: Ctx, State(report): State<Report>) -> rda::Result {
    let question = ctx.reply("Ship it?").await?;
    // Anyone's reaction but the bot's own counts.
    let wait = question.wait_for_reaction(|_| true).timeout(secs(5));
    report.send("waiting");
    match wait.await? {
        Some(reaction) => report.send(format!("{} by {}", reaction.emoji, reaction.user_id)),
        None => report.send("timed out"),
    }
    Ok(())
}

/// A reaction by `user` with `emoji` on `message`, which bot user 3 wrote.
fn reaction(user: u64, message: u64, emoji: &str) -> String {
    format!(
        r#"{{"user_id": "{user}", "channel_id": "20", "message_id": "{message}",
        "guild_id": "5", "emoji": {{"id": null, "name": "{emoji}"}}, "burst": false,
        "type": 0, "message_author_id": "3"}}"#
    )
}

#[tokio::test]
async fn a_reply_handle_waits_for_a_reaction_on_its_message() {
    let (client, mut received) = client_with(react_vote);
    let mut bot = connected(&client).await;
    bot.interaction(&slash(50, 7, "react-vote")).await;
    assert_eq!(next(&mut received).await, "waiting");
    // Neither the bot's own reaction nor one on another message is taken.
    for (user, message, emoji) in [
        (3, 900, "✅"),
        (7, 901, "✅"),
        (8, 900, "❌"),
        (7, 900, "✅"),
    ] {
        bot.connection
            .dispatch("MESSAGE_REACTION_ADD", &reaction(user, message, emoji))
            .await
            .unwrap();
    }
    assert_eq!(next(&mut received).await, "❌ by 8");
    bot.stop_within(LIMIT).await;
}

/// Counts clicks
#[rda::command]
async fn counter(ctx: Ctx, State(report): State<Report>) -> rda::Result {
    ctx.reply("Clicks: 0").await?;
    let mut clicks = ctx
        .collect_components("counter-click")
        .max(2)
        .timeout(secs(5))
        .stream()?;
    report.send("waiting");
    let mut count = 0;
    while let Some(click) = clicks.next().await {
        count += 1;
        click.update(format!("Clicks: {count}")).await?;
    }
    report.send(format!("{count} {:?}", clicks.end_reason()));
    Ok(())
}

#[tokio::test]
async fn a_command_collects_clicks_until_its_maximum() {
    let (client, mut received) = client_with(counter);
    let mut bot = connected(&client).await;
    bot.interaction(&slash(50, 7, "counter")).await;
    assert_eq!(next(&mut received).await, "waiting");
    for (id, user) in [(51, 7), (52, 8), (53, 9)] {
        bot.interaction(&click(id, user, 900, "counter-click"))
            .await;
    }
    assert_eq!(
        next(&mut received).await,
        format!("2 {:?}", Some(EndReason::Max))
    );
    let callbacks = bot.callbacks(4).await;
    assert!(callbacks.iter().any(|body| body.contains("Clicks: 2")));
    assert!(!callbacks.iter().any(|body| body.contains("Clicks: 3")));
    bot.stop_within(LIMIT).await;
}

/// Waits briefly
#[rda::command]
async fn brief(ctx: Ctx, State(report): State<Report>) -> rda::Result {
    ctx.reply("Quick!").await?;
    let click = ctx
        .wait_for_component("brief-click")
        .timeout(ms(100))
        .await?;
    report.send(if click.is_some() {
        "clicked"
    } else {
        "timed out"
    });
    Ok(())
}

#[tokio::test]
async fn a_wait_without_a_click_times_out() {
    let (client, mut received) = client_with(brief);
    let mut bot = connected(&client).await;
    bot.interaction(&slash(50, 7, "brief")).await;
    assert_eq!(next(&mut received).await, "timed out");
    bot.stop_within(LIMIT).await;
}

/// Waits a long time
#[rda::command]
async fn patient(ctx: Ctx, State(report): State<Report>) -> rda::Result {
    ctx.reply("Take your time.").await?;
    let mut clicks = ctx
        .collect_components("patient-click")
        .timeout(mins(10))
        .stream()?;
    report.send("waiting");
    let click = clicks.next().await;
    report.send(format!("{} {:?}", click.is_some(), clicks.end_reason()));
    Ok(())
}

#[tokio::test]
async fn waiting_handlers_stop_waiting_when_the_client_shuts_down() {
    let (client, mut received) = client_with(patient);
    let mut bot = connected(&client).await;
    bot.interaction(&slash(50, 7, "patient")).await;
    assert_eq!(next(&mut received).await, "waiting");
    let clock = rda_rt::tokio::RealClock::new();
    let stopping = clock.mono();
    bot.stop_within(LIMIT).await;
    // The wait ended because of the shutdown: a handler still waiting when
    // the shutdown allowance runs out is cancelled and reports nothing.
    assert_eq!(
        next(&mut received).await,
        format!("false {:?}", Some(EndReason::Shutdown))
    );
    // Nor did it hold the shutdown up until that allowance: a healthy run
    // stops in milliseconds, so only the allowance itself is a fair bound
    // on a busy machine.
    let took = clock.mono().saturating_duration_since(stopping);
    assert!(
        took < SHUTDOWN_ALLOWANCE,
        "the client took {took:?} to stop"
    );
}

#[tokio::test]
async fn a_connection_the_shard_gave_up_on_is_skipped() {
    use rda_test::gateway::FakeGateway;
    use tokio::io::AsyncWriteExt;

    let gateway = FakeGateway::start().await.unwrap();
    let address = gateway.url().trim_start_matches("ws://").to_owned();
    // An attempt abandoned mid-handshake, as when a stalled shard's
    // connect timeout runs out, queues ahead of the retry.
    let mut abandoned = tokio::net::TcpStream::connect(&address).await.unwrap();
    abandoned.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
    drop(abandoned);
    let uri = http::Uri::try_from(gateway.url()).unwrap();
    let builder = tokio_websockets::ClientBuilder::from_uri(uri);
    let (client, connection) =
        tokio::join!(builder.connect(), timeout(LIMIT, support::accept(&gateway)));
    client.unwrap();
    connection.expect("the retry is accepted");
}

#[tokio::test]
async fn a_wait_ends_when_its_message_is_deleted() {
    /// Waits on its message
    #[rda::command]
    async fn doomed(ctx: Ctx, State(report): State<Report>) -> rda::Result {
        let sent = ctx.reply("Click me.").await?.message().await?;
        let mut clicks = ctx.collect_components(&sent).timeout(mins(10)).stream()?;
        report.send("waiting");
        let click = clicks.next().await;
        report.send(format!("{} {:?}", click.is_some(), clicks.end_reason()));
        Ok(())
    }

    for (event, payload) in [
        ("MESSAGE_DELETE", r#"{"id": "900", "channel_id": "20"}"#),
        (
            "MESSAGE_DELETE_BULK",
            r#"{"ids": ["899", "900"], "channel_id": "20", "guild_id": "5"}"#,
        ),
    ] {
        let (client, mut received) = client_with(doomed);
        let mut bot = connected(&client).await;
        bot.interaction(&slash(50, 7, "doomed")).await;
        assert_eq!(next(&mut received).await, "waiting");
        // Another message's end changes nothing.
        for (event, payload) in [
            ("MESSAGE_DELETE", r#"{"id": "901", "channel_id": "20"}"#),
            (event, payload),
        ] {
            bot.connection.dispatch(event, payload).await.unwrap();
        }
        assert_eq!(
            next(&mut received).await,
            format!("false {:?}", Some(EndReason::Deleted)),
            "{event}"
        );
        bot.stop_within(LIMIT).await;
    }
}

#[tokio::test]
async fn a_restarted_collection_goes_on() {
    /// Gives each click new time
    #[rda::command]
    async fn moves(ctx: Ctx, State(report): State<Report>) -> rda::Result {
        let sent = ctx.reply("Move!").await?.message().await?;
        let mut clicks = ctx.collect_components(&sent).timeout(ms(50)).stream()?;
        clicks.restart(mins(5));
        report.send("waiting");
        let click = clicks.next().await;
        clicks.restart(ms(50));
        let end = clicks.next().await;
        report.send(format!(
            "{} {} {:?}",
            click.is_some(),
            end.is_some(),
            clicks.end_reason()
        ));
        Ok(())
    }

    let (client, mut received) = client_with(moves);
    let mut bot = connected(&client).await;
    bot.interaction(&slash(50, 7, "moves")).await;
    assert_eq!(next(&mut received).await, "waiting");
    // Past the first timeout.
    rda_rt::tokio::RealClock::new().sleep(ms(200)).await;
    bot.interaction(&click(51, 7, 900, "move")).await;
    assert_eq!(
        next(&mut received).await,
        format!("true false {:?}", Some(EndReason::Timeout))
    );
    bot.stop_within(LIMIT).await;
}

#[tokio::test]
async fn an_event_handler_waits_for_a_click() {
    use rda::event::{EventCtx, ReactionAdd};
    use rda_model::id::{MessageId, UserId};

    let (sender, mut received) = mpsc::unbounded_channel::<String>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |reaction: ReactionAdd, ctx: EventCtx| {
            let sender = sender.clone();
            async move {
                let message: MessageId = reaction.message_id;
                let error = ctx
                    .wait_for_component(message)
                    .only_invoker()
                    .await
                    .expect_err("nobody invoked the handler");
                let _ = sender.send(error.to_string());
                let mut clicks = ctx
                    .collect_components(message)
                    .user(UserId::new(7).unwrap())
                    .timeout(mins(5))
                    .max(1)
                    .stream()?;
                let _ = sender.send("waiting".to_owned());
                let click = clicks.next().await.expect("a click");
                click.update("Thanks").await?;
                let _ = sender.send(format!("clicked by {}", click.user_id()));
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let mut bot = connected(&client).await;
    bot.connection
        .dispatch("MESSAGE_REACTION_ADD", &reaction(8, 900, "✅"))
        .await
        .unwrap();
    assert!(next(&mut received).await.contains("only_invoker"));
    assert_eq!(next(&mut received).await, "waiting");
    bot.interaction(&click(51, 8, 900, "ok")).await;
    bot.interaction(&click(52, 7, 900, "ok")).await;
    assert_eq!(next(&mut received).await, "clicked by 7");
    bot.stop_within(LIMIT).await;
}

#[tokio::test]
async fn interaction_middleware_see_the_clicks_waits_take() {
    use rda::interaction::ctx::Extension;
    use rda::middleware;

    struct Mark(u64);

    /// The middleware of a plugin runs for the whole bot, too.
    struct Doorkeeper;

    impl rda::plugin::Plugin for Doorkeeper {
        fn name(&self) -> &'static str {
            "doorkeeper"
        }

        fn build(self, app: &mut rda::plugin::App<'_>) -> rda::Result {
            app.middleware(middleware::interaction(async |ctx: Ctx, next| {
                if ctx.user_id().get() == 66 {
                    return Err(rda::Error::user("Blocked."));
                }
                ctx.insert_extension(Mark(ctx.user_id().get()));
                next.run(ctx).await
            }));
            Ok(())
        }
    }

    /// Waits for anyone
    #[rda::command]
    async fn anyone(ctx: Ctx, State(report): State<Report>) -> rda::Result {
        let sent = ctx.reply("Click!").await?.message().await?;
        let wait = ctx.wait_for_component(&sent).timeout(mins(5));
        let mut wait = Box::pin(std::future::IntoFuture::into_future(wait));
        // Registers the wait before the report.
        let early = std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(wait.as_mut(), cx))
        })
        .await;
        assert!(early.is_pending());
        report.send("waiting");
        let click = wait.await?.expect("a click");
        let mark: Extension<Mark> = click.extension()?;
        report.send(format!(
            "clicked by {} marked {}",
            click.user_id(),
            mark.0.0
        ));
        click.update("Done").await?;
        Ok(())
    }

    let (sender, mut received) = mpsc::unbounded_channel();
    let client = Client::builder(Token::new("test.token").unwrap())
        .commands(anyone)
        .state(Report(sender))
        .plugin(Doorkeeper)
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let mut bot = connected(&client).await;
    bot.interaction(&slash(50, 7, "anyone")).await;
    assert_eq!(next(&mut received).await, "waiting");
    bot.interaction(&click(51, 66, 900, "ok")).await;
    let callbacks = bot.callbacks(2).await;
    assert!(callbacks[1].contains("Blocked."), "{callbacks:?}");
    bot.interaction(&click(52, 8, 900, "ok")).await;
    assert_eq!(next(&mut received).await, "clicked by 8 marked 8");
    bot.stop_within(LIMIT).await;
}

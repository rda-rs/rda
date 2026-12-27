//! `Refresher` in handlers, through a `TestBot`.

#![cfg(feature = "gateway")]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rda::ext::MessageRef;
use rda::helpers::refresher::Refresher;
use rda::prelude::*;
use rda_http::route::Method;
use rda_test::bot::TestBot;
use rda_test::mock::MockResponse;

const MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";

/// How many people voted, and how often the count was loaded.
#[derive(Clone, Default)]
struct Votes {
    given: Arc<AtomicU32>,
    loaded: Arc<AtomicU32>,
}

/// Votes, and shows the votes in message 77
#[command]
async fn vote(ctx: Ctx, votes: State<Votes>, messages: State<Refresher>) -> Result {
    votes.given.fetch_add(1, Ordering::SeqCst);
    let message = MessageRef::new(ctx.channel_id(), MessageId::new(77).unwrap());
    messages.refresh(&ctx, &message, async move {
        votes.loaded.fetch_add(1, Ordering::SeqCst);
        match votes.given.load(Ordering::SeqCst) {
            13 => panic!("no luck"),
            count => Ok(Reply::new().content(format!("{count} votes"))),
        }
    })?;
    ctx.reply("Thanks!").await?;
    Ok(())
}

fn bot(refresher: &Refresher, votes: &Votes) -> TestBot {
    let (refresher, votes) = (refresher.clone(), votes.clone());
    TestBot::new(|router| router.register(vote).state(refresher).state(votes))
}

/// The texts that message 77 was given, in order.
fn shown(bot: &TestBot) -> Vec<String> {
    let edits = bot.discord().calls_to(Method::Patch, MESSAGE);
    edits
        .iter()
        .map(|call| {
            assert!(call.path_and_query.ends_with("/messages/77"));
            let body: serde_json::Value = call.json();
            body["content"].as_str().unwrap().to_owned()
        })
        .collect()
}

/// The refresher looks after no message any more.
fn is_idle(refresher: &Refresher) -> bool {
    format!("{refresher:?}").contains("messages: 0")
}

#[tokio::test(start_paused = true)]
async fn many_changes_are_shown_with_few_edits() {
    let (refresher, votes) = (Refresher::new(secs(5)), Votes::default());
    let bot = bot(&refresher, &votes);
    let clock = bot.http().clock();
    for _ in 0..10 {
        bot.slash("vote").send().await;
        clock.sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(shown(&bot), ["1 votes"], "the first one at once");
    clock.sleep(secs(5)).await;
    assert_eq!(shown(&bot), ["1 votes", "10 votes"]);
    assert_eq!(
        votes.loaded.load(Ordering::SeqCst),
        2,
        "loaded once per edit"
    );

    clock.sleep(secs(6)).await;
    assert!(is_idle(&refresher), "{refresher:?}");
    bot.slash("vote").send().await;
    clock.sleep(Duration::from_millis(100)).await;
    assert_eq!(shown(&bot).last().unwrap(), "11 votes", "at once again");
}

#[tokio::test(start_paused = true)]
async fn a_failure_ends_with_its_edit() {
    let (refresher, votes) = (Refresher::new(secs(5)), Votes::default());
    let bot = bot(&refresher, &votes);
    let clock = bot.http().clock();
    let refused = MockResponse::error(403, 50001, "Missing Access");
    bot.discord().respond(Method::Patch, MESSAGE, refused);
    bot.slash("vote").send().await;
    bot.slash("vote").send().await;
    clock.sleep(secs(6)).await;
    assert_eq!(shown(&bot), ["1 votes", "2 votes"], "the next one is tried");

    // Content that panics takes its task with it, but not the message.
    clock.sleep(secs(6)).await;
    votes.given.store(12, Ordering::SeqCst);
    bot.slash("vote").send().await;
    clock.sleep(secs(1)).await;
    assert!(is_idle(&refresher), "{refresher:?}");
    bot.slash("vote").send().await;
    clock.sleep(secs(1)).await;
    assert_eq!(shown(&bot).last().unwrap(), "14 votes");
}

#[tokio::test(start_paused = true)]
async fn a_deleted_message_is_forgotten_once() {
    for (code, text) in [(10008, "Unknown Message"), (10003, "Unknown Channel")] {
        let forgotten = Arc::new(Mutex::new(Vec::new()));
        let refresher = Refresher::new(secs(5)).on_gone({
            let forgotten = Arc::clone(&forgotten);
            move |message| {
                let forgotten = Arc::clone(&forgotten);
                async move {
                    forgotten.lock().unwrap().push(message.id.get());
                    Err(Error::internal("the database is away"))
                }
            }
        });
        let votes = Votes::default();
        let bot = bot(&refresher, &votes);
        let clock = bot.http().clock();
        bot.slash("vote").send().await;
        clock.sleep(secs(1)).await;
        assert!(forgotten.lock().unwrap().is_empty());
        bot.discord()
            .respond(Method::Patch, MESSAGE, MockResponse::error(404, code, text));
        // Both wait for the interval, and are done with one edit.
        bot.slash("vote").send().await;
        bot.slash("vote").send().await;
        clock.sleep(secs(20)).await;
        assert_eq!(*forgotten.lock().unwrap(), [77]);
        assert_eq!(shown(&bot), ["1 votes", "3 votes"]);
        assert!(is_idle(&refresher), "{refresher:?}");
    }
}

/// Shows message 5 of a channel that is gone in message 77
#[command]
async fn copy(ctx: Ctx, messages: State<Refresher>) -> Result {
    let shown = MessageRef::new(ctx.channel_id(), MessageId::new(77).unwrap());
    let other = MessageRef::new(ctx.channel_id(), MessageId::new(5).unwrap());
    let http = ctx.http().clone();
    messages.refresh(&ctx, &shown, async move {
        let other = http.api().get_message(other.channel_id, other.id).await?;
        Ok(Reply::new().content(other.content.to_string()))
    })?;
    ctx.reply("Soon.").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn another_message_that_is_gone_is_not_the_refreshed_one() {
    let refresher = Refresher::new(secs(5)).on_gone(|_| async { panic!("it still exists") });
    let bot = {
        let refresher = refresher.clone();
        TestBot::new(|router| router.register(copy).state(refresher))
    };
    let gone = MockResponse::error(404, 10008, "Unknown Message");
    bot.discord().respond(Method::Get, MESSAGE, gone);
    bot.slash("copy").send().await;
    bot.http().clock().sleep(secs(20)).await;
    assert_eq!(bot.discord().calls_to(Method::Get, MESSAGE).len(), 1);
    assert!(is_idle(&refresher), "{refresher:?}");
}

#[tokio::test(start_paused = true)]
async fn a_message_out_of_sight_is_not_forgotten() {
    let refresher = Refresher::new(secs(5)).on_gone(|_| async { panic!("it still exists") });
    let bot = bot(&refresher, &Votes::default());
    let refused = MockResponse::error(403, 50001, "Missing Access");
    bot.discord().respond(Method::Patch, MESSAGE, refused);
    bot.slash("vote").send().await;
    bot.http().clock().sleep(secs(6)).await;
    bot.slash("vote").send().await;
    bot.http().clock().sleep(secs(1)).await;
    assert_eq!(shown(&bot), ["1 votes", "2 votes"], "the next one is tried");
}

/// Works until the bot shuts down, or for ever
#[command]
async fn work(ctx: Ctx, stubborn: bool) -> Result {
    let stop = ctx.cancelled();
    ctx.spawn(async move {
        stop.await;
        if stubborn {
            std::future::pending::<()>().await;
        }
    });
    ctx.reply("Working.").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_shows_the_last_change() {
    let (refresher, votes) = (Refresher::new(secs(3600)), Votes::default());
    let bot = bot(&refresher, &votes);
    for _ in 0..3 {
        bot.slash("vote").send().await;
    }
    assert_eq!(shown(&bot), ["1 votes"]);
    assert!(bot.shut_down().await, "an hour is not waited for");
    assert_eq!(shown(&bot), ["1 votes", "3 votes"]);
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_tells_whether_all_work_ended() {
    for stubborn in [false, true] {
        let bot = TestBot::new(|router| router.register(work));
        let answer = bot.slash("work").option("stubborn", stubborn).send().await;
        assert_eq!(answer.reply().unwrap().content(), Some("Working."));
        assert_eq!(bot.shut_down().await, !stubborn);
    }
}

use std::sync::Mutex;

use rda_base::time::Wall;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};

use super::*;
use crate::error::Error;

fn ctx(cron: &str) -> ScheduledCtx {
    let clock = Arc::new(TestClock::new(Wall::from_unix_millis(1_800_000_000_000)));
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _limiter) = Http::builder(Token::new("abc.def").unwrap())
        .build(&runtime, clock)
        .unwrap();
    ScheduledCtx::new(
        http,
        cron,
        Timestamp::from_unix_millis(1_800_000_000_000).unwrap(),
    )
}

#[tokio::test]
async fn schedules_run_their_handlers_in_order() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let entry = |name: &'static str| {
        let log = Arc::clone(&log);
        move |ctx: ScheduledCtx| {
            let log = Arc::clone(&log);
            async move {
                log.lock()
                    .unwrap()
                    .push((name, ctx.cron().to_owned(), ctx.scheduled_at()));
                Ok(())
            }
        }
    };
    let triggers = CronTriggers::new()
        .on("*/30 * * * *", entry("summary"))
        .on("0 4 * * *", entry("cleanup"))
        .on("*/30  *  * * *", entry("stats"));
    assert_eq!(
        triggers.crons().collect::<Vec<_>>(),
        ["*/30 * * * *", "0 4 * * *"]
    );
    assert_eq!(format!("{triggers:?}"), r#"["*/30 * * * *", "0 4 * * *"]"#);

    assert_eq!(triggers.run(ctx("*/30 * * * *")).await.unwrap(), 2);
    let names: Vec<_> = log.lock().unwrap().iter().map(|entry| entry.0).collect();
    assert_eq!(names, ["summary", "stats"]);
    assert_eq!(log.lock().unwrap()[0].1, "*/30 * * * *");
    assert_eq!(
        log.lock().unwrap()[0].2,
        Timestamp::from_unix_millis(1_800_000_000_000).unwrap()
    );
    assert_eq!(triggers.run(ctx(" 0 4 * * * ")).await.unwrap(), 1);
    assert_eq!(triggers.run(ctx("0 5 * * *")).await.unwrap(), 0);
}

#[tokio::test]
async fn every_handler_runs_and_the_first_error_is_returned() {
    let ran = Arc::new(Mutex::new(0));
    let counted = {
        let ran = Arc::clone(&ran);
        move |_: ScheduledCtx| {
            let ran = Arc::clone(&ran);
            async move {
                *ran.lock().unwrap() += 1;
                Ok(())
            }
        }
    };
    let triggers = CronTriggers::new()
        .on("0 * * * *", |_| async { Err(Error::internal("first")) })
        .on("0 * * * *", counted)
        .on("0 * * * *", |_| async { Err(Error::internal("second")) });
    let error = triggers.run(ctx("0 * * * *")).await.unwrap_err();
    assert!(error.to_string().contains("first"), "{error}");
    assert_eq!(*ran.lock().unwrap(), 1);
}

#[tokio::test]
async fn scheduled_handlers_send_at_background_priority_by_default() {
    let seen = Arc::new(Mutex::new(None));
    let noted = Arc::clone(&seen);
    let triggers = CronTriggers::new().on("0 * * * *", move |_| {
        let noted = Arc::clone(&noted);
        async move {
            *noted.lock().unwrap() = Some(Priority::current());
            Ok(())
        }
    });
    triggers.run(ctx("0 * * * *")).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), Some(Some(Priority::Background)));
}

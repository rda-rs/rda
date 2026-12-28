//! What tasks and jobs reach of the client that runs them: its commands,
//! its shards, its persistent Views and the events it receives.
#![cfg(all(feature = "gateway", not(target_arch = "wasm32")))]

use std::sync::{Arc, Mutex};

use rda::crypto::{CustomIdSigner, SigningKey};
use rda::prelude::*;
use rda_base::time::Wall;
use rda_http::route::Method;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::client::{TestClient, TestGuild};
use rda_test::mock::MockDiscord;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

const GUILD: u64 = 500;
const CHANNEL: u64 = 20;

/// What the runs saw, and when one of them waits.
#[derive(Default)]
struct Seen {
    lines: Mutex<Vec<String>>,
    waiting: Notify,
}

impl Seen {
    fn note(&self, line: String) {
        self.lines.lock().unwrap().push(line);
    }

    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

#[derive(Serialize, Deserialize)]
struct Tally {
    count: u32,
}

#[view(persistent)]
impl Tally {
    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("Count: {}", self.count));
        ui.button("Add", Self::add);
    }

    #[action]
    async fn add(&mut self, _ctx: ComponentCtx) -> Result {
        self.count += 1;
        Ok(())
    }
}

fn signer() -> CustomIdSigner {
    let key = SigningKey::new('A', &[7; 32]).unwrap();
    CustomIdSigner::new(key, Arc::new(RealClock::new()))
}

fn guild() -> TestGuild {
    TestGuild::new(GUILD).channel(CHANNEL, "general")
}

/// Posts a tally
#[task(every = hours(1), start_after = hours(1))]
async fn post(ctx: TaskCtx) -> Result {
    let views = ctx.persistent_views(GuildId::new(GUILD))?;
    let reply = views.render(&Tally { count: 4 }, None).await?;
    let channel = ChannelId::new(CHANNEL).unwrap();
    channel.send(&ctx, reply).await?;
    Ok(())
}

/// Posts a tally
#[job]
async fn post_later(ctx: JobCtx, Job(count): Job<u32>) -> Result {
    let views = ctx.persistent_views(GuildId::new(GUILD))?;
    let reply = views.render(&Tally { count }, None).await?;
    let channel = ChannelId::new(CHANNEL).unwrap();
    channel.send(&ctx, reply).await?;
    let seen = ctx.state::<Arc<Seen>>()?;
    seen.note(format!(
        "{} commands, {} shards",
        ctx.commands().len(),
        ctx.shards().len()
    ));
    Ok(())
}

/// Posts a tally in a minute
#[command]
async fn later(ctx: Ctx, State(jobs): State<Jobs>) -> Result {
    jobs.enqueue(post_later, 8).after(mins(1)).await?;
    ctx.reply("Soon.").await?;
    Ok(())
}

/// Clicks the button of the last message the bot sent, and gives the text
/// it has then.
async fn add_one(bot: &TestClient) -> String {
    let sent = bot.discord().sent_messages();
    let button = sent.last().unwrap().button("Add").unwrap();
    let id = button.custom_id.clone().unwrap();
    let clicked = bot.click(&id, 900).guild(GUILD).user(8).send().await;
    clicked.reply().unwrap().content().unwrap().to_owned()
}

#[rda::test]
async fn tasks_and_jobs_send_persistent_views() {
    let seen = Arc::<Seen>::default();
    let state = Arc::clone(&seen);
    let bot = TestClient::start_in([guild()], |client| {
        client
            .custom_id_signer(signer())
            .store(Store::in_memory())
            .state(state)
            .view::<Tally>()
            .tasks(post)
            .jobs(post_later)
            .commands(later)
    })
    .await;
    let asked = || {
        bot.discord()
            .calls_to(Method::Get, "/applications/@me")
            .len()
    };
    let at_start = asked();
    bot.run_task("post").await;
    assert_eq!(add_one(&bot).await, "Count: 5");

    bot.slash("later").send().await;
    bot.advance(mins(2)).await;
    assert_eq!(seen.lines(), ["1 commands, 1 shards"]);
    assert_eq!(add_one(&bot).await, "Count: 9");
    assert_eq!(asked(), at_start, "the start told the application");
    bot.stop().await;
}

/// Waits for a message of user 7, and for any two messages
#[task(every = hours(1), start_after = hours(1))]
async fn listen(ctx: TaskCtx) -> Result {
    let seen = ctx.state::<Arc<Seen>>()?;
    let answer = ctx
        .wait_for(|message: &MessageCreate| message.author.id.get() == 7)
        .timeout(mins(1));
    let all = ctx
        .collect(|_: &MessageCreate| true)
        .max(2)
        .timeout(mins(1));
    seen.waiting.notify_one();
    let answer = answer.await?.map(|message| message.author.id.get());
    let all = all.await?.len();
    seen.note(format!("{answer:?} of {all}"));
    Ok(())
}

#[rda::test]
async fn a_task_waits_for_events() {
    let seen = Arc::<Seen>::default();
    let state = Arc::clone(&seen);
    let bot = TestClient::start_in([guild()], |client| {
        client.state(state).tasks(listen).listen::<MessageCreate>()
    })
    .await;
    tokio::join!(bot.run_task("listen"), async {
        seen.waiting.notified().await;
        bot.say(GUILD, CHANNEL, 8, "Not me").await;
        bot.say(GUILD, CHANNEL, 7, "Me").await;
    });
    assert_eq!(seen.lines(), ["Some(7) of 2"]);
    bot.stop().await;
}

/// Looks at what a job reaches without a client
#[job]
async fn alone(ctx: JobCtx, Job(_): Job<()>) -> Result {
    let seen = ctx.state::<Arc<Seen>>()?;
    seen.note(format!(
        "{} {} {:?}",
        ctx.commands().len(),
        ctx.shards().len(),
        ctx.latency()
    ));
    let views = ctx.persistent_views(None).unwrap_err();
    seen.note(views.to_string());
    let waited = ctx.wait_for(|_: &MessageCreate| true).await;
    seen.note(waited.unwrap_err().to_string());
    let collected = ctx.collect(|_: &MessageCreate| true).await;
    seen.note(collected.unwrap_err().to_string());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_job_without_a_client_is_told_what_it_lacks() {
    let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
    let discord = MockDiscord::new();
    let (http, _limiter) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &TokioRuntime::new(TaskTracker::new()),
            Arc::new(clock.clone()),
        )
        .unwrap();
    let jobs = Jobs::new(Store::in_memory_with_clock(Arc::new(clock))).register(alone);
    let seen = Arc::<Seen>::default();

    jobs.enqueue(alone, ()).await.unwrap();
    let drain = jobs.drain(http).state(Arc::clone(&seen)).state(signer());
    assert_eq!(drain.run().await.unwrap().handled, 1);
    let lines = seen.lines();
    assert_eq!(lines.len(), 4, "{lines:?}");
    assert_eq!(lines[0], "0 0 None");
    for line in &lines[1..] {
        assert!(line.contains("this job is not run by a client"), "{line}");
    }
    assert!(discord.calls().is_empty(), "nothing is asked of Discord");
}

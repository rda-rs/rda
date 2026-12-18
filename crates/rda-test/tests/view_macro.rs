//! `#[view]` and `#[action]`: generated actions, method paths, extractors
//! and persistent Views, driven through `TestBot`.

#![cfg(feature = "gateway")]

use std::sync::Arc;

use rda::interaction::router::Router;
use rda::prelude::*;
use rda_base::time::Wall;
use rda_rt::crypto::{CustomIdSigner, SigningKey};
use rda_rt::test::TestClock;
use rda_test::bot::{TestBot, TestOutcome};

const MESSAGE: u64 = 900;

/// How far one step moves the counter.
struct Step(i64);

struct Counter {
    count: i64,
}

#[view]
impl Counter {
    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("Count: {}", self.count));
        ui.button("+1", Self::inc).button("-1", Self::dec);
        ui.button_with(CounterAction::Jump, |id| Button::danger("Jump", id));
    }

    /// Adds one.
    #[action]
    async fn inc(&mut self, _ctx: ComponentCtx) -> Result {
        self.count += 1;
        Ok(())
    }

    #[action]
    async fn dec(&mut self, _ctx: ComponentCtx) -> Result {
        ensure!(self.count > 0, "The count cannot go below zero.");
        self.count -= 1;
        Ok(())
    }

    /// Moves by the shared step, read with an extractor.
    #[action]
    async fn jump(&mut self, _ctx: ComponentCtx, State(step): State<Step>) -> Result {
        self.count += step.0;
        Ok(())
    }
}

/// Opens a counter
#[command]
async fn counter(ctx: Ctx) -> Result {
    ctx.reply_view(Counter { count: 0 }).await?;
    Ok(())
}

/// A View whose render names a method that is not an action.
struct Broken;

#[view]
impl Broken {
    fn render(&self, ui: &mut Ui<Self>) {
        ui.button("Go", Self::helper);
    }

    #[action]
    async fn go(&mut self, _ctx: ComponentCtx) -> Result {
        Ok(())
    }

    async fn helper(&mut self, _ctx: ComponentCtx) -> Result {
        Ok(())
    }
}

/// Opens a broken View
#[command]
async fn broken(ctx: Ctx) -> Result {
    ctx.reply_view(Broken).await?;
    Ok(())
}

/// The custom ID of button `index` in the first row of the message
/// `outcome` sent.
fn button(outcome: &TestOutcome, index: usize) -> String {
    let message = outcome.reply().and_then(|reply| reply.message()).unwrap();
    message
        .pointer(&format!("/components/0/components/{index}/custom_id"))
        .and_then(serde_json::Value::as_str)
        .expect("the message has the button")
        .to_owned()
}

#[tokio::test(start_paused = true)]
async fn a_view_block_runs_its_actions() {
    let bot = TestBot::new(|router: Router| router.state(Step(10)).register(counter));
    let opened = bot.slash("counter").send().await;
    assert_eq!(opened.reply().unwrap().content(), Some("Count: 0"));
    let (inc, dec, jump) = (button(&opened, 0), button(&opened, 1), button(&opened, 2));
    assert!(
        inc.ends_with(":inc") && jump.ends_with(":jump"),
        "{inc} {jump}"
    );

    let clicked = bot.click(&inc, MESSAGE).send().await;
    assert_eq!(clicked.reply().unwrap().content(), Some("Count: 1"));
    let clicked = bot.click(&jump, MESSAGE).send().await;
    assert_eq!(clicked.reply().unwrap().content(), Some("Count: 11"));

    // An action's error is shown like a command's; the count stays.
    for _ in 0..11 {
        bot.click(&dec, MESSAGE).send().await;
    }
    let refused = bot.click(&dec, MESSAGE).send().await;
    let reply = refused.reply().unwrap();
    assert!(reply.ephemeral());
    assert_eq!(reply.content(), Some("❌ The count cannot go below zero."));
}

#[tokio::test(start_paused = true)]
async fn a_method_without_action_fails_the_render() {
    let bot = TestBot::new(|router: Router| router.register(broken));
    let outcome = bot.slash("broken").send().await;
    let reply = outcome.reply().unwrap();
    assert!(reply.ephemeral());
    assert!(
        reply.content().unwrap().starts_with("Something went wrong"),
        "{:?}",
        reply.content()
    );
}

#[test]
fn generated_actions_round_trip() {
    let mut text = String::new();
    CounterAction::Jump.write(&mut text);
    assert_eq!(text, "jump");
    assert_eq!(CounterAction::parse("dec"), Some(CounterAction::Dec));
    assert_eq!(CounterAction::parse("reset"), None);
}

#[derive(ViewAction, Debug, PartialEq)]
enum Step2 {
    Next,
    GoBack,
}

#[test]
fn derived_actions_use_snake_case() {
    let mut text = String::new();
    Step2::GoBack.write(&mut text);
    assert_eq!(text, "go_back");
    assert_eq!(Step2::parse("next"), Some(Step2::Next));
}

mod persistent {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize)]
    struct Tally {
        count: u32,
    }

    #[view(persistent, name = "tally", version = 2)]
    impl Tally {
        fn render(&self, ui: &mut Ui<Self>) {
            ui.content(format!("Tally: {}", self.count));
            ui.button("+1", Self::add);
        }

        #[action]
        async fn add(&mut self, _ctx: ComponentCtx) -> Result {
            self.count += 1;
            Ok(())
        }

        fn ttl(&self) -> Duration {
            mins(10)
        }
    }

    /// Opens a tally
    #[command]
    async fn tally(ctx: Ctx) -> Result {
        ctx.reply_persistent_view(Tally { count: 0 }).await?;
        Ok(())
    }

    #[tokio::test(start_paused = true)]
    async fn a_persistent_view_block_survives_a_restart() {
        assert_eq!(<Tally as PersistentView>::NAME, "tally");
        assert_eq!(<Tally as PersistentView>::VERSION, 2);
        let clock = TestClock::new(Wall::from_unix_millis(1_800_000_000_000));
        let signer = CustomIdSigner::new(
            SigningKey::new('A', &[3; 32]).unwrap(),
            Arc::new(clock.clone()),
        );
        let bot = |signer: CustomIdSigner| {
            TestBot::new(move |router: Router| router.state(signer).view::<Tally>().register(tally))
        };
        let first = bot(signer.clone());
        let opened = first.slash("tally").send().await;
        let id = button(&opened, 0);
        assert!(id.starts_with("P:"), "{id}");
        drop(first);

        let second = bot(signer);
        let clicked = second.click(&id, MESSAGE).send().await;
        assert_eq!(clicked.reply().unwrap().content(), Some("Tally: 1"));
    }
}

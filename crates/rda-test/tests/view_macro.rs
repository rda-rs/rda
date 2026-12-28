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
    Cell(u8, i8),
    Named(UserId, String),
}

#[test]
fn derived_actions_use_snake_case() {
    let mut text = String::new();
    Step2::GoBack.write(&mut text);
    assert_eq!(text, "go_back");
    assert_eq!(Step2::parse("next"), Some(Step2::Next));
}

#[test]
fn derived_actions_carry_data() {
    let round_trip = |action: Step2, expected: &str| {
        let mut text = String::new();
        action.write(&mut text);
        assert_eq!(text, expected);
        assert_eq!(Step2::parse(&text), Some(action));
    };
    round_trip(Step2::Cell(2, -1), "cell.2.-1");
    let user = UserId::new(7).unwrap();
    round_trip(Step2::Named(user, "a.b.c".to_owned()), "named.7.a.b.c");
    for wrong in ["cell", "cell.2", "cell.2.1.0", "cell.900.0", "cells.1.1"] {
        assert_eq!(Step2::parse(wrong), None, "{wrong}");
    }
}

/// A board both players may click, and nobody else.
struct Board {
    players: [u64; 2],
    cells: [u8; 3],
    note: String,
}

#[view(timeout = secs(60))]
impl Board {
    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("{:?} {}", self.cells, self.note));
        for column in 0..3 {
            ui.button("x", BoardAction::Put(column));
        }
        ui.button("End", Self::end);
    }

    #[check]
    fn players_only(&self, ctx: &ComponentCtx) -> Result {
        ensure!(
            self.players.contains(&ctx.user_id().get()),
            "You are not playing."
        );
        Ok(())
    }

    #[action(column)]
    async fn put(&mut self, _ctx: ComponentCtx, column: u8, State(step): State<Step>) -> Result {
        let cell = self.cells.get_mut(usize::from(column));
        *cell.or_user("There is no such cell.")? += u8::try_from(step.0).unwrap();
        Ok(())
    }

    #[action]
    async fn end(&mut self, ctx: ComponentCtx) -> Result {
        self.note = "over".to_owned();
        ctx.close_view()
    }

    #[on_timeout]
    async fn late(&mut self, _ctx: ViewTimeout) -> Result {
        self.note = "late".to_owned();
        Ok(())
    }
}

/// Lets a test get at the handle the command got.
#[derive(Clone, Default)]
struct Handles(Arc<std::sync::Mutex<Option<ViewHandle<Board>>>>);

impl Handles {
    fn board(&self) -> ViewHandle<Board> {
        self.0.lock().unwrap().clone().unwrap()
    }
}

/// Opens a board
#[command]
async fn duel(ctx: Ctx, State(handles): State<Handles>) -> Result {
    let board = Board {
        players: [1, 2],
        cells: [0; 3],
        note: String::new(),
    };
    let handle = ctx.reply_view(board).anyone().await?;
    *handles.0.lock().unwrap() = Some(handle);
    Ok(())
}

fn board_bot() -> (TestBot, Handles) {
    let handles = Handles::default();
    let state = handles.clone();
    let bot = TestBot::new(|router: Router| router.state(Step(3)).state(state).register(duel));
    (bot, handles)
}

#[tokio::test(start_paused = true)]
async fn a_check_decides_who_acts_and_a_button_carries_its_cell() {
    let (bot, _handles) = board_bot();
    let opened = bot.slash("duel").user(1).send().await;
    let middle = button(&opened, 1);
    assert!(middle.ends_with(":put.1"), "{middle}");

    let clicked = bot.click(&middle, MESSAGE).user(2).send().await;
    assert_eq!(clicked.reply().unwrap().content(), Some("[0, 3, 0] "));
    let refused = bot.click(&middle, MESSAGE).user(3).send().await;
    let reply = refused.reply().unwrap();
    assert!(reply.ephemeral());
    assert_eq!(reply.content(), Some("❌ You are not playing."));

    // A made-up cell reaches the action, which refuses it.
    let wrong = middle.replace("put.1", "put.9");
    let refused = bot.click(&wrong, MESSAGE).user(1).send().await;
    let reply = refused.reply().unwrap();
    assert_eq!(reply.content(), Some("❌ There is no such cell."));
}

#[tokio::test(start_paused = true)]
async fn a_refused_click_does_not_keep_a_view_open() {
    use rda_base::time::Clock as _;

    for (user, open) in [(1, true), (3, false)] {
        let clock = rda_rt::tokio::RealClock::new();
        let (bot, handles) = board_bot();
        let opened = bot.slash("duel").user(1).send().await;
        let first = button(&opened, 0);
        clock.sleep(secs(40)).await;
        bot.click(&first, MESSAGE).user(user).send().await;
        assert!(handles.board().is_open());
        clock.sleep(secs(30)).await;
        assert_eq!(handles.board().is_open(), open, "clicked by {user}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_view_changes_from_outside_its_actions() {
    let (bot, handles) = board_bot();
    let opened = bot.slash("duel").user(1).send().await;
    let (first, end) = (button(&opened, 0), button(&opened, 3));
    let handle = handles.board();
    assert!(handle.is_open());

    assert!(handle.update(|board| board.cells[2] = 9).await.unwrap());
    let clicked = bot.click(&first, MESSAGE).user(1).send().await;
    assert_eq!(clicked.reply().unwrap().content(), Some("[3, 0, 9] "));

    // The one who waits sees the state the last action left.
    let waiting = tokio::spawn({
        let handle = handle.clone();
        async move {
            handle.closed().await;
            handle.read(|board| board.note.clone()).await.unwrap()
        }
    });
    bot.click(&end, MESSAGE).user(2).send().await;
    assert_eq!(waiting.await.unwrap(), "over");
    assert!(!handle.is_open());
    assert!(!handle.update(|board| board.cells[0] = 0).await.unwrap());
    assert_eq!(handle.read(|board| board.cells[0]).await.unwrap(), 3);
    handle.close().await.unwrap();
}

/// A private panel that stays open for an hour.
struct Panel {
    count: u32,
}

#[view(timeout = hours(1))]
impl Panel {
    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("Count: {}", self.count))
            .button("+1", Self::add);
    }

    #[action]
    async fn add(&mut self, _ctx: ComponentCtx) -> Result {
        self.count += 1;
        Ok(())
    }
}

type PanelHandle = Arc<std::sync::Mutex<Option<ViewHandle<Panel>>>>;

/// Opens a private panel
#[command]
async fn private(ctx: Ctx, State(kept): State<PanelHandle>) -> Result {
    let handle = ctx.reply_view(Panel { count: 0 }).ephemeral().await?;
    *kept.lock().unwrap() = Some(handle);
    Ok(())
}

/// An ephemeral message cannot be edited once its token expired, but the
/// next click brings a new one: the View must still be there.
#[tokio::test(start_paused = true)]
async fn a_private_view_outlives_its_token() {
    let kept = PanelHandle::default();
    let state = kept.clone();
    let bot = TestBot::new(|router: Router| router.state(state).register(private));
    let opened = bot.slash("private").user(1).send().await;
    let add = button(&opened, 0);
    let handle = kept.lock().unwrap().clone().unwrap();

    tokio::time::advance(mins(20)).await;
    assert!(handle.update(|panel| panel.count = 5).await.unwrap());
    assert!(handle.is_open());
    let clicked = bot.click(&add, MESSAGE).user(1).send().await;
    assert_eq!(clicked.reply().unwrap().content(), Some("Count: 6"));
}

#[tokio::test(start_paused = true)]
async fn a_view_closes_from_outside_or_when_its_time_is_over() {
    let (bot, handles) = board_bot();
    let opened = bot.slash("duel").user(1).send().await;
    let first = button(&opened, 0);
    let handle = handles.board();
    handle.close().await.unwrap();
    handle.closed().await;
    assert_eq!(handle.read(|board| board.note.clone()).await.unwrap(), "");
    let late = bot.click(&first, MESSAGE).user(1).send().await;
    assert_eq!(late.reply().unwrap().content(), Some("This menu expired."));

    bot.slash("duel").user(1).send().await;
    let handle = handles.board();
    handle.closed().await;
    assert_eq!(
        handle.read(|board| board.note.clone()).await.unwrap(),
        "late"
    );
    assert!(handle.message().is_none());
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

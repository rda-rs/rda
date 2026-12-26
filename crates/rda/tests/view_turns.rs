//! Clicks on one in-memory View take turns: what the next one, the
//! timeout and other handlers see while an action runs.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use rda::__private::{InteractionWorker, WorkerConfig};
use rda::interaction::IncomingInteraction;
use rda::interaction::component::ComponentCtx;
use rda::interaction::ctx::Ctx;
use rda::interaction::router::Router;
use rda::interaction::view::{Ui, View, ViewTimeout, Views};
use rda_base::time::{Clock, Wall};
use rda_gateway::shard::interaction::InteractionFrame;
use rda_gateway::waiter::Registry;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";
const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";
const SENT: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/{message_id}";
const MESSAGE: &str = r#"{"id": "9", "channel_id": "10", "author": {"id": "2", "username": "a",
    "discriminator": "0"}, "content": "hi", "timestamp": "2026-01-01T00:00:00Z",
    "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
    "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0}"#;

const TIMEOUT: Duration = Duration::from_secs(60);

struct Counter {
    count: u32,
    /// The custom ID of the action `add`.
    add: Arc<Mutex<String>>,
    timeouts: Arc<AtomicU32>,
}

impl View for Counter {
    type Action = String;

    fn render(&self, ui: &mut Ui<Self>) {
        *self.add.lock().unwrap() = ui.custom_id("add");
        ui.content(format!("count: {}", self.count));
        ui.buttons([("+1", "add"), ("Slow", "slow"), ("Reset", "reset")]);
        ui.button("Close", "close");
    }

    async fn on_action(&mut self, ctx: ComponentCtx, action: String) -> rda::Result {
        match action.as_str() {
            "slow" => {
                RealClock::new().sleep(TIMEOUT * 2).await;
                self.count += 10;
            }
            "reset" => {
                if ctx.confirm("Sure?").await? {
                    self.count = 0;
                }
            }
            "close" => ctx.close_view()?,
            _ => self.count += 1,
        }
        Ok(())
    }

    async fn on_timeout(&mut self, _: ViewTimeout) -> rda::Result {
        self.timeouts.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

struct Setup {
    discord: MockDiscord,
    worker: InteractionWorker,
    clock: Arc<dyn Clock>,
    views: Views,
    add: String,
    timeouts: Arc<AtomicU32>,
}

/// An open [`Counter`], in a worker that runs two handlers at a time and
/// has a command `ping`.
fn setup() -> Setup {
    let discord = MockDiscord::new();
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let views = Views::new(Arc::clone(&clock), tracker.clone(), TIMEOUT);
    let mut config = WorkerConfig::default();
    config.max_concurrent = NonZeroUsize::new(2).unwrap();
    config.waiters = Some(Registry::new(Arc::clone(&clock)));
    config.views = Some(views.clone());
    let router = Router::new(Arc::clone(&clock)).command(
        "ping",
        |interaction: IncomingInteraction| async move {
            let ctx = Ctx::new(interaction)?;
            ctx.reply("Pong!").await?;
            Ok::<(), rda::Error>(())
        },
    );
    let worker = InteractionWorker::new(http, router, Arc::clone(&clock), tracker, config);
    let add = Arc::<Mutex<String>>::default();
    let timeouts = Arc::<AtomicU32>::default();
    let _first = views
        .open(
            Counter {
                count: 0,
                add: Arc::clone(&add),
                timeouts: Arc::clone(&timeouts),
            },
            None,
        )
        .unwrap();
    let add = add.lock().unwrap().clone();
    Setup {
        discord,
        worker,
        clock,
        views,
        add,
        timeouts,
    }
}

impl Setup {
    /// Discord accepts every answer at once.
    fn answers_all(self) -> Self {
        self.discord
            .respond_always(Method::Post, CALLBACK, MockResponse::no_content());
        for template in [ORIGINAL, SENT] {
            self.discord
                .respond_always(Method::Patch, template, MockResponse::json(200, MESSAGE));
        }
        self
    }

    fn accept(&self, id: u64, body: &str) {
        let frame = format!(
            r#"{{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{{"id":"{id}","application_id":"3",
            "token":"tok{id}","channel_id":"10","user":{{"id":"42","username":"u",
            "discriminator":"0"}},{body}}}}}"#
        );
        let now = self.clock.mono();
        self.worker
            .accept(InteractionFrame::new(0, Bytes::from(frame), now, None));
    }

    fn click_id(&self, id: u64, custom_id: &str) {
        self.accept(
            id,
            &format!(
                r#""type":3,"message":{{"id":"9"}},"data":{{"custom_id":"{custom_id}","component_type":2}}"#
            ),
        );
    }

    /// A click on the button of `action`, as interaction `id`.
    fn click(&self, id: u64, action: &str) {
        let view = self.add.strip_suffix("add").unwrap();
        self.click_id(id, &format!("{view}{action}"));
    }

    fn ping(&self, id: u64) {
        self.accept(id, r#""type":2,"data":{"id":"4","name":"ping","type":1}"#);
    }

    /// The bodies of the callbacks sent so far, in order.
    fn callbacks(&self) -> Vec<String> {
        self.discord
            .calls_to(Method::Post, CALLBACK)
            .iter()
            .map(|call| String::from_utf8(call.body.to_vec()).unwrap())
            .collect()
    }

    /// The bodies of the edits of `template`, in order.
    fn edits(&self, template: &str) -> Vec<String> {
        self.discord
            .calls_to(Method::Patch, template)
            .iter()
            .map(|call| String::from_utf8(call.body.to_vec()).unwrap())
            .collect()
    }

    /// The callback sent to interaction `id`, if there is one.
    fn answer(&self, id: u64) -> Option<String> {
        let path = format!("/interactions/{id}/tok{id}/callback");
        self.discord
            .calls_to(Method::Post, CALLBACK)
            .iter()
            .find(|call| call.path_and_query.contains(&path))
            .map(|call| String::from_utf8(call.body.to_vec()).unwrap())
    }
}

async fn millis(millis: u64) {
    RealClock::new().sleep(Duration::from_millis(millis)).await;
}

#[tokio::test(start_paused = true)]
async fn a_slow_update_is_never_overtaken_by_a_later_one() {
    let setup = setup();
    let slow = MockResponse::no_content().delay(Duration::from_millis(600));
    setup.discord.respond(Method::Post, CALLBACK, slow.clone());
    setup.discord.respond(Method::Post, CALLBACK, slow);
    let setup = setup.answers_all();
    setup.click(11, "add");
    millis(10).await;
    setup.click(12, "add");
    millis(10).await;
    setup.click(13, "close");
    millis(500).await;
    assert_eq!(setup.callbacks().len(), 1, "{:?}", setup.callbacks());

    millis(3_000).await;
    let sent = setup.callbacks();
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert!(sent[0].contains("count: 1"), "{}", sent[0]);
    assert!(sent[1].contains("count: 2"), "{}", sent[1]);
    // What the message shows in the end: nothing to click.
    assert!(sent[2].contains(r#""disabled":true"#), "{}", sent[2]);
    assert!(setup.views.is_empty());
    millis(120_000).await;
    assert_eq!(setup.timeouts.load(Ordering::Relaxed), 0);
}

#[tokio::test(start_paused = true)]
async fn a_view_does_not_time_out_while_an_action_runs() {
    let setup = setup().answers_all();
    setup.click(11, "slow");
    millis(90_000).await;
    assert_eq!(setup.views.len(), 1, "its action still runs");
    assert!(setup.edits(ORIGINAL).is_empty());
    millis(31_000).await;
    let edits = setup.edits(ORIGINAL);
    assert!(edits[0].contains("count: 10"), "{edits:?}");
    setup.click(12, "add");
    millis(10).await;
    assert!(setup.answer(12).unwrap().contains("count: 11"));

    // The time without clicks counts from the end of the last action.
    millis(59_000).await;
    assert_eq!(setup.views.len(), 1);
    assert_eq!(setup.timeouts.load(Ordering::Relaxed), 0);
    millis(2_000).await;
    assert!(setup.views.is_empty());
    assert_eq!(setup.timeouts.load(Ordering::Relaxed), 1);
}

#[tokio::test(start_paused = true)]
async fn clicks_behind_a_question_hold_nobody_up() {
    let setup = setup().answers_all();
    setup.click(11, "reset");
    millis(10).await;
    assert!(setup.answer(11).unwrap().contains("Sure?"));
    // As many clicks as the worker runs handlers.
    setup.click(12, "add");
    setup.click(13, "add");
    millis(10).await;
    setup.ping(14);
    millis(10).await;
    assert!(setup.answer(14).unwrap().contains("Pong!"));

    // They are told soon instead of running once the question is answered.
    assert_eq!(setup.answer(12), None);
    millis(2_100).await;
    for id in [12, 13] {
        let note = setup.answer(id).unwrap();
        assert!(note.contains("waits for an answer first"), "{note}");
        assert!(note.contains(r#""flags":64"#), "{note}");
    }

    setup.click_id(15, "rda:confirm:11:yes");
    millis(10).await;
    let edits = setup.edits(SENT);
    assert!(edits[0].contains("count: 0"), "{edits:?}");
    setup.click(16, "add");
    millis(10).await;
    assert!(setup.answer(16).unwrap().contains("count: 1"));
}

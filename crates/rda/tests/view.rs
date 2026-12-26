//! In-memory Views driven through the interaction worker.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rda::__private::{InteractionWorker, WorkerConfig};
use rda::interaction::IncomingInteraction;
use rda::interaction::component::ComponentCtx;
use rda::interaction::view::{Ui, View, ViewTimeout, Views};
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall};
use rda_gateway::shard::interaction::InteractionFrame;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_model::id::UserId;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const CALLBACK: &str = "/interactions/{interaction_id}/{interaction_token}/callback";

struct Counter(u32, Arc<std::sync::Mutex<String>>);

impl View for Counter {
    type Action = String;

    fn render(&self, ui: &mut Ui<Self>) {
        *self.1.lock().unwrap() = ui.custom_id("inc");
        ui.content(format!("count: {}", self.0));
        ui.buttons([("+1", "inc")]);
    }

    async fn on_action(&mut self, _: ComponentCtx, action: String) -> rda::Result {
        if action == "inc" {
            self.0 += 1;
        }
        Ok(())
    }
}

fn click(clock: &dyn Clock, custom_id: &str, user: u64) -> InteractionFrame {
    let frame = format!(
        r#"{{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{{"id":"8","application_id":"3","type":3,
        "token":"tok","channel_id":"10","user":{{"id":"{user}","username":"u","discriminator":"0"}},
        "message":{{"id":"9"}},"data":{{"custom_id":"{custom_id}","component_type":2}}}}}}"#
    );
    InteractionFrame::new(0, Bytes::from(frame), clock.mono(), None)
}

fn bodies(discord: &MockDiscord) -> Vec<String> {
    discord
        .calls_to(Method::Post, CALLBACK)
        .iter()
        .map(|call| String::from_utf8(call.body.to_vec()).unwrap())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_view_updates_its_message_checks_its_owner_and_expires() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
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
    let views = Views::new(Arc::clone(&clock), tracker.clone(), Duration::from_secs(60));
    let mut config = WorkerConfig::default();
    config.views = Some(views.clone());
    config.auto_defer = false;
    let worker = InteractionWorker::new(
        http,
        |_: IncomingInteraction| Box::pin(async {}) as BoxFuture<'static, ()>,
        Arc::clone(&clock),
        tracker,
        config,
    );

    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let _first = views
        .open(
            Counter(0, Arc::clone(&seen)),
            Some(UserId::new(42).unwrap()),
        )
        .unwrap();
    let custom_id = seen.lock().unwrap().clone();
    assert!(
        custom_id.starts_with("v:") && custom_id.ends_with(":inc"),
        "{custom_id}"
    );

    worker.accept(click(&*clock, &custom_id, 42));
    RealClock::new().sleep(Duration::from_millis(10)).await;
    worker.accept(click(&*clock, &custom_id, 7));
    RealClock::new().sleep(Duration::from_millis(10)).await;
    let sent = bodies(&discord);
    assert!(
        sent[0].contains(r#""type":7"#) && sent[0].contains("count: 1"),
        "{}",
        sent[0]
    );
    assert!(
        sent[1].contains("isn't yours") && sent[1].contains(r#""flags":64"#),
        "{}",
        sent[1]
    );

    // A click restarts the timeout.
    RealClock::new().sleep(Duration::from_secs(40)).await;
    worker.accept(click(&*clock, &custom_id, 42));
    RealClock::new().sleep(Duration::from_secs(30)).await;
    assert_eq!(views.len(), 1, "open past the first deadline");
    assert!(bodies(&discord)[2].contains("count: 2"));

    RealClock::new().sleep(Duration::from_secs(31)).await;
    assert!(views.is_empty(), "closed after the timeout");
    worker.accept(click(&*clock, &custom_id, 42));
    RealClock::new().sleep(Duration::from_millis(10)).await;
    assert!(bodies(&discord)[3].contains("expired"));
}

/// A View with a timeout of its own that grays out its button.
struct Brief(Arc<std::sync::Mutex<String>>, Duration);

impl View for Brief {
    type Action = String;

    fn render(&self, ui: &mut Ui<Self>) {
        *self.0.lock().unwrap() = ui.custom_id("go");
        ui.content("Quick!");
        ui.buttons([("Go", "go")]);
    }

    async fn on_action(&mut self, _: ComponentCtx, _: String) -> rda::Result {
        Ok(())
    }

    fn timeout(&self) -> Option<Duration> {
        Some(self.1)
    }

    async fn on_timeout(&mut self, ctx: ViewTimeout) -> rda::Result {
        assert!(ctx.message().is_some());
        ctx.disable(self).await
    }
}

#[tokio::test(start_paused = true)]
async fn a_view_with_its_own_timeout_grays_out_its_buttons() {
    const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(&runtime, Arc::clone(&clock))
        .unwrap();
    let views = Views::new(Arc::clone(&clock), tracker.clone(), Duration::from_secs(60));
    let mut config = WorkerConfig::default();
    config.views = Some(views.clone());
    config.auto_defer = false;
    let worker = InteractionWorker::new(
        http,
        |_: IncomingInteraction| Box::pin(async {}) as BoxFuture<'static, ()>,
        Arc::clone(&clock),
        tracker,
        config,
    );
    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let _first = views
        .open(Brief(Arc::clone(&seen), Duration::from_secs(10)), None)
        .unwrap();
    let custom_id = seen.lock().unwrap().clone();
    worker.accept(click(&*clock, &custom_id, 42));
    RealClock::new().sleep(Duration::from_secs(9)).await;
    assert_eq!(views.len(), 1);
    assert!(discord.calls_to(Method::Patch, ORIGINAL).is_empty());
    RealClock::new().sleep(Duration::from_secs(3)).await;
    assert!(views.is_empty());
    let edits = discord.calls_to(Method::Patch, ORIGINAL);
    let body = String::from_utf8(edits[0].body.to_vec()).unwrap();
    assert!(
        body.contains(r#""disabled":true"#) && body.contains("Quick!"),
        "{body}"
    );
}

/// Opens a View that closes `timeout` after its only click and then grays
/// its buttons out, while Discord knows no message to edit; the reason the
/// edit was counted as left out for.
async fn skipped_edit_after(timeout: Duration) -> Option<&'static str> {
    const ORIGINAL: &str = "/webhooks/{webhook_id}/{webhook_token}/messages/@original";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
    discord.respond_always(
        Method::Patch,
        ORIGINAL,
        MockResponse::json(404, r#"{"message": "Unknown Message", "code": 10008}"#),
    );
    let tracker = TaskTracker::new();
    let runtime = TokioRuntime::new(tracker.clone());
    let clock: Arc<dyn Clock> = Arc::new(RealClock::new());
    let registry = Arc::new(rda_base::metrics::Registry::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .metrics(registry.clone())
        .build(&runtime, Arc::clone(&clock))
        .unwrap();
    let views = Views::new(Arc::clone(&clock), tracker.clone(), Duration::from_secs(60));
    let mut config = WorkerConfig::default();
    config.views = Some(views.clone());
    config.auto_defer = false;
    let worker = InteractionWorker::new(
        http,
        |_: IncomingInteraction| Box::pin(async {}) as BoxFuture<'static, ()>,
        Arc::clone(&clock),
        tracker,
        config,
    );
    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let _first = views.open(Brief(Arc::clone(&seen), timeout), None).unwrap();
    let custom_id = seen.lock().unwrap().clone();
    worker.accept(click(&*clock, &custom_id, 42));
    RealClock::new()
        .sleep(timeout + Duration::from_secs(2))
        .await;
    assert!(views.is_empty());
    ["token_expired", "message_gone", "failed"]
        .into_iter()
        .find(|reason| {
            registry.value(rda_base::metrics::EDITS_SKIPPED_TOTAL, &[reason]) == Some(1.0)
        })
}

#[tokio::test(start_paused = true)]
async fn an_edit_of_a_message_out_of_reach_is_counted_as_skipped() {
    assert_eq!(
        skipped_edit_after(Duration::from_secs(10)).await,
        Some("message_gone")
    );
    // The interaction's token works for 15 minutes.
    assert_eq!(
        skipped_edit_after(Duration::from_secs(16 * 60)).await,
        Some("token_expired")
    );
}

#[tokio::test(start_paused = true)]
async fn a_malformed_view_id_gets_the_expired_note() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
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
    let views = Views::new(Arc::clone(&clock), tracker.clone(), Duration::from_secs(60));
    let mut config = WorkerConfig::default();
    config.views = Some(views);
    config.auto_defer = false;
    let worker = InteractionWorker::new(
        http,
        |_: IncomingInteraction| Box::pin(async {}) as BoxFuture<'static, ()>,
        Arc::clone(&clock),
        tracker,
        config,
    );

    // Not a View's ID at all (no hexadecimal View number), but it starts
    // like one, so it reaches the Views and must still be answered.
    for custom_id in ["v:vote:yes", "v:", "v:ff"] {
        worker.accept(click(&*clock, custom_id, 42));
        RealClock::new().sleep(Duration::from_millis(10)).await;
    }
    let sent = bodies(&discord);
    assert_eq!(sent.len(), 3, "every click is answered: {sent:?}");
    for body in &sent {
        assert!(
            body.contains("expired") && body.contains(r#""flags":64"#),
            "{body}"
        );
    }
}

#[cfg(feature = "i18n")]
#[tokio::test(start_paused = true)]
async fn the_views_notes_use_the_routers_translations() {
    use rda::i18n::Locales;
    use rda::interaction::router::Router;

    let discord = MockDiscord::new();
    discord.respond_always(Method::Post, CALLBACK, MockResponse::no_content());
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
    let locales = Locales::new("en-US")
        .unwrap()
        .add("fr", "rda-view-expired = Ce menu a expiré.")
        .unwrap();
    let router = Router::new(Arc::clone(&clock)).state(locales);
    let mut config = WorkerConfig::default();
    config.auto_defer = false;
    let worker = InteractionWorker::new(http, router, Arc::clone(&clock), tracker, config);

    let frame = r#"{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{"id":"8","application_id":"3",
        "type":3,"token":"tok","channel_id":"10","locale":"fr","user":{"id":"42","username":"u",
        "discriminator":"0"},"message":{"id":"9"},"data":{"custom_id":"v:ff:inc",
        "component_type":2}}}"#;
    worker.accept(InteractionFrame::new(
        0,
        Bytes::from_static(frame.as_bytes()),
        clock.mono(),
        None,
    ));
    RealClock::new().sleep(Duration::from_millis(10)).await;
    let sent = bodies(&discord);
    assert!(sent[0].contains("Ce menu a expiré."), "{}", sent[0]);
}

#[tokio::test(start_paused = true)]
async fn a_view_whose_reply_fails_is_closed_again() {
    use rda::interaction::ctx::Ctx;
    use rda::interaction::router::Router;

    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Post,
        CALLBACK,
        MockResponse::error(400, 50035, "Invalid Form Body"),
    );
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
    let views = Views::new(Arc::clone(&clock), tracker.clone(), Duration::from_secs(60));
    let failed = Arc::new(std::sync::Mutex::new(None));
    let router = Router::new(Arc::clone(&clock)).command("counter", {
        let failed = Arc::clone(&failed);
        move |interaction: IncomingInteraction| {
            let failed = Arc::clone(&failed);
            async move {
                let ctx = Ctx::new(interaction)?;
                let seen = Arc::new(std::sync::Mutex::new(String::new()));
                let sent = ctx.reply_view(Counter(0, seen)).await;
                *failed.lock().unwrap() = Some(sent.is_err());
                Ok(())
            }
        }
    });
    let mut config = WorkerConfig::default();
    config.auto_defer = false;
    config.views = Some(views.clone());
    let worker = InteractionWorker::new(http, router, Arc::clone(&clock), tracker, config);

    let frame = r#"{"op":0,"s":1,"t":"INTERACTION_CREATE","d":{"id":"8","application_id":"3",
        "type":2,"token":"tok","channel_id":"10","user":{"id":"42","username":"u","discriminator":"0"},
        "data":{"id":"4","name":"counter","type":1}}}"#;
    worker.accept(InteractionFrame::new(
        0,
        Bytes::from_static(frame.as_bytes()),
        clock.mono(),
        None,
    ));
    RealClock::new().sleep(Duration::from_millis(10)).await;
    assert_eq!(*failed.lock().unwrap(), Some(true), "the reply failed");
    assert!(views.is_empty(), "the unsent View was closed");
}

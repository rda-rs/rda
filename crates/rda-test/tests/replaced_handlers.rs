//! A client has one error handler of each kind: setting it twice loses the
//! first one, and `build` says so.

#![cfg(feature = "gateway")]

use std::fmt::Write as _;
use std::sync::{Arc, Mutex};

use rda::client::{Client, ClientBuilder};
use rda::event::EventErrorCtx;
use rda::interaction::router::ErrorCtx;
use rda_model::secret::Token;
use tracing::field::{Field, Visit};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::{Context, SubscriberExt as _};

/// Collects the messages of warnings.
struct Warnings(Arc<Mutex<Vec<String>>>);

struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.0, "{value:?}");
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for Warnings {
    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if *event.metadata().level() == tracing::Level::WARN {
            let mut message = Message(String::new());
            event.record(&mut message);
            self.0.lock().unwrap().push(message.0);
        }
    }
}

/// The warnings `build` logs for a client set up by `setup`.
fn warnings(setup: impl FnOnce(ClientBuilder) -> ClientBuilder) -> Vec<String> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Warnings(Arc::clone(&seen)));
    tracing::subscriber::with_default(subscriber, || {
        let builder = Client::builder(Token::new("test.token").unwrap());
        setup(builder).build().unwrap();
    });
    let seen = seen.lock().unwrap();
    seen.clone()
}

async fn default_answer(ctx: ErrorCtx) -> rda::Result {
    ctx.reply_default().await;
    Ok(())
}

async fn ignore(_: EventErrorCtx) -> rda::Result {
    Ok(())
}

#[test]
fn a_replaced_error_handler_is_reported() {
    let one = warnings(|client| client.on_error(default_answer).on_event_error(ignore));
    assert!(one.is_empty(), "{one:?}");

    let two = warnings(|client| client.on_error(default_answer).on_error(default_answer));
    assert_eq!(two.len(), 1, "{two:?}");
    assert!(
        two[0].contains("`on_error` was set more than once"),
        "{two:?}"
    );

    let events = warnings(|client| client.on_event_error(ignore).on_event_error(ignore));
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].contains("`on_event_error`"), "{events:?}");
}

//! Interaction handlers run inside a `handler` span that names the command.

#![cfg(feature = "gateway")]

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use rda::Result;
use rda::interaction::IncomingInteraction;
use rda_http::builders::Reply;
use rda_test::bot::TestBot;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

/// Records each new span as its name and fields, so the test does not need
/// a subscriber crate.
#[derive(Clone, Default)]
struct Recorder {
    spans: Arc<Mutex<Vec<String>>>,
    next: Arc<AtomicU64>,
}

struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!(" {}={value:?}", field.name()));
    }
}

impl Subscriber for Recorder {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, span: &Attributes<'_>) -> Id {
        let mut fields = Fields(span.metadata().name().to_owned());
        span.record(&mut fields);
        self.spans.lock().unwrap().push(fields.0);
        Id::from_u64(self.next.fetch_add(1, Ordering::Relaxed) + 1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, _: &Event<'_>) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

async fn ping(interaction: IncomingInteraction) -> Result {
    interaction
        .responder
        .reply(Reply::new().content("Pong"))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_command_runs_in_a_handler_span_naming_it() {
    let recorder = Recorder::default();
    let _guard = tracing::subscriber::set_default(recorder.clone());
    let bot = TestBot::new(|router| router.command("ping", ping));

    let out = bot.slash("ping").guild(5).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Pong"));

    let spans = recorder.spans.lock().unwrap();
    let handler = spans
        .iter()
        .find(|span| span.starts_with("handler "))
        .unwrap_or_else(|| panic!("no handler span in {spans:?}"));
    assert!(handler.contains("name=\"ping\""), "{handler}");
    assert!(handler.contains("guild=5"), "{handler}");
    assert!(
        spans.iter().any(|span| span.starts_with("rest.request ")),
        "the reply is a REST request inside it: {spans:?}"
    );
}

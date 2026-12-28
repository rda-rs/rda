//! The spans of a flow driven end to end: every turn's `flow.step` spans
//! mark replayed steps and link to the trace that started the flow, also
//! after a restart.

#![cfg(feature = "flows")]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use rda::flow::{Flow, FlowBuilder, FlowDef};
use rda::interaction::ctx::Ctx;
use rda_test::flow::FlowHarness;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};

/// A span seen: its name and fields.
#[derive(Clone, Debug)]
struct Seen {
    name: &'static str,
    fields: HashMap<String, String>,
}

impl Seen {
    fn field(&self, name: &str) -> Option<&str> {
        self.fields.get(name).map(String::as_str)
    }
}

/// The `handler` and `flow.step` spans, in the order they were created.
#[derive(Clone, Default)]
struct Spans(Arc<Mutex<Vec<(Id, Seen)>>>);

impl Spans {
    /// The spans seen since the last call.
    fn take(&self) -> Vec<Seen> {
        let taken = std::mem::take(&mut *self.0.lock().unwrap());
        taken.into_iter().map(|(_, seen)| seen).collect()
    }
}

struct Fields<'a>(&'a mut HashMap<String, String>);

impl Visit for Fields<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let text = format!("{value:?}").trim_matches('"').to_owned();
        self.0.insert(field.name().to_owned(), text);
    }
}

impl<S: tracing::Subscriber> Layer<S> for Spans {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, _ctx: Context<'_, S>) {
        let name = attrs.metadata().name();
        if matches!(name, "handler" | "flow.step") {
            let mut fields = HashMap::new();
            attrs.record(&mut Fields(&mut fields));
            let seen = Seen { name, fields };
            self.0.lock().unwrap().push((id.clone(), seen));
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _ctx: Context<'_, S>) {
        let mut spans = self.0.lock().unwrap();
        if let Some((_, seen)) = spans.iter_mut().find(|(seen, _)| seen == id) {
            values.record(&mut Fields(&mut seen.fields));
        }
    }
}

/// A `flow.step` span as `(step, kind, replayed, linked trace)`.
type Step = (String, String, String, Option<String>);

fn ticket() -> FlowDef {
    FlowBuilder::new("ticket", 1).run(async |flow: Flow| {
        let plan = flow
            .choose("plan", "Which plan?", &[("Basic", "basic"), ("Pro", "pro")])
            .await?;
        let number: u32 = flow.once("number", async || Ok(17)).await?;
        let sure = flow
            .confirm("confirm", format!("Open ticket {number} on {plan}?"))
            .await?;
        flow.once("create", async || Ok(())).await?;
        flow.finish(format!("Ticket {number}: {sure}")).await
    })
}

/// Opens a ticket
#[rda::command]
async fn open_ticket(ctx: Ctx) -> rda::Result {
    ctx.start_flow(&ticket()).await
}

/// The trace of the turn's `handler` span and its `flow.step` spans.
fn turn(spans: Vec<Seen>) -> (String, Vec<Step>) {
    let handler = spans
        .iter()
        .find(|seen| seen.name == "handler")
        .expect("the turn ran in a handler span");
    let trace = handler
        .field("trace_id")
        .expect("the handler records its trace")
        .to_owned();
    let steps = spans
        .iter()
        .filter(|seen| seen.name == "flow.step")
        .map(|step| {
            assert_eq!(step.field("flow"), Some("ticket"));
            (
                step.field("step").unwrap().to_owned(),
                step.field("kind").unwrap().to_owned(),
                step.field("replayed").unwrap().to_owned(),
                step.field("linked_trace_id").map(str::to_owned),
            )
        })
        .collect();
    (trace, steps)
}

fn step(key: &str, kind: &str, replayed: bool, linked: Option<&str>) -> Step {
    (
        key.to_owned(),
        kind.to_owned(),
        replayed.to_string(),
        linked.map(str::to_owned),
    )
}

#[tokio::test(start_paused = true)]
async fn later_turns_link_to_the_start_and_mark_replayed_steps() {
    let spans = Spans::default();
    let _default =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(spans.clone()));
    let mut harness = FlowHarness::new(|router| router.flows(ticket()).register(open_ticket));

    let started = harness.start("open_ticket").send().await;
    let (start, steps) = turn(spans.take());
    // The first turn runs in the starting trace: nothing to link to.
    assert_eq!(steps, [step("plan", "ask", false, None)]);
    let instance = harness.instance_id(&started).unwrap();

    let planned = harness.click(&started, "pro").send().await;
    let (second, steps) = turn(spans.take());
    assert_ne!(second, start, "every interaction has a trace of its own");
    let linked = Some(start.as_str());
    assert_eq!(
        steps,
        [
            step("plan", "ask", true, linked),
            step("number", "once", false, linked),
            step("confirm", "ask", false, linked),
        ]
    );

    // A new process links back to the same start, read from the record.
    harness.restart();
    let done = harness.click(&planned, "yes").send().await;
    done.assert_replied_with("Ticket 17: true");
    let spans = spans.take();
    assert!(
        spans
            .iter()
            .filter(|seen| seen.name == "flow.step")
            .all(|seen| seen.field("instance") == Some(instance.as_str()))
    );
    let (third, steps) = turn(spans);
    assert_ne!(third, start);
    assert_eq!(
        steps,
        [
            step("plan", "ask", true, linked),
            step("number", "once", true, linked),
            step("confirm", "ask", true, linked),
            step("create", "once", false, linked),
        ]
    );
}

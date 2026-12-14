//! The deterministic simulation harness: seeds, faults, traces and replay.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use rda_base::time::Clock as _;
use rda_http::client::Http;
use rda_http::route::Method;
use rda_http::transport::TransportErrorKind;
use rda_model::id::ChannelId;
use rda_model::secret::Token;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::MockResponse;
use rda_test::sim::{Faults, Sim, Trace, TraceKind};

const CHANNEL: &str = r#"{"id": "10", "type": 0, "guild_id": "1", "name": "general"}"#;

fn client(sim: &Sim) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(sim.transport())
        .build(&runtime, Arc::new(sim.clock().clone()))
        .unwrap();
    http
}

/// Fetches a channel a number of times through the real client, which
/// retries injected 429s, 5xx and transport errors on its own.
async fn fetch_channels(sim: Sim) {
    sim.discord().respond_always(
        Method::Get,
        "/channels/{channel_id}",
        MockResponse::json(200, CHANNEL),
    );
    let http = client(&sim);
    let channel = ChannelId::new(10).unwrap();
    for round in 0..15 {
        let outcome = http.get_channel(channel).await;
        sim.note(format!("round {round}: ok {}", outcome.is_ok()));
    }
}

fn raw_request() -> http::Request<Bytes> {
    http::Request::get("https://discord.com/api/v10/channels/10")
        .body(Bytes::new())
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn the_same_seed_gives_the_same_trace() {
    let first = Sim::new(42)
        .with_faults(Faults::chaos().rate_limits(150).server_errors(100))
        .run(fetch_channels)
        .await;
    let second = Sim::new(42)
        .with_faults(Faults::chaos().rate_limits(150).server_errors(100))
        .run(fetch_channels)
        .await;
    assert_eq!(first.first_difference(&second), None);
    assert_eq!(first, second);
    assert_eq!(first.seed(), 42);
    assert_eq!(first.of_kind(TraceKind::Note).count(), 15);
    assert!(
        first
            .of_kind(TraceKind::Request)
            .any(|entry| entry.text().contains("injected")),
        "{first}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_different_seed_gives_a_different_fault_schedule() {
    let faults = Faults::none().rate_limits(300).server_errors(300);
    let schedule = |trace: &Trace| -> Vec<String> {
        trace
            .of_kind(TraceKind::Request)
            .map(|entry| entry.text().to_owned())
            .collect()
    };
    let one = Sim::new(1)
        .with_faults(faults.clone())
        .run(fetch_channels)
        .await;
    let two = Sim::new(2).with_faults(faults).run(fetch_channels).await;
    assert_ne!(schedule(&one), schedule(&two));
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "reproduce it with `Sim::new(1234)`")]
async fn a_failing_scenario_reports_its_seed() {
    Sim::new(1234)
        .run(async |sim: Sim| {
            sim.note("about to fail");
            panic!("the bot answered twice");
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn the_failure_report_names_the_seed_and_the_last_entries() {
    let sim = Sim::new(77);
    for index in 0..12 {
        sim.note(format!("step {index}"));
    }
    let report = sim.failure_report();
    assert!(report.contains("seed 77"), "{report}");
    assert!(report.contains("Sim::new(77)"), "{report}");
    assert!(report.contains("step 11"), "{report}");
    assert!(!report.contains("step 1\n"), "{report}");
}

#[tokio::test(start_paused = true)]
async fn a_replay_of_a_recorded_trace_matches() {
    let faults = Faults::chaos().server_errors(200);
    let recorded = Sim::new(9)
        .with_faults(faults.clone())
        .run(fetch_channels)
        .await;
    // Stored as text, for example as a CI artifact, and loaded back.
    let loaded = Trace::parse(&recorded.to_string()).unwrap();
    assert_eq!(loaded, recorded);
    let replayed = Sim::new(loaded.seed())
        .with_faults(faults)
        .replay(&loaded, fetch_channels)
        .await;
    assert_eq!(replayed, recorded);
}

#[tokio::test(start_paused = true)]
#[should_panic(expected = "does not match the recording")]
async fn a_replay_that_diverges_names_the_difference() {
    let recorded = Sim::new(5).run(fetch_channels).await;
    Sim::new(5)
        .replay(&recorded, async |sim: Sim| {
            fetch_channels(sim.clone()).await;
            sim.note("an extra step");
        })
        .await;
}

#[tokio::test(start_paused = true)]
async fn injected_rate_limits_carry_retry_after() {
    let sim = Sim::new(3).with_faults(
        Faults::none()
            .rate_limits(1000)
            .retry_after(Duration::from_millis(1500), Duration::from_millis(1500)),
    );
    let response = sim.transport().send(raw_request()).await.unwrap();
    assert_eq!(response.status(), 429);
    assert_eq!(response.headers()["retry-after"], "1");
    let body = std::str::from_utf8(response.body()).unwrap();
    assert!(body.contains(r#""retry_after": 1.5"#), "{body}");
    // An injected fault never reaches the mock.
    assert!(sim.discord().calls().is_empty());
    assert!(sim.trace().entries()[0].text().contains("429 injected"));
}

#[tokio::test(start_paused = true)]
async fn injected_server_and_transport_errors() {
    let sim = Sim::new(4).with_faults(Faults::none().server_errors(1000));
    for _ in 0..10 {
        let status = sim.transport().send(raw_request()).await.unwrap().status();
        assert!([500, 502, 503, 504].contains(&status.as_u16()), "{status}");
    }
    sim.set_faults(Faults::none().transport_errors(1000));
    for _ in 0..10 {
        let error = sim.transport().send(raw_request()).await.unwrap_err();
        assert!(matches!(
            error.kind(),
            TransportErrorKind::Connect | TransportErrorKind::Timeout
        ));
    }
    sim.set_faults(Faults::none());
    let status = sim.transport().send(raw_request()).await.unwrap().status();
    // No response set up: the mock's 404.
    assert_eq!(status, 404);
    assert_eq!(sim.discord().calls().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn latency_moves_the_simulated_clock() {
    let latency = Duration::from_millis(250);
    let sim = Sim::new(6).with_faults(Faults::none().latency(latency, latency));
    let start = sim.clock().mono();
    sim.transport().send(raw_request()).await.unwrap();
    assert_eq!(sim.clock().mono().saturating_duration_since(start), latency);
    sim.transport().send(raw_request()).await.unwrap();
    // Entries carry the simulated time a request arrived.
    assert_eq!(sim.trace().entries()[1].at(), latency);
}

#[tokio::test(start_paused = true)]
async fn the_scenario_can_draw_from_the_seed() {
    let draw = |seed| {
        let sim = Sim::new(seed);
        (sim.random(), sim.random_below(10), sim.chance(500))
    };
    assert_eq!(draw(11), draw(11));
    assert_ne!(draw(11), draw(12));
}

#[cfg(feature = "gateway")]
mod gateway {
    use std::future::poll_fn;
    use std::pin::Pin;

    use futures_core::Stream;
    use rda_test::gateway::FakeGateway;
    use rda_test::sim::{Faults, Sim, TraceKind};
    use tokio_websockets::ClientBuilder;

    /// The next close code or text from a plain WebSocket client.
    async fn next<S>(socket: &mut S) -> Result<String, u16>
    where
        S: Stream<Item = Result<tokio_websockets::Message, tokio_websockets::Error>> + Unpin,
    {
        let message = poll_fn(|cx| Pin::new(&mut *socket).poll_next(cx))
            .await
            .unwrap()
            .unwrap();
        if let Some((code, _)) = message.as_close() {
            return Err(u16::from(code));
        }
        Ok(message.as_text().unwrap().to_owned())
    }

    #[tokio::test]
    async fn dispatches_are_sent_or_the_connection_drops() {
        let gateway = FakeGateway::start().await.unwrap();
        let sim = Sim::new(8);
        let uri = http::Uri::try_from(gateway.url()).unwrap();

        let builder = ClientBuilder::from_uri(uri);
        let (client, server) = tokio::join!(builder.connect(), gateway.accept());
        let (mut client, _) = client.unwrap();
        let mut connection = server.unwrap();
        let seq = sim
            .dispatch(&mut connection, "MESSAGE_CREATE", r#"{"id":"1"}"#)
            .await
            .unwrap();
        assert_eq!(seq, Some(1));
        assert!(next(&mut client).await.unwrap().contains("MESSAGE_CREATE"));

        sim.set_faults(Faults::none().gateway_drops(1000));
        let seq = sim
            .dispatch(&mut connection, "MESSAGE_CREATE", r#"{"id":"2"}"#)
            .await
            .unwrap();
        assert_eq!(seq, None);
        assert_eq!(next(&mut client).await, Err(4000));

        let trace = sim.trace();
        let steps: Vec<_> = trace
            .of_kind(TraceKind::Gateway)
            .map(|entry| entry.text().to_owned())
            .collect();
        assert_eq!(
            steps,
            [
                "dispatch MESSAGE_CREATE seq 1",
                "drop instead of MESSAGE_CREATE (close 4000)"
            ]
        );
    }
}

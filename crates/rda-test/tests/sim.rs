//! The deterministic simulation harness: seeds, faults, traces and replay.

#![cfg(feature = "gateway")]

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
        let outcome = http.api().get_channel(channel).await;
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
    assert_eq!(response.headers()["retry-after"], "2");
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

#[tokio::test(start_paused = true)]
async fn the_client_keeps_the_oracles_under_chaos() {
    for seed in 0..20 {
        let trace = Sim::new(seed)
            .with_faults(
                Faults::chaos()
                    .rate_limits(250)
                    .retry_after(Duration::from_millis(50), Duration::from_millis(900)),
            )
            .run(fetch_channels)
            .await;
        assert!(
            trace
                .of_kind(TraceKind::Request)
                .any(|entry| entry.text().contains("429 injected")),
            "seed {seed} injected no rate limit"
        );
        if let Err(failures) = trace.check_all() {
            panic!("{failures}\n{trace}");
        }
    }
}

/// A trace written by hand, one `<millis>ms <kind> <text>` line each.
fn trace(lines: &[&str]) -> Trace {
    Trace::parse(&format!("seed 5\n{}\n", lines.join("\n"))).unwrap()
}

const CALLBACK: &str = "POST /api/v10/interactions/77/secret/callback";

#[test]
fn an_interaction_answered_twice_or_never_is_reported() {
    let twice = trace(&[
        &format!("0ms http {CALLBACK} -> 429 injected, retry after 5ms after 0ms"),
        &format!("10ms http {CALLBACK}?with_response=true -> 204 after 0ms"),
        &format!("20ms http {CALLBACK} -> 204 after 0ms"),
    ]);
    let failure = twice.check_interactions_answered_once().unwrap_err();
    assert_eq!(failure.oracle(), "interactions answered once");
    assert!(failure.message().contains("interaction 77"), "{failure}");
    assert_eq!(failure.entry().unwrap().at(), Duration::from_millis(20));
    assert!(
        twice
            .check_all()
            .unwrap_err()
            .to_string()
            .contains("Sim::new(5)")
    );

    let once = trace(&[
        "0ms gateway dispatch INTERACTION_CREATE seq 1 interaction 77",
        &format!("3ms http {CALLBACK} -> 500 injected after 0ms"),
        &format!("9ms http {CALLBACK} -> 204 after 0ms"),
    ]);
    assert_eq!(once.check_interactions_answered_once(), Ok(()));

    let never = trace(&["0ms gateway dispatch INTERACTION_CREATE seq 1 interaction 78"]);
    let failure = never.check_interactions_answered_once().unwrap_err();
    assert!(
        failure.message().contains("78 was never answered"),
        "{failure}"
    );
}

#[test]
fn a_request_after_shutdown_is_reported() {
    let late = trace(&[
        "0ms http GET /api/v10/gateway -> 200 after 0ms",
        "5ms shutdown complete",
        "6ms http GET /api/v10/users/@me -> 200 after 0ms",
    ]);
    let failure = late.check_no_requests_after_shutdown().unwrap_err();
    assert!(failure.entry().unwrap().text().contains("/users/@me"));
    assert_eq!(trace(&["5ms shutdown complete"]).check_all(), Ok(()));
}

#[test]
fn a_request_inside_retry_after_is_reported() {
    let route = "GET /api/v10/channels/10";
    let early = trace(&[
        &format!("0ms http {route} -> 429 injected, retry after 500ms after 20ms"),
        // Another route is not limited.
        "100ms http GET /api/v10/channels/11 -> 200 after 0ms",
        &format!("400ms http {route} -> 200 after 0ms"),
    ]);
    let failure = early.check_rate_limits_respected().unwrap_err();
    assert!(failure.message().contains("120ms before"), "{failure}");

    let patient = trace(&[
        &format!("0ms http {route} -> 429 injected, retry after 500ms after 20ms"),
        // Sent before the 429 arrived: the client could not know yet.
        &format!("10ms http {route} -> 200 after 0ms"),
        &format!("520ms http {route} -> 200 after 0ms"),
    ]);
    assert_eq!(patient.check_rate_limits_respected(), Ok(()));

    // Both were sent before either limit was known.
    let two = |sent: u64| {
        trace(&[
            &format!("0ms http {route} -> 429 injected, retry after 500ms after 20ms"),
            &format!("10ms http {route} -> 429 injected, retry after 300ms after 90ms"),
            &format!("{sent}ms http {route} -> 200 after 0ms"),
        ])
    };
    let failure = two(50).check_rate_limits_respected().unwrap_err();
    assert!(failure.message().contains("470ms before"), "{failure}");
    let failure = two(150).check_rate_limits_respected().unwrap_err();
    assert!(failure.message().contains("250ms before"), "{failure}");
    assert_eq!(two(400).check_rate_limits_respected(), Ok(()));
}

#[test]
fn events_out_of_order_or_lost_are_reported() {
    let sim = Sim::new(5);
    sim.handled(1, "channel:10");
    sim.handled(3, "channel:10");
    sim.handled(2, "channel:11");
    sim.handled(3, "channel:10");
    assert_eq!(sim.trace().check_per_key_ordering(), Ok(()));
    sim.handled(2, "channel:10");
    let failure = sim.check_all().unwrap_err();
    assert_eq!(failure.failures().len(), 1);
    assert!(
        failure.failures()[0]
            .message()
            .contains("seq 2 (epoch 0) of key channel:10"),
        "{failure}"
    );

    let lost = trace(&[
        "0ms gateway dispatch MESSAGE_CREATE seq 1",
        "0ms gateway dispatch TYPING_START seq 2",
        "1ms gateway dispatch MESSAGE_CREATE seq 3",
        "2ms handled seq 1 key channel:10",
        "2ms handled seq 2 filtered",
    ]);
    let failure = lost.check_no_lost_events().unwrap_err();
    assert!(failure.message().contains("seq 3"), "{failure}");
    // A new session numbers its dispatches from 1 again.
    let resumed = trace(&[
        "0ms gateway dispatch MESSAGE_CREATE seq 1",
        "1ms handled seq 1 key channel:10",
        "2ms gateway dispatch MESSAGE_CREATE seq 1",
        "3ms handled seq 1 key channel:10",
    ]);
    assert_eq!(resumed.check_no_lost_events(), Ok(()));
}

#[test]
fn ordering_compares_positions_across_new_sessions() {
    // The shard reconnects and gets a new session: numbers start again.
    let reconnected = trace(&[
        "0ms gateway dispatch MESSAGE_CREATE seq 4 epoch 1",
        "0ms gateway dispatch MESSAGE_CREATE seq 5 epoch 1",
        "1ms handled seq 4 key channel:10",
        "1ms handled seq 5 key channel:10",
        "2ms gateway dispatch MESSAGE_CREATE seq 2 epoch 2",
        "3ms handled seq 2 key channel:10",
        // Delivered again: allowed.
        "4ms handled seq 2 key channel:10",
    ]);
    assert_eq!(reconnected.check_all(), Ok(()));

    // Handled the other way round: the old session's event came last.
    let swapped = trace(&[
        "0ms gateway dispatch MESSAGE_CREATE seq 5 epoch 1",
        "1ms gateway dispatch MESSAGE_CREATE seq 2 epoch 2",
        "2ms handled seq 2 key channel:10",
        "3ms handled seq 5 key channel:10",
    ]);
    let failure = swapped.check_per_key_ordering().unwrap_err();
    assert!(
        failure
            .message()
            .contains("seq 5 (epoch 1) of key channel:10 was handled after seq 2 (epoch 2)"),
        "{failure}"
    );
}

#[test]
fn dispatches_without_any_report_are_lost() {
    let silent = trace(&[
        "0ms gateway dispatch MESSAGE_CREATE seq 1 epoch 1",
        "1ms gateway dispatch MESSAGE_CREATE seq 2 epoch 1",
    ]);
    let failure = silent.check_no_lost_events().unwrap_err();
    assert!(failure.message().contains("seq 1"), "{failure}");
    assert!(
        failure.message().contains("no event was reported at all"),
        "{failure}"
    );
    assert!(silent.check_all().is_err());

    // An interaction needs only its answer, unless the scenario reports
    // interactions too.
    let mut interaction = vec![
        "0ms gateway dispatch INTERACTION_CREATE seq 1 epoch 1 interaction 77",
        "1ms gateway dispatch MESSAGE_CREATE seq 2 epoch 1",
        "2ms handled seq 2 key channel:10",
    ];
    assert_eq!(trace(&interaction).check_no_lost_events(), Ok(()));
    interaction.insert(0, "0ms handled interactions reported");
    let failure = trace(&interaction).check_no_lost_events().unwrap_err();
    assert!(failure.message().contains("seq 1"), "{failure}");
}

#[cfg(feature = "gateway")]
mod gateway {
    use std::future::poll_fn;
    use std::pin::Pin;
    use std::time::Duration;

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
                "dispatch MESSAGE_CREATE seq 1 epoch 1",
                "drop instead of MESSAGE_CREATE (close 4000)"
            ]
        );
    }

    #[tokio::test]
    async fn a_reconnect_starts_a_new_epoch() {
        let gateway = FakeGateway::start().await.unwrap();
        let sim = Sim::new(10);
        let uri = http::Uri::try_from(gateway.url()).unwrap();
        let mut seen = Vec::new();
        for (round, epoch) in [(0, 2), (1, 4)] {
            let builder = ClientBuilder::from_uri(uri.clone());
            let (client, server) = tokio::join!(builder.connect(), gateway.accept());
            let (mut client, _) = client.unwrap();
            let mut connection = server.unwrap();
            connection
                .ready("session", "ws://unused.invalid")
                .await
                .unwrap();
            assert_eq!(connection.epoch(), epoch);
            assert!(next(&mut client).await.unwrap().contains("READY"));
            for _ in 0..2 {
                let seq = sim
                    .dispatch(&mut connection, "MESSAGE_CREATE", r#"{"id":"1"}"#)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(next(&mut client).await.unwrap().contains("MESSAGE_CREATE"));
                sim.handled(seq, "channel:10");
                seen.push(seq);
            }
            sim.note(format!("round {round} done"));
        }
        // The second session repeats the numbers of the first.
        assert_eq!(seen, [2, 3, 2, 3]);
        assert_eq!(sim.check_all(), Ok(()));

        let mut unreported = sim.trace();
        unreported.push(rda_test::sim::TraceEntry::new(
            Duration::ZERO,
            TraceKind::Gateway,
            "dispatch MESSAGE_CREATE seq 4 epoch 4",
        ));
        assert!(unreported.check_no_lost_events().is_err());
    }

    #[tokio::test]
    async fn a_dispatched_interaction_must_be_answered() {
        let gateway = FakeGateway::start().await.unwrap();
        let sim = Sim::new(9);
        let uri = http::Uri::try_from(gateway.url()).unwrap();
        let builder = ClientBuilder::from_uri(uri);
        let (client, server) = tokio::join!(builder.connect(), gateway.accept());
        let (mut client, _) = client.unwrap();
        let mut connection = server.unwrap();
        sim.dispatch(
            &mut connection,
            "INTERACTION_CREATE",
            r#"{"id":"501","type":2}"#,
        )
        .await
        .unwrap();
        assert!(
            next(&mut client)
                .await
                .unwrap()
                .contains("INTERACTION_CREATE")
        );
        let failure = sim.trace().check_interactions_answered_once().unwrap_err();
        assert!(
            failure.message().contains("501 was never answered"),
            "{failure}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_after_the_shutdown_is_a_failure() {
    let sim = Sim::new(3);
    sim.discord().respond_always(
        Method::Get,
        "/channels/{channel_id}",
        MockResponse::json(200, CHANNEL),
    );
    sim.transport().send(raw_request()).await.unwrap();
    sim.shutdown_complete();
    assert_eq!(sim.check_all(), Ok(()));
    sim.transport().send(raw_request()).await.unwrap();
    let trace = sim.trace();
    let failure = trace.check_no_requests_after_shutdown().unwrap_err();
    assert!(
        failure.to_string().contains("after the shutdown"),
        "{failure}"
    );
}

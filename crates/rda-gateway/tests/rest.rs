//! `HttpRest`: the ready `GatewayRest` over the RDA HTTP client.
#![cfg(feature = "http")]

use std::sync::Arc;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_gateway::rest::{GatewayRest, HttpRest, RestErrorKind};
use rda_http::client::Http;
use rda_http::transport::{Transport, TransportError};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};

/// Answers every request with one fixed response.
struct Fixed {
    status: u16,
    body: &'static str,
}

impl Transport for Fixed {
    fn send(
        &self,
        _request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        let response = http::Response::builder()
            .status(self.status)
            .body(Bytes::from_static(self.body.as_bytes()))
            .unwrap();
        Box::pin(async move { Ok(response) })
    }
}

fn client(status: u16, body: &'static str) -> (HttpRest, rda_base::rt::TaskHandle) {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(Arc::new(Fixed { status, body }))
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    (HttpRest::new(http), task)
}

#[tokio::test]
async fn gateway_bot_is_parsed() {
    let (rest, _task) = client(
        200,
        r#"{"url":"wss://gateway.discord.gg","shards":3,"session_start_limit":{"total":1000,"remaining":990,"reset_after":1000,"max_concurrency":1}}"#,
    );
    let bot = rest.gateway_bot().await.unwrap();
    assert_eq!(
        (
            bot.url.as_str(),
            bot.shards,
            bot.session_start_limit.remaining
        ),
        ("wss://gateway.discord.gg", 3, 990)
    );
}

#[tokio::test]
async fn failures_are_classified_for_the_gateway() {
    let (rest, _task) = client(503, "");
    let error = rest.gateway_bot().await.unwrap_err();
    assert_eq!(error.kind(), RestErrorKind::Retryable { retry_after: None });

    let (rest, _task) = client(401, r#"{"message":"401: Unauthorized","code":0}"#);
    let error = rest.current_user().await.unwrap_err();
    assert_eq!(error.kind(), RestErrorKind::Unauthorized);
    assert!(error.to_string().contains("Developer Portal"));
}

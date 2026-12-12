//! Generated endpoint methods: paths, query strings and response handling.

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::transport::{Transport, TransportError};
use rda_model::id::{ChannelId, MessageId};
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};

/// Answers every request with one fixed response and records the URIs.
struct Fixed {
    status: u16,
    body: &'static str,
    seen: Mutex<Vec<(String, String)>>,
}

impl Transport for Fixed {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        self.seen
            .lock()
            .unwrap()
            .push((request.method().to_string(), request.uri().to_string()));
        let response = http::Response::builder()
            .status(self.status)
            .body(Bytes::from_static(self.body.as_bytes()))
            .unwrap();
        Box::pin(async move { Ok(response) })
    }
}

fn client(status: u16, body: &'static str) -> (Http, Arc<Fixed>) {
    let transport = Arc::new(Fixed {
        status,
        body,
        seen: Mutex::default(),
    });
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .base_url("https://discord.test/api/v10")
        .transport(transport.clone())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    (http, transport)
}

#[tokio::test(start_paused = true)]
async fn methods_build_paths_and_query_strings() {
    let (http, transport) = client(200, "[]");
    let channel = ChannelId::new(10).unwrap();
    let messages = http
        .list_messages(channel)
        .limit(50)
        .before(MessageId::new(99).unwrap())
        .await
        .unwrap();
    assert!(messages.is_empty());
    let seen = transport.seen.lock().unwrap();
    assert_eq!(seen[0].0, "GET");
    assert_eq!(
        seen[0].1,
        "https://discord.test/api/v10/channels/10/messages?limit=50&before=99"
    );
}

#[tokio::test(start_paused = true)]
async fn string_path_parameters_are_encoded() {
    let (http, transport) = client(204, "");
    http.add_my_message_reaction(ChannelId::new(1).unwrap(), MessageId::new(2).unwrap(), "👍")
        .await
        .unwrap();
    http.add_my_message_reaction(ChannelId::new(1).unwrap(), MessageId::new(2).unwrap(), "..")
        .await
        .unwrap();
    let seen = transport.seen.lock().unwrap();
    assert_eq!(
        seen[0].1,
        "https://discord.test/api/v10/channels/1/messages/2/reactions/%F0%9F%91%8D/@me"
    );
    assert_eq!(
        seen[1].1,
        "https://discord.test/api/v10/channels/1/messages/2/reactions/%2E%2E/@me"
    );
}

#[tokio::test(start_paused = true)]
async fn unexpected_bodies_are_json_errors_with_the_raw_body() {
    let (http, _transport) = client(200, r#"{"not": "a channel"}"#);
    let error = http
        .get_channel(ChannelId::new(1).unwrap())
        .await
        .unwrap_err();
    let HttpError::Json { route, body, .. } = &error else {
        panic!("{error}")
    };
    assert_eq!(route, "GET /channels/{channel_id}");
    assert_eq!(body.as_ref(), br#"{"not": "a channel"}"#);
}

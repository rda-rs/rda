//! Forced reconnects of a running client's shards.

#![cfg(feature = "gateway")]

mod support;

use rda::client::{Client, Reconnect};
use rda::event::Ready;
use rda_model::secret::Token;
use support::{LIMIT, connected};
use tokio::time::timeout;

#[tokio::test]
async fn a_running_client_reconnects_a_shard_on_request() {
    let client = Client::builder(Token::new("test.token").unwrap())
        .listen::<Ready>()
        .build()
        .unwrap();
    assert!(
        !client.reconnect_shard(0, Reconnect::Resume),
        "not running yet"
    );
    let mut ready = client.events::<Ready>();
    let mut running = connected(&client).await;
    // Once READY is through, the shard has a session to resume.
    timeout(LIMIT, ready.next()).await.unwrap().unwrap();

    assert!(
        !client.reconnect_shard(1, Reconnect::Resume),
        "there is only shard 0"
    );
    assert!(client.reconnect_shard(0, Reconnect::Resume));
    assert_eq!(
        timeout(LIMIT, running.connection.expect_close())
            .await
            .unwrap()
            .unwrap(),
        Some(4000)
    );
    let mut connection = timeout(LIMIT, support::accept(&running.gateway))
        .await
        .expect("the shard reconnects");
    connection.hello(45_000).await.unwrap();
    let resume = timeout(LIMIT, connection.expect_op(6))
        .await
        .unwrap()
        .unwrap();
    assert!(resume.contains(r#""session_id":"session-1""#), "{resume}");
    running.connection = connection;

    running.stop_within(LIMIT).await;
    assert!(
        !client.reconnect_shard(0, Reconnect::Resume),
        "stopped again"
    );
}

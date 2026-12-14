//! Presence updates from a running client.

mod support;

use rda::client::{BotActivity, BotPresence, Client, CommandError, Reconnect};
use rda::event::Ready;
use rda_model::secret::Token;
use support::{LIMIT, connected};
use tokio::time::timeout;

#[tokio::test]
async fn presences_go_out_with_identify_and_on_request() {
    let client = Client::builder(Token::new("test.token").unwrap())
        .presence(BotPresence::online().activity(BotActivity::playing("chess")))
        .listen::<Ready>()
        .build()
        .unwrap();
    let error = client
        .set_presence(BotPresence::online())
        .await
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<CommandError>(),
        Some(&CommandError::ShardStopped)
    );
    let mut ready = client.events::<Ready>();
    let mut running = connected(&client).await;
    timeout(LIMIT, ready.next()).await.unwrap().unwrap();

    client
        .set_presence(BotPresence::online().activity(BotActivity::custom("Guten Tag")))
        .await
        .unwrap();
    let update = timeout(LIMIT, running.connection.expect_op(3))
        .await
        .unwrap()
        .unwrap();
    assert!(
        update.contains(r#""state":"Guten Tag""#) && update.contains(r#""type":4"#),
        "{update}"
    );
    assert!(
        client
            .set_shard_presence(1, BotPresence::online())
            .await
            .is_err(),
        "there is only shard 0"
    );

    // A new session identifies with the presence set last.
    assert!(client.reconnect_shard(0, Reconnect::Identify));
    timeout(LIMIT, running.connection.expect_close())
        .await
        .unwrap()
        .unwrap();
    let mut connection = timeout(LIMIT, running.gateway.accept())
        .await
        .unwrap()
        .unwrap();
    connection.hello(45_000).await.unwrap();
    let identify = timeout(LIMIT, connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    assert!(identify.contains("Guten Tag"), "{identify}");
    connection
        .ready("session-2", running.gateway.url())
        .await
        .unwrap();
    running.connection = connection;
    running.stop_within(LIMIT).await;
}

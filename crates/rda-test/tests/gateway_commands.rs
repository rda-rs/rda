//! Presence updates and member requests from a running client.

#![cfg(feature = "gateway")]

mod support;

use rda::client::{BotActivity, BotPresence, Client, GatewayCommandError, Reconnect};
use rda::event::{EventCtx, Ready};
use rda::members::{ChunkError, MemberRequest, MemberRequestError};
use rda::tasks::{TaskCtx, TaskOptions, Tasks};
use rda_model::id::GuildId;
use rda_model::secret::Token;
use support::{LIMIT, connected};
use tokio::time::timeout;

/// A guild member with user ID `id`.
fn member(id: u64) -> String {
    format!(
        r#"{{"user": {{"id": "{id}", "username": "u{id}", "discriminator": "0"}},
        "roles": [], "joined_at": "2026-01-01T00:00:00Z", "deaf": false, "mute": false, "flags": 0}}"#
    )
}

/// The `nonce` of a sent opcode 8 command.
fn nonce_of(command: &str) -> String {
    let value: serde_json::Value = serde_json::from_str(command).unwrap();
    value["d"]["nonce"].as_str().unwrap().to_owned()
}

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
        error.downcast_ref::<GatewayCommandError>(),
        Some(&GatewayCommandError::ShardStopped)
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
    let mut connection = timeout(LIMIT, support::accept(&running.gateway))
        .await
        .expect("the shard reconnects");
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

#[tokio::test]
async fn event_handlers_set_the_presence() {
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(|_: Ready, ctx: EventCtx| async move {
            ctx.set_presence(BotPresence::idle().watching("the logs"))
                .await
        })
        .build()
        .unwrap();
    let mut running = connected(&client).await;
    let update = timeout(LIMIT, running.connection.expect_op(3))
        .await
        .unwrap()
        .unwrap();
    assert!(
        update.contains(r#""status":"idle""#)
            && update.contains(r#""name":"the logs""#)
            && update.contains(r#""type":3"#),
        "{update}"
    );
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn tasks_set_the_presence_from_their_first_run() {
    let tasks = Tasks::new().add(
        "status",
        TaskOptions::every(std::time::Duration::from_secs(300)),
        |ctx: TaskCtx| async move {
            ctx.set_presence(BotPresence::dnd().custom_status("Wartung"))
                .await
        },
    );
    let client = Client::builder(Token::new("test.token").unwrap())
        .tasks(tasks)
        .build()
        .unwrap();
    let gateway = rda_test::gateway::FakeGateway::start().await.unwrap();
    let mut running = support::start(&client, gateway).await;
    running.connection.hello(45_000).await.unwrap();
    let identify = timeout(LIMIT, running.connection.expect_op(2))
        .await
        .unwrap()
        .unwrap();
    // The first run may come before the shard identifies (which then
    // carries the presence) or after it (an update follows).
    let sent = if identify.contains("Wartung") {
        identify
    } else {
        running
            .connection
            .ready("session-1", running.gateway.url())
            .await
            .unwrap();
        timeout(LIMIT, running.connection.expect_op(3))
            .await
            .unwrap()
            .unwrap()
    };
    assert!(
        sent.contains(r#""status":"dnd""#) && sent.contains(r#""state":"Wartung""#),
        "{sent}"
    );
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn member_requests_collect_their_chunks() {
    let client = Client::builder(Token::new("test.token").unwrap())
        .listen::<Ready>()
        .build()
        .unwrap();
    let guild = GuildId::new(41).unwrap();
    let mut ready = client.events::<Ready>();
    let mut running = connected(&client).await;
    timeout(LIMIT, ready.next()).await.unwrap().unwrap();

    // Checked locally: the client has neither intent.
    let error = client
        .request_members(MemberRequest::all(guild))
        .await
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<MemberRequestError>(),
        Some(&MemberRequestError::MissingMembersIntent)
    );

    let requesting = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .request_members(MemberRequest::query(guild, "u", 10))
                .await
        }
    });
    let command = timeout(LIMIT, running.connection.expect_op(8))
        .await
        .unwrap()
        .unwrap();
    assert!(
        command.contains(r#""query":"u""#) && command.contains(r#""limit":10"#),
        "{command}"
    );
    let nonce = nonce_of(&command);
    assert_eq!(nonce.len(), 16);
    let chunk = |index: u32, members: &str, nonce: &str| {
        format!(
            r#"{{"guild_id": "41", "members": [{members}], "chunk_index": {index},
            "chunk_count": 2, "nonce": "{nonce}"}}"#
        )
    };
    let connection = &mut running.connection;
    // Another request's chunk is not part of the answer.
    connection
        .dispatch("GUILD_MEMBERS_CHUNK", &chunk(0, &member(9), "other"))
        .await
        .unwrap();
    connection
        .dispatch("GUILD_MEMBERS_CHUNK", &chunk(0, &member(5), &nonce))
        .await
        .unwrap();
    let both = format!("{},{}", member(6), member(7));
    connection
        .dispatch("GUILD_MEMBERS_CHUNK", &chunk(1, &both, &nonce))
        .await
        .unwrap();
    let answer = timeout(LIMIT, requesting).await.unwrap().unwrap().unwrap();
    assert_eq!(answer.guild_id(), guild);
    assert_eq!(answer.nonce(), nonce);
    assert_eq!(answer.chunks().len(), 2);
    let ids: Vec<u64> = answer
        .members()
        .map(|member| member.user.id.get())
        .collect();
    assert_eq!(ids, [5, 6, 7]);

    // Discord rate limits the next one.
    let requesting = tokio::spawn({
        let client = client.clone();
        async move {
            client
                .request_members(MemberRequest::query(guild, "x", 1).nonce("mine"))
                .await
        }
    });
    let command = timeout(LIMIT, running.connection.expect_op(8))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(nonce_of(&command), "mine");
    running
        .connection
        .dispatch(
            "RATE_LIMITED",
            r#"{"opcode": 8, "retry_after": 2.5, "meta": {"guild_id": "41", "nonce": "mine"}}"#,
        )
        .await
        .unwrap();
    let error = timeout(LIMIT, requesting)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<ChunkError>(),
        Some(&ChunkError::RateLimited {
            retry_after: std::time::Duration::from_millis(2500)
        })
    );
    running.stop_within(LIMIT).await;
}

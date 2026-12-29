//! Outgoing middleware on messages sent outside interaction replies:
//! channel sends and edits through a context, replies to gateway messages,
//! and raw `Http` calls, which bypass it.

#![cfg(feature = "gateway")]

use std::sync::{Arc, Mutex};

use rda::ext::{ChannelIdExt as _, MessageExt as _};
use rda::interaction::ctx::Ctx;
use rda::middleware::{self, Middleware, Next, OutgoingKind, point};
use rda::{Error, Result};
use rda_http::api::{CreateMessageRequest, RichEmbed, RichEmbedFooter};
use rda_http::builders::Reply;
use rda_http::route::Method;
use rda_model::id::ChannelId;
use rda_test::bot::TestBot;
use rda_test::mock::{MockDiscord, MockResponse};
use serde_json::Value;

const MESSAGES: &str = "/channels/{channel_id}/messages";
const MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";
const FOOTER: &str = "Sent by the bot";

type Kinds = Arc<Mutex<Vec<OutgoingKind>>>;

/// A REST message `id` in channel 20.
fn message_json(id: u64) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "20", "author": {{"id": "1", "username": "bot",
        "discriminator": "0"}}, "content": "", "timestamp": "2026-01-01T00:00:00Z",
        "edited_timestamp": null, "tts": false, "mention_everyone": false, "mentions": [],
        "mention_roles": [], "attachments": [], "embeds": [], "pinned": false, "type": 0}}"#
    )
}

/// Answers message creates and edits in `discord`.
fn accept_messages(discord: &MockDiscord) {
    discord.respond_always(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message_json(30)),
    );
    discord.respond_always(
        Method::Patch,
        MESSAGE,
        MockResponse::json(200, message_json(30)),
    );
}

/// An outgoing middleware that records the kind of each send and adds an
/// embed with a footer.
fn footer(kinds: &Kinds) -> impl Middleware<point::Outgoing> {
    let kinds = Arc::clone(kinds);
    middleware::outgoing(move |reply: Reply, next: Next<point::Outgoing>| {
        let kinds = Arc::clone(&kinds);
        async move {
            kinds.lock().unwrap().push(next.kind());
            let footer = RichEmbedFooter::new().text(FOOTER);
            next.run(reply.embed(RichEmbed::new().footer(footer))).await
        }
    })
}

/// An outgoing middleware that stops every message saying "secret".
fn no_secrets() -> impl Middleware<point::Outgoing> {
    middleware::outgoing(async |reply: Reply, next| {
        if reply == Reply::new().content("secret") {
            return Err(Error::user("That message can't be sent."));
        }
        next.run(reply).await
    })
}

/// The JSON bodies of the calls to `template`.
fn bodies(discord: &MockDiscord, method: Method, template: &str) -> Vec<Value> {
    discord
        .calls_to(method, template)
        .iter()
        .map(|call| serde_json::from_slice(&call.body).unwrap())
        .collect()
}

fn channel() -> ChannelId {
    ChannelId::new(20).unwrap()
}

/// Posts a release note and corrects it
#[rda::command]
async fn announce(ctx: Ctx) -> Result {
    let sent = channel().send(&ctx, "Release is out").await?;
    sent.edit(&ctx, "Release 1.1 is out").await?;
    ctx.reply("Announced").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn channel_sends_and_edits_through_a_context_pass_outgoing_middleware() {
    let kinds = Kinds::default();
    let bot = TestBot::new(|router| router.middleware(footer(&kinds)).register(announce));
    accept_messages(bot.discord());

    let out = bot.slash("announce").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Announced"));

    let created = bodies(bot.discord(), Method::Post, MESSAGES);
    assert_eq!(created.len(), 1);
    assert_eq!(created[0]["content"], "Release is out");
    assert_eq!(created[0]["embeds"][0]["footer"]["text"], FOOTER);
    let edited = bodies(bot.discord(), Method::Patch, MESSAGE);
    assert_eq!(edited.len(), 1);
    assert_eq!(edited[0]["content"], "Release 1.1 is out");
    assert_eq!(edited[0]["embeds"][0]["footer"]["text"], FOOTER);
    assert_eq!(
        *kinds.lock().unwrap(),
        [
            OutgoingKind::ChannelMessage,
            OutgoingKind::MessageEdit,
            OutgoingKind::InteractionResponse
        ]
    );
}

/// Opens a forum post
#[rda::command]
async fn question(ctx: Ctx) -> Result {
    channel()
        .create_post(&ctx, "How?")
        .content("<@7> knows")
        .await?;
    ctx.reply("Asked").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_first_message_of_a_forum_post_passes_outgoing_middleware() {
    const THREADS: &str = "/channels/{channel_id}/threads";
    let kinds = Kinds::default();
    let bot = TestBot::new(|router| router.middleware(footer(&kinds)).register(question));
    let post = serde_json::json!({
        "id": "30", "type": 11, "guild_id": "9", "parent_id": "20", "owner_id": "2",
        "name": "How?", "flags": 0, "member_count": 0, "message_count": 0,
        "total_message_sent": 0, "rate_limit_per_user": 0,
        "thread_metadata": {"archived": false, "auto_archive_duration": 1440,
            "archive_timestamp": "2026-05-31T00:00:00+00:00", "locked": false}
    });
    let post = MockResponse::json(201, post.to_string());
    bot.discord().respond_always(Method::Post, THREADS, post);

    let out = bot.slash("question").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Asked"));
    let created = bodies(bot.discord(), Method::Post, THREADS);
    assert_eq!(created[0]["message"]["content"], "<@7> knows");
    assert_eq!(created[0]["message"]["embeds"][0]["footer"]["text"], FOOTER);
    assert_eq!(kinds.lock().unwrap()[0], OutgoingKind::ChannelMessage);
}

/// Posts a secret
#[rda::command]
async fn leak(ctx: Ctx) -> Result {
    channel().send(&ctx, "secret").await?;
    ctx.reply("Leaked").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_outgoing_middleware_can_stop_a_channel_send() {
    let bot = TestBot::new(|router| router.middleware(no_secrets()).register(leak));
    accept_messages(bot.discord());

    // The send fails with the middleware's user error, which the handler
    // passes on and the default answer shows.
    let out = bot.slash("leak").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ That message can't be sent.")
    );
    assert!(
        bot.discord().calls_to(Method::Post, MESSAGES).is_empty(),
        "nothing reached Discord"
    );
}

/// Posts a secret through the context's client
#[rda::command]
async fn relay(ctx: Ctx) -> Result {
    channel().send(&ctx.http(), "secret").await?;
    ctx.reply("Leaked").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn the_client_of_a_context_keeps_the_outgoing_middleware() {
    let bot = TestBot::new(|router| router.middleware(no_secrets()).register(relay));
    accept_messages(bot.discord());
    let out = bot.slash("relay").send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ That message can't be sent.")
    );
    assert!(bot.discord().calls_to(Method::Post, MESSAGES).is_empty());
}

/// Posts a secret without the middleware
#[rda::command]
async fn raw(ctx: Ctx) -> Result {
    channel().send(ctx.http().client(), "secret").await?;
    ctx.http()
        .api()
        .create_message(channel(), CreateMessageRequest::new().content("secret"))
        .await?;
    ctx.reply("Sent").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn raw_http_calls_bypass_outgoing_middleware() {
    let kinds = Kinds::default();
    let bot = TestBot::new(|router| {
        router
            .middleware(no_secrets())
            .middleware(footer(&kinds))
            .register(raw)
    });
    accept_messages(bot.discord());

    let out = bot.slash("raw").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Sent"));
    let created = bodies(bot.discord(), Method::Post, MESSAGES);
    assert_eq!(created.len(), 2, "neither send was stopped");
    for body in &created {
        assert_eq!(body["content"], "secret");
        assert!(body.get("embeds").is_none(), "no footer: {body}");
    }
    assert_eq!(
        *kinds.lock().unwrap(),
        [OutgoingKind::InteractionResponse],
        "only the interaction reply passed the middleware"
    );
}

#[cfg(feature = "gateway")]
mod support;

#[cfg(feature = "gateway")]
#[tokio::test]
async fn event_handler_sends_and_message_replies_pass_outgoing_middleware() {
    use rda::client::Client;
    use rda::event::{EventCtx, MessageCreate};
    use rda_model::id::GuildId;
    use rda_model::secret::Token;
    use support::{LIMIT, connected};
    use tokio::time::timeout;

    let kinds = Kinds::default();
    let (done, mut finished) = tokio::sync::mpsc::unbounded_channel::<()>();
    let client = Client::builder(Token::new("test.token").unwrap())
        .middleware(footer(&kinds))
        .on(move |message: MessageCreate, ctx: EventCtx| {
            let done = done.clone();
            async move {
                if &*message.content != "!release" {
                    return Ok(());
                }
                message.reply("Release is out").await?;
                channel().send(&ctx, "Release notes").await?;
                let _ = done.send(());
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let mut bot = connected(&client).await;
    accept_messages(&bot.discord);
    let incoming = r#"{"id": "100", "channel_id": "20", "guild_id": "30", "type": 0,
        "content": "!release", "author": {"id": "40", "username": "a", "discriminator": "0",
        "avatar": null, "global_name": null}, "mentions": [], "mention_roles": [],
        "attachments": [], "embeds": [], "pinned": false, "mention_everyone": false,
        "tts": false, "timestamp": "2026-01-02T03:04:05.678+00:00", "edited_timestamp": null,
        "flags": 0, "components": []}"#;
    bot.connection
        .dispatch("MESSAGE_CREATE", incoming)
        .await
        .unwrap();
    timeout(LIMIT, finished.recv()).await.unwrap().unwrap();

    let created = bodies(&bot.discord, Method::Post, MESSAGES);
    assert_eq!(created.len(), 2);
    assert_eq!(created[0]["content"], "Release is out");
    assert_eq!(created[0]["message_reference"]["message_id"], "100");
    assert_eq!(created[1]["content"], "Release notes");
    for body in &created {
        assert_eq!(body["embeds"][0]["footer"]["text"], FOOTER);
    }
    assert_eq!(
        *kinds.lock().unwrap(),
        [OutgoingKind::ChannelMessage, OutgoingKind::ChannelMessage]
    );
    bot.stop_within(LIMIT).await;
}

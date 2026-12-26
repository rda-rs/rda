//! Components on the answers of prefix commands, end to end: a `Client`
//! against a mock Discord and a fake gateway. The command is a message;
//! the clicks on its answer are interactions.

#![cfg(all(feature = "gateway", feature = "cache"))]

mod support;

use rda::client::Client;
use rda::interaction::component::ComponentCtx;
use rda::interaction::prefix::PrefixConfig;
use rda::interaction::view::{Ui, View};
use rda::prelude::*;
use rda_base::time::Clock as _;
use rda_http::route::Method;
use rda_model::secret::Token;
use rda_rt::tokio::RealClock;
use rda_test::mock::MockResponse;
use support::{LIMIT, Running, click, connected};
use tokio::time::timeout;

const MESSAGES: &str = "/channels/{channel_id}/messages";
const MESSAGE: &str = "/channels/{channel_id}/messages/{message_id}";

/// Picks a color
#[command(prefix_only)]
async fn pick(ctx: Ctx) -> Result {
    let row = Component::row([Button::primary("Red", "pick-red")]);
    let handle = ctx.reply("Pick one.").component(row).await?;
    let click = handle
        .wait_for_click()
        .only_invoker()
        .timeout(secs(20))
        .await?;
    match click {
        Some(click) => {
            click
                .update(format!("{} picked red.", click.user_id()))
                .await?
        }
        None => ctx.followup("Nobody picked.").await?,
    };
    Ok(())
}

struct Counter {
    count: u32,
}

impl View for Counter {
    type Action = String;

    fn render(&self, ui: &mut Ui<Self>) {
        ui.content(format!("Count: {}", self.count));
        ui.buttons([("+1", "inc")]);
    }

    async fn on_action(&mut self, _ctx: ComponentCtx, _action: String) -> Result {
        self.count += 1;
        Ok(())
    }
}

/// Opens a counter
#[command(prefix_only)]
async fn counter(ctx: Ctx) -> Result {
    ctx.reply_view(Counter { count: 0 }).await?;
    Ok(())
}

/// Asks first
#[command(prefix_only, rerun_on_edit)]
async fn wipe(ctx: Ctx, #[option(rest)] _note: Option<String>) -> Result {
    let answer = ctx.confirm("Wipe it?").timeout(secs(20)).answer().await?;
    ctx.followup(format!("answer: {answer:?}")).await?;
    Ok(())
}

/// Shows pages
#[command(prefix_only)]
async fn pages(ctx: Ctx) -> Result {
    ctx.paginate(vec!["page one", "page two"]).await?;
    Ok(())
}

async fn start() -> Running {
    start_with(PrefixConfig::new().prefix("!")).await
}

async fn start_with(prefix: PrefixConfig) -> Running {
    let client = Client::builder(Token::new("test.token").unwrap())
        .commands((pick, counter, wipe, pages))
        .prefix(prefix)
        .intents(Intents::GUILDS)
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let running = connected(&client).await;
    running.discord.respond_always(
        Method::Post,
        MESSAGES,
        MockResponse::json(200, message(900, 3, "sent")),
    );
    running.discord.respond_always(
        Method::Patch,
        MESSAGE,
        MockResponse::json(200, message(900, 3, "edited")),
    );
    running
}

/// Message `id` with `content` by user `author`, in channel 20.
fn message(id: u64, author: u64, content: &str) -> String {
    format!(
        r#"{{"id": "{id}", "channel_id": "20", "type": 0, "content": "{content}",
            "author": {{"id": "{author}", "username": "u", "discriminator": "0"}},
            "mentions": [], "mention_roles": [], "attachments": [], "embeds": [],
            "pinned": false, "mention_everyone": false, "tts": false,
            "timestamp": "2026-01-02T03:04:05.678+00:00", "edited_timestamp": null,
            "flags": 0, "components": []}}"#
    )
}

async fn send(running: &mut Running, id: u64, author: u64, content: &str) {
    running
        .connection
        .dispatch("MESSAGE_CREATE", &message(id, author, content))
        .await
        .unwrap();
}

/// The bodies of the channel messages so far, waiting until there are
/// `count`.
async fn posted(running: &Running, count: usize) -> Vec<serde_json::Value> {
    let clock = RealClock::new();
    timeout(LIMIT, async {
        loop {
            let calls = running.discord.calls_to(Method::Post, MESSAGES);
            if calls.len() >= count {
                return calls
                    .iter()
                    .map(|call| serde_json::from_slice(&call.body).unwrap())
                    .collect();
            }
            clock.sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the messages are sent")
}

/// The custom ID of button `index` in the first row of a message body.
fn custom_id(body: &serde_json::Value, index: usize) -> String {
    body.pointer(&format!("/components/0/components/{index}/custom_id"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or_else(|| panic!("no button {index} in {body}"))
        .to_owned()
}

#[tokio::test]
async fn a_wait_takes_only_the_authors_click_on_the_answer() {
    let mut running = start().await;
    send(&mut running, 100, 40, "!pick").await;
    assert_eq!(posted(&running, 1).await[0]["content"], "Pick one.");
    // Someone else's click goes on to the handlers, which have none for
    // it; the author's is taken by the wait.
    running.interaction(&click(51, 41, 900, "pick-red")).await;
    running.callbacks(1).await;
    running.interaction(&click(52, 40, 900, "pick-red")).await;
    let callbacks = running.callbacks(2).await;
    assert!(
        callbacks[1].contains("40 picked red.") && callbacks[1].contains(r#""type":7"#),
        "{}",
        callbacks[1]
    );
    assert!(!callbacks[0].contains("picked"), "{}", callbacks[0]);
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn a_view_from_a_prefix_command_belongs_to_its_author() {
    let mut running = start().await;
    send(&mut running, 100, 40, "!counter").await;
    let opened = posted(&running, 1).await;
    assert_eq!(opened[0]["content"], "Count: 0");
    let id = custom_id(&opened[0], 0);
    assert!(id.starts_with("v:"), "{id}");
    running.interaction(&click(51, 41, 900, &id)).await;
    let turned_away = running.callbacks(1).await;
    assert!(
        turned_away[0].contains("This menu isn't yours."),
        "{}",
        turned_away[0]
    );
    running.interaction(&click(52, 40, 900, &id)).await;
    let updated = running.callbacks(2).await;
    assert!(updated[1].contains("Count: 1"), "{}", updated[1]);
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn confirm_and_paginate_answer_the_clicks_on_a_prefix_answer() {
    let mut running = start().await;
    send(&mut running, 100, 40, "!wipe").await;
    let question = posted(&running, 1).await;
    let yes = custom_id(&question[0], 0);
    assert_eq!(yes, "rda:confirm:100:yes", "unique to the invoking message");
    running.interaction(&click(51, 41, 900, &yes)).await;
    assert!(running.callbacks(1).await[0].contains("This menu isn't yours."));
    running.interaction(&click(52, 40, 900, &yes)).await;
    let answered = posted(&running, 2).await;
    assert_eq!(answered[1]["content"], "answer: Yes");

    send(&mut running, 101, 40, "!pages").await;
    let first = posted(&running, 3).await;
    assert_eq!(first[2]["content"], "page one");
    let next = custom_id(&first[2], 3);
    assert_eq!(next, "rda:page:101:next");
    running.interaction(&click(53, 40, 900, &next)).await;
    let turned = running.callbacks(3).await;
    assert!(turned[2].contains("page two"), "{}", turned[2]);
    running.stop_within(LIMIT).await;
}

#[tokio::test]
async fn an_edited_command_leaves_the_run_before_behind() {
    use rda::interaction::prefix::EditTracking;

    let tracking = EditTracking::new(secs(60));
    let mut running = start_with(PrefixConfig::new().prefix("!").edit_tracking(tracking)).await;
    let edit = |id: u64, content: &str| message(id, 40, content);
    let answer = |body: &[u8]| serde_json::from_slice::<serde_json::Value>(body).unwrap();

    // The second run asks again on the same message; its click is its own.
    send(&mut running, 100, 40, "!wipe").await;
    let first = custom_id(&posted(&running, 1).await[0], 0);
    let body = edit(100, "!wipe now");
    running
        .connection
        .dispatch("MESSAGE_UPDATE", &body)
        .await
        .unwrap();
    let patches = patched(&running, 1).await;
    let second = custom_id(&answer(&patches[0].body), 0);
    assert_ne!(first, second, "the runs' buttons differ");
    running.interaction(&click(52, 40, 900, &second)).await;
    let answers = posted(&running, 3).await;
    let mut texts: Vec<_> = answers[1..]
        .iter()
        .map(|body| body["content"].as_str().unwrap().to_owned())
        .collect();
    texts.sort();
    assert_eq!(texts, ["answer: TimedOut", "answer: Yes"]);

    // A View of the run before is closed.
    send(&mut running, 101, 40, "!counter").await;
    let view = custom_id(&posted(&running, 4).await[3], 0);
    let before = running.discord.calls_to(Method::Patch, MESSAGE).len();
    let body = edit(101, "!pages");
    running
        .connection
        .dispatch("MESSAGE_UPDATE", &body)
        .await
        .unwrap();
    let patches = patched(&running, before + 1).await;
    assert_eq!(answer(&patches[before].body)["content"], "page one");
    let callbacks = running.callbacks(1).await.len();
    running.interaction(&click(53, 40, 900, &view)).await;
    let expired = running.callbacks(callbacks + 1).await;
    assert!(
        expired[callbacks].contains("This menu expired."),
        "{}",
        expired[callbacks]
    );
    running.stop_within(LIMIT).await;
}

/// The edits of channel messages, waiting until there are `count`.
async fn patched(running: &Running, count: usize) -> Vec<rda_test::mock::MockCall> {
    let clock = RealClock::new();
    timeout(LIMIT, async {
        loop {
            let calls = running.discord.calls_to(Method::Patch, MESSAGE);
            if calls.len() >= count {
                return calls;
            }
            clock.sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the message is edited")
}

//! In-memory Views opened from a command handler, end to end: a `Client`
//! against a mock Discord and a fake gateway.

#![cfg(feature = "gateway")]

mod support;

use rda::client::Client;
use rda::interaction::IncomingInteraction;
use rda::interaction::ctx::{Ctx, State};
use rda::interaction::view::{Ui, View};
use rda_base::rt::BoxFuture;
use rda_model::id::GuildId;
use rda_model::secret::Token;
use support::{LIMIT, click, connected, slash};
use tokio::sync::mpsc;
use tokio::time::timeout;

/// Where the View's actions report what they saw.
struct Report(mpsc::UnboundedSender<String>);

struct Counter {
    count: u32,
}

impl View for Counter {
    fn render(&self, ui: &mut Ui) {
        ui.content(format!("Count: {}", self.count));
        ui.buttons([("+1", "inc")]);
    }

    fn on_action<'a>(
        &'a mut self,
        action: &'a str,
        interaction: &'a IncomingInteraction,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if action == "inc" {
                self.count += 1;
            }
            // The action sees the shared values of the handler that opened
            // the View.
            if let Ok(report) = interaction.state::<Report>() {
                let Report(sender) = &*report;
                let _ = sender.send(format!("{action} -> {}", self.count));
            }
        })
    }
}

/// Opens a counter
#[rda::command]
async fn counter(ctx: Ctx, State(_report): State<Report>) -> rda::Result {
    ctx.reply_view(Counter { count: 0 }).await?;
    Ok(())
}

/// The custom ID of the first button in a callback body.
fn first_custom_id(body: &str) -> String {
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    body.pointer("/data/components/0/components/0/custom_id")
        .and_then(serde_json::Value::as_str)
        .expect("the reply has a button")
        .to_owned()
}

#[tokio::test]
async fn a_command_opens_a_view_whose_clicks_update_it() {
    let (sender, mut received) = mpsc::unbounded_channel();
    let client = Client::builder(Token::new("test.token").unwrap())
        .commands(counter)
        .state(Report(sender))
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    let mut bot = connected(&client).await;
    bot.interaction(&slash(50, 7, "counter")).await;
    let opened = bot.callbacks(1).await;
    assert!(opened[0].contains("Count: 0"), "{}", opened[0]);
    let custom_id = first_custom_id(&opened[0]);
    assert!(custom_id.starts_with("v:"), "{custom_id}");

    // The View belongs to the user who opened it.
    bot.interaction(&click(51, 8, 900, &custom_id)).await;
    let turned_away = bot.callbacks(2).await;
    assert!(
        turned_away[1].contains("This menu isn't yours."),
        "{}",
        turned_away[1]
    );

    bot.interaction(&click(52, 7, 900, &custom_id)).await;
    let reported = timeout(LIMIT, received.recv()).await.unwrap().unwrap();
    assert_eq!(reported, "inc -> 1");
    let updated = bot.callbacks(3).await;
    assert!(updated[2].contains("Count: 1"), "{}", updated[2]);
    assert!(updated[2].contains(r#""type":7"#), "{}", updated[2]);

    bot.stop_within(LIMIT).await;
}

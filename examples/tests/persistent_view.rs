//! Clicks the buttons of the persistent View example, also after a restart.

#![allow(dead_code)] // The bot's `main` is not used here.

include!(concat!(env!("OUT_DIR"), "/persistent_view.rs"));

use std::sync::Arc;

use rda::crypto::{CustomIdSigner, SigningKey};
use rda::time::RealClock;
use rda_test::bot::{TestBot, TestOutcome};

const GUILD: u64 = 100;
const MESSAGE: u64 = 900;

/// A start of the bot, with the store and the key of the ones before.
fn start(store: &Store) -> TestBot {
    let key = SigningKey::new('A', &[7; 32]).unwrap();
    let signer = CustomIdSigner::new(key, Arc::new(RealClock::new()));
    let store = store.clone();
    TestBot::new(move |router| {
        router
            .state(signer)
            .state(store)
            .view::<Meetup>()
            .register(meetup)
    })
}

/// The text and the custom ID of the button `label` in the bot's answer.
fn shown(outcome: &TestOutcome, label: &str) -> (String, String) {
    let message = outcome.reply().unwrap().sent().unwrap();
    let id = message.button(label).unwrap().custom_id.clone().unwrap();
    (message.content.unwrap(), id)
}

#[rda::test]
async fn members_join_and_leave_also_after_a_restart() {
    let store = Store::in_memory();
    let bot = start(&store);
    let command = bot.slash("meetup").guild(GUILD).user(7);
    let posted = command.option("what", "Chess, *Friday*").send().await;
    let (text, join) = shown(&posted, "I'm in");
    assert_eq!(text, "**Chess, \\*Friday\\***\nGoing (0): ");

    // Not only for the user of the command.
    let clicked = bot.click(&join, MESSAGE).guild(GUILD).user(8).send().await;
    let (text, join) = shown(&clicked, "I'm in");
    assert!(text.ends_with("Going (1): <@8>"), "{text}");
    drop(bot);

    let bot = start(&store);
    let clicked = bot.click(&join, MESSAGE).guild(GUILD).user(9).send().await;
    let (text, leave) = shown(&clicked, "I can't");
    assert!(text.ends_with("Going (2): <@8>, <@9>"), "{text}");
    let clicked = bot.click(&leave, MESSAGE).guild(GUILD).user(8).send().await;
    let (text, _) = shown(&clicked, "I'm in");
    assert!(text.ends_with("Going (1): <@9>"), "{text}");
}

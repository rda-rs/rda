//! Lets the time of the scheduled tasks example pass.

#![allow(dead_code)] // The bot's `main` is not used here.

include!(concat!(env!("OUT_DIR"), "/scheduled_tasks.rs"));

use rda_test::client::{TestClient, TestGuild};

const CHANNEL: u64 = 20;
/// The owner of the test application.
const OWNER: u64 = 1;

#[rda::test]
async fn reminders_come_every_two_hours_unless_paused() {
    let server = TestGuild::new(100).channel(CHANNEL, "general");
    let bot = TestClient::start_in([server], |client| {
        client
            .state(ReminderChannel(ChannelId::new(CHANNEL).unwrap()))
            .tasks((show_servers, stretch))
            .commands(reminders)
    })
    .await;
    let sent = || bot.discord().sent_messages().len();
    let switch = async |on: bool| {
        let command = bot.slash("reminders").guild(100).user(OWNER);
        command.option("on", on).send().await
    };
    assert_eq!(sent(), 0, "none at the start");

    bot.advance(mins(121)).await;
    let first = &bot.discord().sent_messages()[0];
    assert_eq!(
        first.content.as_deref(),
        Some("Time to stand up and stretch!")
    );
    assert_eq!(first.channel_id, ChannelId::new(CHANNEL));

    switch(false)
        .await
        .assert_replied_with("The reminders are off.");
    bot.advance(hours(2)).await;
    assert_eq!(sent(), 1);

    switch(true)
        .await
        .assert_replied_with("The reminders are on.");
    bot.advance(hours(2)).await;
    assert_eq!(sent(), 2);
    bot.stop().await;
}

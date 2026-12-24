//! `EventCtx::audit_for` end to end: audit log entries from the fake
//! gateway matched to the events they explain.

#![cfg(feature = "gateway")]

mod support;

use rda::client::Client;
use rda::event::{ChannelDelete, EventCtx, GuildBanAdd};
use rda_base::time::{ms, secs};
use rda_model::gateway::Intents;
use rda_model::id::GuildId;
use rda_model::secret::Token;
use support::{LIMIT, connected};
use tokio::sync::mpsc;
use tokio::time::timeout;

/// A client whose ban handler reports who banned the user, waiting
/// `wait` for the entry. The handler adds the `GUILD_MODERATION` intent,
/// which carries both bans and audit log entries.
fn client(wait: std::time::Duration) -> (Client, mpsc::UnboundedReceiver<String>) {
    let (sender, receiver) = mpsc::unbounded_channel();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |ban: GuildBanAdd, ctx: EventCtx| {
            let sender = sender.clone();
            async move {
                let line = match ctx.audit_for(&ban).timeout(wait).await {
                    Ok(Some(entry)) => format!(
                        "{} banned by {:?}: {:?}",
                        ban.user.id,
                        entry.user_id.map(|id| id.get()),
                        entry.reason.as_deref()
                    ),
                    Ok(None) => format!("{} no entry", ban.user.id),
                    Err(error) => format!("error: {error}"),
                };
                let _ = sender.send(line);
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    (client, receiver)
}

fn banned(user: u64) -> String {
    format!(
        r#"{{"guild_id": "30", "user": {{"id": "{user}", "username": "mia",
        "discriminator": "0", "avatar": null, "global_name": null}}}}"#
    )
}

// discord: developers/resources/audit-log.mdx, "Audit Log Events"
// (MEMBER_BAN_ADD = 22, target_id is the banned user).
fn ban_entry(id: u64, user: u64) -> String {
    format!(
        r#"{{"id": "{id}", "guild_id": "30", "target_id": "{user}", "user_id": "7",
        "action_type": 22, "reason": "spam"}}"#
    )
}

async fn next(received: &mut mpsc::UnboundedReceiver<String>) -> String {
    timeout(LIMIT, received.recv())
        .await
        .expect("the handler reports in time")
        .expect("the handler reports")
}

#[tokio::test]
async fn entries_before_or_after_the_event_are_matched() {
    let (client, mut received) = client(secs(5));
    let mut bot = connected(&client).await;
    // The entry first, then the event it explains.
    bot.connection
        .dispatch("GUILD_AUDIT_LOG_ENTRY_CREATE", &ban_entry(900, 41))
        .await
        .unwrap();
    bot.connection
        .dispatch("GUILD_BAN_ADD", &banned(41))
        .await
        .unwrap();
    assert_eq!(
        next(&mut received).await,
        r#"41 banned by Some(7): Some("spam")"#
    );
    // The event first; the entry for another member does not match.
    bot.connection
        .dispatch("GUILD_BAN_ADD", &banned(42))
        .await
        .unwrap();
    bot.connection
        .dispatch("GUILD_AUDIT_LOG_ENTRY_CREATE", &ban_entry(901, 43))
        .await
        .unwrap();
    bot.connection
        .dispatch("GUILD_AUDIT_LOG_ENTRY_CREATE", &ban_entry(902, 42))
        .await
        .unwrap();
    assert_eq!(
        next(&mut received).await,
        r#"42 banned by Some(7): Some("spam")"#
    );
    bot.stop_within(LIMIT).await;
}

#[tokio::test]
async fn actions_without_an_entry_give_none() {
    let (client, mut received) = client(ms(200));
    let mut bot = connected(&client).await;
    bot.connection
        .dispatch("GUILD_BAN_ADD", &banned(44))
        .await
        .unwrap();
    assert_eq!(next(&mut received).await, "44 no entry");
    bot.stop_within(LIMIT).await;
}

#[tokio::test]
async fn without_audit_log_events_the_lookup_says_what_to_enable() {
    let (sender, mut received) = mpsc::unbounded_channel();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |deleted: ChannelDelete, ctx: EventCtx| {
            let sender = sender.clone();
            async move {
                let line = match ctx.audit_for(&deleted).await {
                    Ok(entry) => format!("{entry:?}"),
                    Err(error) => format!("error: {error}"),
                };
                let _ = sender.send(line);
                Ok(())
            }
        })
        .dev_guild(GuildId::new(5).unwrap())
        .build()
        .unwrap();
    assert!(!client.intents().contains(Intents::GUILD_MODERATION));
    let mut bot = connected(&client).await;
    bot.connection
        .dispatch(
            "CHANNEL_DELETE",
            r#"{"id": "20", "guild_id": "30", "type": 0, "name": "general", "position": 0, "flags": 0}"#,
        )
        .await
        .unwrap();
    let line = next(&mut received).await;
    assert!(line.contains("GUILD_MODERATION"), "{line}");
    bot.stop_within(LIMIT).await;
}

#[cfg(feature = "cache")]
#[tokio::test]
async fn a_bot_that_may_not_see_the_log_can_ask_to_be_told() {
    const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");
    const EVERYONE: &str = r#"{"id": "30", "name": "@everyone", "color": 0, "colors":
        {"primary_color": 0, "secondary_color": null, "tertiary_color": null}, "hoist": false,
        "position": 0, "permissions": "1024", "managed": false, "mentionable": false, "flags": 0}"#;
    let (sender, mut received) = mpsc::unbounded_channel();
    let client = Client::builder(Token::new("test.token").unwrap())
        .on(move |ban: GuildBanAdd, ctx: EventCtx| {
            let sender = sender.clone();
            async move {
                let looked = ctx
                    .audit_for(&ban)
                    .timeout(ms(1))
                    .require_permission()
                    .await;
                let _ = sender.send(match looked {
                    Ok(_) => "looked".to_owned(),
                    Err(error) => error.to_string(),
                });
                Ok(())
            }
        })
        .build()
        .unwrap();
    let mut bot = connected(&client).await;
    // The server is not known yet: Discord decides.
    bot.connection
        .dispatch("GUILD_BAN_ADD", &banned(41))
        .await
        .unwrap();
    assert_eq!(next(&mut received).await, "looked");
    // The fixture's only member becomes the bot, without a role, in a
    // server of someone else.
    let user = client.cache().unwrap().current_user_id().unwrap();
    let guild = FIXTURE
        .replace("197038439483310086", "30")
        .replace(r#""owner_id": "80351110224678912""#, r#""owner_id": "2""#)
        .replace("80351110224678912", &user.to_string())
        .replacen(
            "\n  \"roles\": [],",
            &format!("\n  \"roles\": [{EVERYONE}],"),
            1,
        );
    bot.connection
        .dispatch("GUILD_CREATE", &guild)
        .await
        .unwrap();
    bot.connection
        .dispatch("GUILD_BAN_ADD", &banned(42))
        .await
        .unwrap();
    let refused = next(&mut received).await;
    assert!(refused.contains("View Audit Log"), "{refused}");
    bot.stop_within(LIMIT).await;
}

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

/// The one named in the first line of the log: who did it, for each event.
async fn blame(ctx: &EventCtx, event: &impl rda::event::audit::AuditSubject) -> String {
    match ctx.audit_for(event).timeout(secs(2)).await {
        Ok(Some(entry)) => format!("{:?}", entry.user_id.map(|id| id.get())),
        Ok(None) => "nobody".to_owned(),
        Err(error) => format!("error: {error}"),
    }
}

/// An entry of `action` about member 41, with `changes` as JSON.
fn member_entry(id: u64, moderator: u64, action: u8, changes: &str) -> String {
    format!(
        r#"{{"id": "{id}", "guild_id": "30", "target_id": "41", "user_id": "{moderator}",
        "action_type": {action}, "changes": {changes}}}"#
    )
}

fn member(roles: &str, nick: &str) -> String {
    format!(
        r#"{{"guild_id": "30", "roles": {roles}, "nick": {nick}, "avatar": null,
        "premium_since": null, "joined_at": "2026-01-02T03:04:05+00:00", "pending": false,
        "deaf": false, "mute": false, "flags": 0, "user": {{"id": "41", "username": "mia",
        "discriminator": "0", "avatar": null, "global_name": null}}}}"#
    )
}

#[cfg(feature = "cache")]
#[tokio::test]
async fn a_change_is_not_blamed_on_who_made_the_one_before() {
    use rda::cache::{CachePolicy, MemberPolicy};
    use rda::event::GuildMemberUpdate;

    const MEMBERS: u64 = 1 << 15;
    let (sender, mut received) = mpsc::unbounded_channel();
    let client = Client::builder(Token::new("test.token").unwrap())
        .cache(CachePolicy::default().members(MemberPolicy::all()))
        .intents(Intents::GUILD_MODERATION)
        .on(move |update: GuildMemberUpdate, ctx: EventCtx| {
            let sender = sender.clone();
            async move {
                let _ = sender.send(blame(&ctx, &update).await);
                Ok(())
            }
        })
        .build()
        .unwrap();
    let mut bot = support::connected_with_flags(&client, MEMBERS).await;
    let guild = include_str!("../../rda-model/tests/fixtures/guild_create.json")
        .replace("197038439483310086", "30");
    bot.connection
        .dispatch("GUILD_CREATE", &guild)
        .await
        .unwrap();
    let role = r#"[{"key": "$add", "new_value": [{"id": "201", "name": "Mod"}]}]"#;
    let nick = r#"[{"key": "nick", "new_value": "Mia"}]"#;
    for (name, data) in [
        ("GUILD_MEMBER_ADD", member("[]", "null")),
        // Moderator 7 gives a role.
        (
            "GUILD_AUDIT_LOG_ENTRY_CREATE",
            member_entry(900, 7, 25, role),
        ),
        ("GUILD_MEMBER_UPDATE", member(r#"["201"]"#, "null")),
        // Moderator 8 sets the nickname; the entry comes after the event.
        ("GUILD_MEMBER_UPDATE", member(r#"["201"]"#, r#""Mia""#)),
    ] {
        bot.connection.dispatch(name, &data).await.unwrap();
    }
    assert_eq!(next(&mut received).await, "Some(7)");
    bot.connection
        .dispatch(
            "GUILD_AUDIT_LOG_ENTRY_CREATE",
            &member_entry(901, 8, 24, nick),
        )
        .await
        .unwrap();
    assert_eq!(next(&mut received).await, "Some(8)");
    // A change that is in no entry.
    bot.connection
        .dispatch("GUILD_MEMBER_UPDATE", &member(r#"["201"]"#, r#""Mia""#))
        .await
        .unwrap();
    assert_eq!(next(&mut received).await, "nobody");
    bot.stop_within(LIMIT).await;
}

#[tokio::test]
async fn who_leaves_after_a_kick_was_not_kicked_again() {
    use rda::event::GuildMemberRemove;

    const MEMBERS: u64 = 1 << 15;
    let (sender, mut received) = mpsc::unbounded_channel();
    let client = Client::builder(Token::new("test.token").unwrap())
        .intents(Intents::GUILD_MODERATION)
        .on(move |left: GuildMemberRemove, ctx: EventCtx| {
            let sender = sender.clone();
            async move {
                let _ = sender.send(blame(&ctx, &left).await);
                Ok(())
            }
        })
        .build()
        .unwrap();
    let mut bot = support::connected_with_flags(&client, MEMBERS).await;
    let entry = member_entry(900, 7, 20, "[]");
    bot.connection
        .dispatch("GUILD_AUDIT_LOG_ENTRY_CREATE", &entry)
        .await
        .unwrap();
    for expected in ["Some(7)", "nobody"] {
        bot.connection
            .dispatch("GUILD_MEMBER_REMOVE", &banned(41))
            .await
            .unwrap();
        assert_eq!(next(&mut received).await, expected);
    }
    bot.stop_within(LIMIT).await;
}

/// Entries for moved members name no target, only the channel.
#[tokio::test]
async fn entries_without_a_target_are_found_by_their_action() {
    use rda::event::VoiceStateUpdate;
    use rda_model::audit_log::AuditLogActionType;

    let (sender, mut received) = mpsc::unbounded_channel();
    let client = Client::builder(Token::new("test.token").unwrap())
        .intents(Intents::GUILD_MODERATION)
        .on(move |voice: VoiceStateUpdate, ctx: EventCtx| {
            let sender = sender.clone();
            async move {
                let entry = ctx
                    .audit_entry(voice.guild_id.unwrap(), &[AuditLogActionType::MemberMove])
                    .filter({
                        let channel = voice.channel_id;
                        move |entry| entry.channel_id() == channel
                    })
                    .timeout(ms(500))
                    .await?;
                let _ = sender.send(format!("{:?}", entry.and_then(|entry| entry.user_id)));
                Ok(())
            }
        })
        .build()
        .unwrap();
    let mut bot = connected(&client).await;
    // discord: developers/resources/audit-log.mdx, "Audit Log Events"
    // (MEMBER_MOVE = 26) and "Optional Audit Entry Info".
    let entry = r#"{"id": "900", "guild_id": "30", "target_id": null, "user_id": "7",
        "action_type": 26, "options": {"channel_id": "51", "count": "1"}}"#;
    bot.connection
        .dispatch("GUILD_AUDIT_LOG_ENTRY_CREATE", entry)
        .await
        .unwrap();
    for (channel, found) in [(52, false), (51, true)] {
        let voice = format!(
            r#"{{"guild_id": "30", "channel_id": "{channel}", "user_id": "41",
            "session_id": "s", "deaf": false, "mute": false, "self_deaf": false,
            "self_mute": false, "self_video": false, "suppress": false,
            "request_to_speak_timestamp": null}}"#
        );
        bot.connection
            .dispatch("VOICE_STATE_UPDATE", &voice)
            .await
            .unwrap();
        assert_eq!(next(&mut received).await != "None", found, "{channel}");
    }
    bot.stop_within(LIMIT).await;
}

#[test]
fn an_entry_without_an_action_type_keeps_the_rest() {
    let entry = ban_entry(9, 8).replace("22", "null");
    let entry: rda::model::gateway::GuildAuditLogEntryCreate =
        serde_json::from_str(&entry).unwrap();
    assert_eq!(entry.action_type, None);
    assert_eq!(entry.reason.as_deref(), Some("spam"));
}

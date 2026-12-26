//! Options that name a Discord object (users, members, roles, channels,
//! attachments), read from the interaction's resolved data.

#![cfg(feature = "gateway")]

use rda::interaction::builder::CommandBuilder;
use rda::interaction::command::{Command, SlashOption};
use rda::interaction::ctx::Ctx;
use rda::interaction::resolved::{
    Member, Mentionable, ResolvedChannel, TextChannel, Thread, UserOrMember, VoiceChannel,
};
use rda_model::channel::ChannelType;
use rda_model::command::OptionKind;
use rda_model::guild::GuildRole;
use rda_model::message::Attachment;
use rda_model::user::User;
use rda_test::bot::TestBot;
use serde_json::{Value, json};

const GUILD: u64 = 500;

/// Shows who someone is
#[rda::command]
async fn whois(
    ctx: Ctx,
    #[option(desc = "Who")] user: User,
    #[option(desc = "Their role")] role: Option<GuildRole>,
) -> rda::Result {
    let role = role.map_or_else(|| "none".to_owned(), |role| role.name.to_string());
    ctx.reply(format!("{} {role}", user.username)).await?;
    Ok(())
}

/// Shows a member's server name
#[rda::command]
async fn nick(ctx: Ctx, #[option(desc = "Who")] member: Member) -> rda::Result {
    ctx.reply(format!(
        "{} {}",
        member.display_name(),
        member
            .member
            .joined_at
            .map_or_else(|| "no join time".to_owned(), |joined| joined.to_string())
    ))
    .await?;
    Ok(())
}

/// Greets a member, or a user outside a server
#[rda::command]
async fn greet(
    ctx: Ctx,
    #[option(desc = "Who")] member: Option<Member>,
    #[option(desc = "Who, as a user")] user: Option<User>,
) -> rda::Result {
    let text = match (member, user) {
        (Some(member), _) => format!("member {}", member.display_name()),
        (None, Some(user)) => format!("user {}", user.username),
        (None, None) => "nobody".to_owned(),
    };
    ctx.reply(text).await?;
    Ok(())
}

/// Mentions a user or role
#[rda::command]
async fn mention(ctx: Ctx, #[option(desc = "What")] target: Mentionable) -> rda::Result {
    let text = match target {
        Mentionable::Member(member) => format!("member {}", member.display_name()),
        Mentionable::User(user) => format!("user {}", user.username),
        Mentionable::Role(role) => format!("role {}", role.name),
        _ => "other".to_owned(),
    };
    ctx.reply(text).await?;
    Ok(())
}

/// Shares a file
#[rda::command]
async fn share(
    ctx: Ctx,
    #[option(desc = "The file", types = ["image", ".zip"])] file: Attachment,
    #[option(desc = "A second file", types = [".pdf"])] extra: Option<Attachment>,
) -> rda::Result {
    let extra = extra.map_or_else(|| "none".to_owned(), |extra| extra.filename.to_string());
    ctx.reply(format!("{} {extra}", file.filename)).await?;
    Ok(())
}

/// Moves a conversation
#[rda::command]
async fn move_talk(
    ctx: Ctx,
    #[option(desc = "Where to")] to: TextChannel,
    #[option(desc = "Which voice channel")] voice: Option<VoiceChannel>,
    #[option(desc = "A thread or announcement", channel_types = [public_thread, announcement])]
    other: Option<ResolvedChannel>,
    #[option(desc = "Which thread")] thread: Option<Thread>,
) -> rda::Result {
    let voice = voice.map_or_else(|| "none".to_owned(), |voice| voice.name.clone());
    let other = other.map_or_else(|| "none".to_owned(), |other| other.name);
    let thread = thread.map_or_else(|| "none".to_owned(), |thread| thread.name.clone());
    ctx.reply(format!("{} {voice} {other} {thread}", to.name))
        .await?;
    Ok(())
}

/// The options of `command`'s definition, as Discord receives them.
fn options(command: &impl Command) -> Vec<Value> {
    let spec = command.spec();
    assert_eq!(spec.validate(), Ok(()));
    let json: Value = serde_json::from_str(&spec.normalized().to_json()).unwrap();
    json["options"].as_array().cloned().unwrap_or_default()
}

#[test]
fn channel_parameters_set_the_option_type_and_channel_types() {
    let options = options(&move_talk);
    let summary: Vec<_> = options
        .iter()
        .map(|option| {
            (
                option["name"].as_str().unwrap().to_owned(),
                option["type"].as_u64().unwrap(),
                option["channel_types"].clone(),
                option.get("required").is_some(),
            )
        })
        .collect();
    // Normalized form sorts the channel types.
    assert_eq!(
        summary,
        [
            ("to".to_owned(), 7, serde_json::json!([0, 5]), true),
            ("voice".to_owned(), 7, serde_json::json!([2, 13]), false),
            ("other".to_owned(), 7, serde_json::json!([5, 11]), false),
            (
                "thread".to_owned(),
                7,
                serde_json::json!([10, 11, 12]),
                false
            ),
        ]
    );
}

#[test]
fn attachment_types_are_part_of_the_definition() {
    let options = options(&share);
    assert_eq!(options[0]["type"], 11);
    assert_eq!(
        options[0]["file_types"],
        serde_json::json!(["image", ".zip"])
    );
    assert_eq!(options[0]["required"], true);
    assert_eq!(options[1]["file_types"], serde_json::json!([".pdf"]));
    assert!(options[1].get("required").is_none());
}

fn bot() -> TestBot {
    TestBot::new(|router| {
        router
            .register(whois)
            .register(nick)
            .register(greet)
            .register(mention)
            .register(move_talk)
            .register(share)
            .register(
                CommandBuilder::slash("topic", "Shows a channel's name")
                    .option(<TextChannel as SlashOption>::option(
                        "where",
                        "Which channel",
                    ))
                    .handler(async |ctx: Ctx| {
                        let channel: TextChannel = ctx.option("where")?;
                        ctx.reply(format!("#{}", channel.name)).await?;
                        Ok(())
                    }),
            )
    })
}

#[test]
fn object_parameters_set_their_option_types() {
    let types = |options: Vec<Value>| -> Vec<u64> {
        options
            .iter()
            .map(|option| option["type"].as_u64().unwrap())
            .collect()
    };
    assert_eq!(types(options(&whois)), [6, 8]);
    assert_eq!(types(options(&nick)), [6]);
    assert_eq!(types(options(&greet)), [6, 6]);
    assert_eq!(types(options(&mention)), [9]);
    assert_eq!(types(options(&share)), [11, 11]);
}

#[tokio::test(start_paused = true)]
async fn users_and_roles_come_from_the_resolved_data() {
    let bot = bot();
    let out = bot
        .slash("whois")
        .user_option("user", 7)
        .role_option("role", 8)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("user-7 role-8"));
    let out = bot.slash("whois").user_option("user", 7).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("user-7 none"));
}

#[tokio::test(start_paused = true)]
async fn a_member_is_read_in_a_server_and_refused_in_a_dm() {
    let bot = bot();
    let out = bot
        .slash("nick")
        .guild(GUILD)
        .member_option("member", 7)
        .resolved(
            "members",
            7,
            json!({"nick": "Kapitän", "roles": [], "joined_at": "2026-02-01T00:00:00Z",
                "flags": 0, "pending": false}),
        )
        .send()
        .await;
    let content = out.reply().unwrap().content().unwrap().to_owned();
    assert!(content.starts_with("Kapitän 2026-02-01"), "{content}");

    let out = bot.slash("nick").user_option("member", 7).send().await;
    let reply = out.reply().unwrap();
    assert_eq!(reply.content(), Some("❌ This only works in a server."));
    assert!(reply.ephemeral());

    let out = bot
        .slash("nick")
        .guild(GUILD)
        .user_option("member", 7)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ `member` is not a member of this server.")
    );
}

/// Shows whether someone is a member
#[rda::command]
async fn standing(
    ctx: Ctx,
    #[option(desc = "Who")] user: UserOrMember,
    #[option(desc = "Why")] reason: Option<String>,
) -> rda::Result {
    let roles = user.member.as_ref().map(|member| member.member.roles.len());
    let reason = reason.unwrap_or_default();
    ctx.reply(format!("{} {roles:?}{reason}", user.display_name()))
        .await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_user_or_member_takes_everyone_and_knows_the_members() {
    let bot = TestBot::new(|router| router.register(standing));
    let out = bot
        .slash("standing")
        .guild(GUILD)
        .member_option("user", 7)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("user-7 Some(0)"));
    let stranger = bot.slash("standing").guild(GUILD).user_option("user", 7);
    let out = stranger.send().await;
    assert_eq!(out.reply().unwrap().content(), Some("user-7 None"));
    let out = bot.slash("standing").user_option("user", 7).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("user-7 None"));
    assert_eq!(options(&standing)[0]["type"], 6);
}

#[tokio::test(start_paused = true)]
async fn an_optional_member_is_none_in_a_dm() {
    let bot = bot();
    let out = bot
        .slash("greet")
        .user_option("member", 7)
        .user_option("user", 7)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("user user-7"));
    let out = bot
        .slash("greet")
        .guild(GUILD)
        .member_option("member", 7)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("member user-7"));
    let out = bot.slash("greet").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("nobody"));
}

#[tokio::test(start_paused = true)]
async fn a_mentionable_reads_as_a_member_user_or_role() {
    let user = json!({"id": "7", "username": "ada", "discriminator": "0"});
    let member = json!({"roles": [], "joined_at": "2026-01-01T00:00:00Z", "flags": 0,
        "pending": false});
    let bot = bot();
    let out = bot
        .slash("mention")
        .guild(GUILD)
        .typed_option("target", OptionKind::Mentionable, "7")
        .resolved("users", 7, user.clone())
        .resolved("members", 7, member)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("member ada"));
    let out = bot
        .slash("mention")
        .typed_option("target", OptionKind::Mentionable, "7")
        .resolved("users", 7, user)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("user ada"));
    let out = bot.slash("mention").role_option("target", 8).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("role role-8"));
}

#[tokio::test(start_paused = true)]
async fn channels_are_read_by_kind() {
    let bot = bot();
    let out = bot
        .slash("move_talk")
        .guild(GUILD)
        .channel_option("to", 20, ChannelType::GuildText)
        .channel_option("voice", 21, ChannelType::GuildStageVoice)
        .channel_option("thread", 22, ChannelType::PublicThread)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("channel-20 channel-21 none channel-22")
    );
    // A channel of another kind means the registered command is stale.
    let out = bot
        .slash("move_talk")
        .guild(GUILD)
        .channel_option("to", 21, ChannelType::GuildVoice)
        .send()
        .await;
    let content = out.reply().unwrap().content().unwrap();
    assert!(content.contains("Something went wrong"), "{content}");
}

#[tokio::test(start_paused = true)]
async fn the_builder_reads_typed_channels_too() {
    let bot = bot();
    let out = bot
        .slash("topic")
        .guild(GUILD)
        .channel_option("where", 20, ChannelType::GuildAnnouncement)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("#channel-20"));
}

#[tokio::test(start_paused = true)]
async fn attachments_are_checked_against_their_types() {
    let bot = bot();
    let out = bot
        .slash("share")
        .attachment_option("file", 30, "photo.png", "image/png")
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("photo.png none"));
    let out = bot
        .slash("share")
        .attachment_option("file", 30, "Backup.ZIP", "application/zip")
        .attachment_option("extra", 31, "notes.pdf", "application/pdf")
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Backup.ZIP notes.pdf"));
    let out = bot
        .slash("share")
        .attachment_option("file", 30, "notes.pdf", "application/pdf")
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ `file` must be an image or a .zip file.")
    );
    let out = bot
        .slash("share")
        .attachment_option("file", 30, "photo.png", "image/png")
        .attachment_option("extra", 31, "clip.mp4", "video/mp4")
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ `extra` must be a .pdf file.")
    );
}

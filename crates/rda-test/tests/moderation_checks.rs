//! The moderation predicates (`bannable`, `moderation_block_by`, ...) in a
//! command, against the cache and a mock Discord.
#![cfg(all(feature = "gateway", feature = "cache"))]

use std::sync::Arc;

use rda::cache::Cache;
use rda::helpers::moderation::check_target;
use rda::interaction::ctx::Ctx;
use rda::interaction::resolved::Member;
use rda::prelude::{
    ChannelId, ChannelIdExt as _, GuildIdExt as _, InteractionContext, ModerationAction,
    ModerationExt as _, RoleId,
};
use rda_http::route::Method;
use rda_model::channel::ChannelType;
use rda_model::gateway::{DispatchEvent, EventKind};
use rda_model::permissions::Permissions;
use rda_test::bot::{TestBot, TestOutcome};
use rda_test::mock::MockResponse;
use serde_json::json;

const GUILD: u64 = 197_038_439_483_310_086;
const BOT: u64 = 80_351_110_224_678_912;
const OWNER: u64 = 1;
const MODERATOR: u64 = 9;
const TARGET: u64 = 7;
const BOT_ROLE: u64 = 20;
const MOD: u64 = 30;
const SENIOR: u64 = 40;
const BANS: &str = "/guilds/{guild_id}/bans/{user_id}";
const FIXTURE: &str = include_str!("../../rda-model/tests/fixtures/guild_create.json");

fn event(kind: EventKind, json: &str) -> DispatchEvent {
    DispatchEvent::from_json(kind, &mut json.as_bytes().to_vec()).unwrap()
}

fn role(id: u64, position: i64, name: &str, permissions: Permissions) -> String {
    format!(
        r#"{{"id":"{id}","name":"{name}","color":0,"colors":{{"primary_color":0,"secondary_color":null,"tertiary_color":null}},"hoist":false,"position":{position},"permissions":"{}","managed":false,"mentionable":false,"flags":0}}"#,
        permissions.bits()
    )
}

/// A cache of a guild owned by user 1, where the bot has "Bot" (Ban
/// Members) below "Mod" (Ban Members) below "Senior".
fn cache() -> Arc<Cache> {
    cache_where_everyone_has(Permissions::VIEW_CHANNEL)
}

/// The same with these permissions for every member.
fn cache_where_everyone_has(permissions: Permissions) -> Arc<Cache> {
    let cache = Cache::new();
    cache.apply(&event(
        EventKind::Ready,
        &format!(
            r#"{{"v":10,"session_id":"s","resume_gateway_url":"wss://x","guilds":[{{"id":"{GUILD}","unavailable":true}}],"user":{{"id":"{BOT}","username":"bot","discriminator":"0","global_name":null,"avatar":null}},"application":{{"id":"1","flags":0}}}}"#
        ),
    ));
    let roles = [
        role(GUILD, 0, "@everyone", permissions),
        role(BOT_ROLE, 1, "Bot", Permissions::BAN_MEMBERS),
        role(MOD, 2, "Mod", Permissions::BAN_MEMBERS),
        role(SENIOR, 3, "Senior", Permissions::empty()),
    ];
    let guild = FIXTURE
        .replace(
            r#""owner_id": "80351110224678912""#,
            &format!(r#""owner_id": "{OWNER}""#),
        )
        .replacen(
            "\n  \"roles\": [],",
            &format!("\n  \"roles\": [{}],", roles.join(",")),
            1,
        )
        .replacen(
            r#""roles": [], "joined_at""#,
            &format!(r#""roles": ["{BOT_ROLE}"], "joined_at""#),
            1,
        );
    cache.apply(&event(EventKind::GuildCreate, &guild));
    Arc::new(cache)
}

/// Bans a member
#[rda::command(guild_only)]
async fn ban(ctx: Ctx, target: Member) -> rda::Result {
    let moderator = ctx.member()?;
    if let Some(block) = target.moderation_block_by(&ctx, moderator, ModerationAction::Ban)? {
        rda::bail!("You can't: {block}.");
    }
    if let Some(block) = target.moderation_block(&ctx, ModerationAction::Ban)? {
        rda::bail!("I can't: {block}.");
    }
    // The bool forms agree with the blocks.
    assert!(target.bannable(&ctx)?);
    assert!(target.manageable(&ctx)?);
    assert!(!target.kickable(&ctx)?, "nobody has Kick Members");
    ctx.guild_id()?.ban(&ctx, target.id()).await?;
    ctx.reply(format!("Banned {}.", target.id())).await?;
    Ok(())
}

fn bot() -> TestBot {
    let bot = TestBot::new(|router| router.state(cache()).register(ban));
    bot.discord()
        .respond_always(Method::Put, BANS, MockResponse::no_content());
    bot
}

/// `/ban` used by `user` with `user_roles` on `target` with `target_roles`.
async fn run(
    bot: &TestBot,
    user: u64,
    user_roles: &[u64],
    target: u64,
    target_roles: &[u64],
) -> TestOutcome {
    let roles: Vec<String> = target_roles.iter().map(ToString::to_string).collect();
    bot.slash("ban")
        .guild(GUILD)
        .user(user)
        .member_roles(user_roles)
        .user_option("target", target)
        .resolved(
            "members",
            target,
            json!({"nick": null, "roles": roles, "joined_at": "2026-01-01T00:00:00Z",
                   "flags": 0, "pending": false, "permissions": "0"}),
        )
        .send()
        .await
}

fn content(outcome: &TestOutcome) -> String {
    outcome
        .reply()
        .and_then(|reply| reply.content())
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test(start_paused = true)]
async fn a_member_below_both_is_banned() {
    let bot = bot();

    let outcome = run(&bot, MODERATOR, &[MOD], TARGET, &[]).await;

    assert_eq!(content(&outcome), format!("Banned {TARGET}."));
    assert_eq!(bot.discord().calls_to(Method::Put, BANS).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_moderators_hierarchy_is_checked() {
    let bot = bot();

    let outcome = run(&bot, MODERATOR, &[MOD], TARGET, &[SENIOR]).await;

    assert!(
        content(&outcome).ends_with(
            "You can't: the target member's highest role 'Senior' is above the acting \
             member's highest role 'Mod'."
        ),
        "{}",
        content(&outcome)
    );
    assert!(bot.discord().calls_to(Method::Put, BANS).is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_bots_hierarchy_is_checked_even_for_the_owner() {
    let bot = bot();

    let outcome = run(&bot, OWNER, &[], TARGET, &[MOD]).await;

    assert!(
        content(&outcome).ends_with(
            "I can't: the target member's highest role 'Mod' is above the acting member's \
             highest role 'Bot'."
        ),
        "{}",
        content(&outcome)
    );
    assert!(bot.discord().calls_to(Method::Put, BANS).is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_owner_and_the_bot_itself_are_refused() {
    let bot = bot();

    let owner = run(&bot, MODERATOR, &[MOD], OWNER, &[]).await;
    let itself = run(&bot, MODERATOR, &[MOD], BOT, &[BOT_ROLE]).await;
    let yourself = run(&bot, MODERATOR, &[MOD], MODERATOR, &[MOD]).await;

    assert!(content(&owner).ends_with("You can't: the target member owns the server."));
    assert!(content(&itself).ends_with("I can't: the target member is the acting member."));
    assert!(content(&yourself).ends_with("You can't: the target member is the acting member."));
    assert!(bot.discord().calls_to(Method::Put, BANS).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_moderator_without_the_permission_is_refused() {
    let bot = bot();

    let outcome = run(&bot, MODERATOR, &[SENIOR], TARGET, &[]).await;

    assert!(
        content(&outcome).ends_with("You can't: the acting member is missing Ban Members."),
        "{}",
        content(&outcome)
    );
}

#[tokio::test(start_paused = true)]
async fn a_guild_not_in_the_cache_asks_the_user_to_try_again() {
    // The guild has not arrived yet: the cache knows nothing about it.
    let bot = TestBot::new(|router| router.state(Arc::new(Cache::new())).register(ban));
    bot.discord()
        .respond_always(Method::Put, BANS, MockResponse::no_content());

    let english = run(&bot, MODERATOR, &[MOD], TARGET, &[]).await;
    let german = {
        let roles: [String; 0] = [];
        bot.slash("ban")
            .guild(GUILD)
            .user(MODERATOR)
            .member_roles([MOD])
            .locale("de")
            .user_option("target", TARGET)
            .resolved(
                "members",
                TARGET,
                json!({"nick": null, "roles": roles, "joined_at": "2026-01-01T00:00:00Z",
                       "flags": 0, "pending": false, "permissions": "0"}),
            )
            .send()
            .await
    };

    assert_eq!(
        content(&english),
        "❌ The server is not loaded yet; try again in a moment."
    );
    assert!(english.reply().is_some_and(|reply| reply.ephemeral()));
    assert_eq!(
        content(&german),
        "❌ Der Server ist noch nicht geladen; versuche es gleich noch einmal."
    );
    assert!(bot.discord().calls_to(Method::Put, BANS).is_empty());
}

/// Chooses a role
#[rda::command(guild_only, name = "choose")]
async fn choose_role(ctx: Ctx, role: RoleId) -> rda::Result {
    choose_for(&ctx, role).await
}

/// Works for commands, buttons and forms.
async fn choose_for(ctx: &impl InteractionContext, role: RoleId) -> rda::Result {
    rda::helpers::roles::check_role_choice(ctx, role).await?;
    // The context itself goes to the helpers.
    ctx.channel_id()
        .send(ctx, format!("Chosen at {}.", ctx.now().as_unix_millis()))
        .await?;
    ctx.reply("Chosen.").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_chosen_role_is_checked_for_the_bot_and_the_member() {
    let bot = TestBot::new(|router| router.state(cache()).register(choose_role));
    let choose = async |role: u64| {
        let outcome = bot
            .slash("choose")
            .guild(GUILD)
            .user(MODERATOR)
            .member_roles([MOD])
            .option("role", role.to_string())
            .send()
            .await;
        content(&outcome)
    };
    let missing = choose(BOT_ROLE).await;
    assert!(
        missing.contains("I need the Manage Roles permission"),
        "{missing}"
    );
    let everyone = choose(GUILD).await;
    assert!(everyone.contains("Choose another role."), "{everyone}");
}

#[tokio::test(start_paused = true)]
async fn a_chosen_role_is_checked_without_a_cache() {
    const SERVER: &str = "/guilds/{guild_id}";
    let bot = TestBot::new(|router| router.register(choose_role));
    let server = |more: &str| {
        let manage = Permissions::MANAGE_ROLES;
        let roles = [
            role(GUILD, 0, "@everyone", Permissions::VIEW_CHANNEL),
            role(TARGET, 1, "Member", Permissions::empty()),
            role(BOT_ROLE, 3, "Bot", manage),
            role(MOD, 2, "Mod", manage),
            role(SENIOR, 4, "Senior", Permissions::empty()),
        ];
        let roles = format!("\n  \"roles\": [{}{more}],", roles.join(","));
        FIXTURE
            .replace(
                r#""owner_id": "80351110224678912""#,
                &format!(r#""owner_id": "{OWNER}""#),
            )
            .replacen("\n  \"roles\": [],", &roles, 1)
    };
    let discord = bot.discord();
    discord.respond(Method::Get, SERVER, MockResponse::json(200, server("")));
    discord.respond_always(
        Method::Get,
        "/users/@me",
        MockResponse::json(
            200,
            format!(
                r#"{{"id":"{BOT}","username":"bot","discriminator":"0","global_name":null,"avatar":null,"public_flags":0,"flags":0,"mfa_enabled":true,"locale":"en-US"}}"#
            ),
        ),
    );
    discord.respond_always(
        Method::Get,
        "/guilds/{guild_id}/members/{user_id}",
        MockResponse::json(
            200,
            format!(
                r#"{{"user":{{"id":"{BOT}","username":"bot","discriminator":"0","global_name":null,"avatar":null}},"nick":null,"roles":["{BOT_ROLE}"],"joined_at":"2026-01-02T03:04:05.678+00:00","deaf":false,"mute":false,"flags":0,"pending":false}}"#
            ),
        ),
    );
    let choose = async |role: u64| {
        let outcome = bot
            .slash("choose")
            .guild(GUILD)
            .user(MODERATOR)
            .member_roles([MOD])
            .option("role", role.to_string())
            .send()
            .await;
        content(&outcome)
    };

    let above_bot = choose(SENIOR).await;
    assert!(
        above_bot.contains("not below my highest role"),
        "{above_bot}"
    );
    let own = choose(MOD).await;
    assert!(own.contains("not below your highest role"), "{own}");
    // Both came from one request each: the guild, and who the bot is.
    assert_eq!(discord.calls_to(Method::Get, SERVER).len(), 1);
    assert_eq!(discord.calls_to(Method::Get, "/users/@me").len(), 1);

    // A role made since then is not taken for a missing one.
    let new = format!(",{}", role(50, 5, "New", Permissions::empty()));
    discord.respond_always(Method::Get, SERVER, MockResponse::json(200, server(&new)));
    let new = choose(50).await;
    assert!(new.contains("not below my highest role"), "{new}");
    let gone = choose(51).await;
    assert!(gone.contains("no longer exists"), "{gone}");
}

/// Chooses a channel for messages (0), bans (1), or nothing (2)
#[rda::command(guild_only, name = "place")]
async fn choose_place(ctx: Ctx, channel: ChannelId, needs: i64) -> rda::Result {
    let needed = [
        Permissions::SEND_MESSAGES | Permissions::EMBED_LINKS,
        Permissions::BAN_MEMBERS,
        Permissions::empty(),
    ][usize::try_from(needs).unwrap()];
    rda::helpers::channels::check_channel_choice(&ctx, channel, needed).await?;
    ctx.reply("Chosen.").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_chosen_channel_is_checked_for_the_bot_and_the_member() {
    const CHANNEL: u64 = 41_771_983_423_143_937;
    const ELSEWHERE: &str = "/channels/{channel_id}";
    let bot = TestBot::new(|router| router.state(cache()).register(choose_place));
    let choose = async |channel: u64, needs: i64, roles: &[u64], locale: &str| {
        let used = bot.slash("place").guild(GUILD).user(MODERATOR);
        let used = used.member_roles(roles).locale(locale);
        let used = used.channel_option("channel", channel, ChannelType::GuildText);
        content(&used.option("needs", needs).send().await)
    };
    assert_eq!(choose(CHANNEL, 2, &[], "en-US").await, "Chosen.");
    assert_eq!(choose(CHANNEL, 1, &[MOD], "en-US").await, "Chosen.");
    assert_eq!(
        choose(CHANNEL, 0, &[MOD], "en-US").await,
        format!("❌ I am missing permissions in <#{CHANNEL}>: Send Messages, Embed Links.")
    );
    assert_eq!(
        choose(CHANNEL, 1, &[], "en-US").await,
        format!("❌ You are missing permissions in <#{CHANNEL}> yourself: Ban Members.")
    );
    assert_eq!(
        choose(CHANNEL, 1, &[], "de").await,
        format!("❌ In <#{CHANNEL}> fehlen dir selbst Berechtigungen: Ban Members.")
    );
    assert!(bot.discord().calls_to(Method::Get, ELSEWHERE).is_empty());

    // One the cache does not have: Discord says why.
    for (status, code, answer) in [
        (
            404,
            10003,
            "❌ This channel is not in this server.".to_owned(),
        ),
        (
            403,
            50001,
            "❌ I am missing permissions in <#5>: View Channel.".to_owned(),
        ),
    ] {
        let refusal = json!({"code": code, "message": "no"}).to_string();
        let refusal = MockResponse::json(status, refusal);
        bot.discord().respond(Method::Get, ELSEWHERE, refusal);
        assert_eq!(choose(5, 2, &[], "en-US").await, answer);
    }
}

#[tokio::test(start_paused = true)]
async fn a_chosen_thread_needs_the_permission_to_write_in_threads() {
    const THREAD: u64 = 41_771_983_423_143_939;
    let choose = async |everyone: Permissions| {
        let everyone = everyone | Permissions::VIEW_CHANNEL | Permissions::EMBED_LINKS;
        let cache = cache_where_everyone_has(everyone);
        let bot = TestBot::new(|router| router.state(cache).register(choose_place));
        let used = bot.slash("place").guild(GUILD).user(MODERATOR);
        let used = used.channel_option("channel", THREAD, ChannelType::PublicThread);
        content(&used.option("needs", 0).send().await)
    };
    let refused = choose(Permissions::SEND_MESSAGES).await;
    assert!(refused.contains("Send Messages In Threads"), "{refused}");
    let allowed = choose(Permissions::SEND_MESSAGES_IN_THREADS).await;
    assert_eq!(allowed, "Chosen.");
}

/// Bans a member after the ready-made check
#[rda::command(guild_only, name = "check")]
async fn check(ctx: Ctx, target: Member) -> rda::Result {
    check_target(&ctx, &target, ModerationAction::Ban).await?;
    ctx.reply("Allowed.").await?;
    Ok(())
}

/// `/check` used by the moderator, who has the role Mod, on `target`.
async fn checked(bot: &TestBot, target: u64, target_roles: &[&str]) -> String {
    let outcome = bot
        .slash("check")
        .guild(GUILD)
        .user(MODERATOR)
        .member_roles([MOD])
        .user_option("target", target)
        .resolved(
            "members",
            target,
            json!({"nick": null, "roles": target_roles, "joined_at": "2026-01-01T00:00:00Z",
                   "flags": 0, "pending": false, "permissions": "0"}),
        )
        .send()
        .await;
    content(&outcome)
}

#[tokio::test(start_paused = true)]
async fn the_ready_made_check_says_what_stands_in_the_way() {
    let bot = TestBot::new(|router| router.state(cache()).register(check));

    assert_eq!(checked(&bot, TARGET, &[]).await, "Allowed.");
    let above = checked(&bot, TARGET, &["40"]).await;
    assert!(
        above.ends_with(&format!(
            "The highest role of <@{TARGET}> is not below yours."
        )),
        "{above}"
    );
    let owner = checked(&bot, OWNER, &[]).await;
    assert!(
        owner.ends_with("Nobody can do that to the owner of the server."),
        "{owner}"
    );
    let itself = checked(&bot, BOT, &["20"]).await;
    assert!(itself.ends_with("I cannot do that to myself."), "{itself}");
    let yourself = checked(&bot, MODERATOR, &["30"]).await;
    assert!(
        yourself.ends_with("You cannot do that to yourself."),
        "{yourself}"
    );
}

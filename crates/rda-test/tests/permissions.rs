//! `bot_permissions` and `user_permissions`: checked from the interaction
//! payload before the command's checks and cooldown, and inherited by
//! subcommands.

#![cfg(feature = "gateway")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rda::interaction::builder::{CommandBuilder, GroupBuilder};
use rda::interaction::command::Command;
use rda::interaction::ctx::{Ctx, State};
use rda_model::permissions::Permissions;
use rda_test::bot::TestBot;

const GUILD: u64 = 500;

/// How many handlers (and checks) ran.
#[derive(Clone, Default)]
struct Runs(Arc<AtomicUsize>);

impl Runs {
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }

    fn add(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

async fn counted_check(ctx: Ctx) -> rda::Result {
    ctx.state::<Runs>()?.add();
    Ok(())
}

/// Bans a member
#[rda::command(
    guild_only,
    bot_permissions = BAN_MEMBERS,
    user_permissions = BAN_MEMBERS,
    check = counted_check
)]
async fn ban(ctx: Ctx, State(runs): State<Runs>) -> rda::Result {
    runs.add();
    ctx.reply("Banned").await?;
    Ok(())
}

/// Gives a member a role and pins the announcement
#[rda::command(bot_permissions = MANAGE_ROLES | PIN_MESSAGES)]
async fn promote(ctx: Ctx, State(runs): State<Runs>) -> rda::Result {
    runs.add();
    ctx.reply("Promoted").await?;
    Ok(())
}

/// Clears messages
#[rda::command(user_permissions = MANAGE_MESSAGES)]
async fn purge(ctx: Ctx, State(runs): State<Runs>) -> rda::Result {
    runs.add();
    ctx.reply("Purged").await?;
    Ok(())
}

/// Moderation tools
#[rda::group(subcommands(moderation_warn, moderation_kick), bot_permissions = MODERATE_MEMBERS)]
struct moderation;

/// Warns a member
#[rda::command(name = "warn")]
async fn moderation_warn(ctx: Ctx, State(runs): State<Runs>) -> rda::Result {
    runs.add();
    ctx.reply("Warned").await?;
    Ok(())
}

/// Kicks a member
#[rda::command(name = "kick", bot_permissions = KICK_MEMBERS)]
async fn moderation_kick(ctx: Ctx, State(runs): State<Runs>) -> rda::Result {
    runs.add();
    ctx.reply("Kicked").await?;
    Ok(())
}

fn bot() -> (TestBot, Runs) {
    let runs = Runs::default();
    let state = runs.clone();
    let bot = TestBot::new(move |router| {
        router
            .state(state)
            .register(ban)
            .register(promote)
            .register(purge)
            .register(moderation)
    });
    (bot, runs)
}

#[tokio::test(start_paused = true)]
async fn owners_pass_the_user_requirement_only_when_the_bot_lets_them() {
    use rda::interaction::command::Owners;

    const OWNER: u64 = 77;

    for skip in [false, true] {
        let runs = Runs::default();
        let state = runs.clone();
        let bot = TestBot::new(move |router| {
            let owners = Owners::new([rda_model::id::UserId::new(OWNER).unwrap()]);
            router
                .state(state)
                .state(owners.with_skip_permissions(skip))
                .register(ban)
                .register(purge)
        });
        let content = async |command: &str, user: u64, app: Permissions| {
            let out = bot
                .slash(command)
                .guild(GUILD)
                .user(user)
                .member_permissions(Permissions::SEND_MESSAGES)
                .app_permissions(app)
                .send()
                .await;
            out.reply().unwrap().content().unwrap().to_owned()
        };
        let owner = content("purge", OWNER, Permissions::empty()).await;
        if skip {
            assert_eq!(owner, "Purged");
        } else {
            assert!(owner.contains("You need the Manage Messages"), "{owner}");
        }
        let other = content("purge", 78, Permissions::empty()).await;
        assert!(other.contains("You need the Manage Messages"), "{other}");
        // What the bot needs, it needs for its owner too.
        let refused = content("ban", OWNER, Permissions::SEND_MESSAGES).await;
        let who = if skip { "❌ I need" } else { "❌ You need" };
        assert!(refused.starts_with(who), "{refused}");
        assert_eq!(runs.count(), usize::from(skip));
    }
}

#[tokio::test(start_paused = true)]
async fn a_missing_bot_permission_is_refused_with_its_name() {
    let (bot, runs) = bot();
    let out = bot
        .slash("promote")
        .guild(GUILD)
        .app_permissions(Permissions::SEND_MESSAGES | Permissions::MANAGE_ROLES)
        .send()
        .await;
    let reply = out.reply().unwrap();
    assert_eq!(
        reply.content(),
        Some("❌ I need the Pin Messages permission here to do that.")
    );
    assert!(reply.ephemeral());
    assert_eq!(runs.count(), 0, "the handler must not run");

    let out = bot
        .slash("promote")
        .guild(GUILD)
        .app_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ I need the Manage Roles, Pin Messages permissions here to do that.")
    );

    let out = bot
        .slash("promote")
        .guild(GUILD)
        .app_permissions(Permissions::MANAGE_ROLES | Permissions::PIN_MESSAGES)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Promoted"));
    assert_eq!(runs.count(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_missing_user_permission_is_refused_before_the_checks() {
    let (bot, runs) = bot();
    let out = bot
        .slash("ban")
        .guild(GUILD)
        .member_permissions(Permissions::SEND_MESSAGES)
        .app_permissions(Permissions::BAN_MEMBERS)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ You need the Ban Members permission to use this command.")
    );
    assert_eq!(runs.count(), 0, "neither the check nor the handler runs");

    // The user is checked first: both missing names the user's.
    let out = bot
        .slash("ban")
        .guild(GUILD)
        .member_permissions(Permissions::empty())
        .app_permissions(Permissions::empty())
        .send()
        .await;
    assert!(
        out.reply().unwrap().content().unwrap().contains("You need"),
        "{:?}",
        out.reply()
    );

    // A member without readable permissions has none.
    let out = bot
        .slash("ban")
        .guild(GUILD)
        .app_permissions(Permissions::BAN_MEMBERS)
        .send()
        .await;
    assert!(out.reply().unwrap().content().unwrap().contains("You need"));

    let out = bot
        .slash("ban")
        .guild(GUILD)
        .member_permissions(Permissions::BAN_MEMBERS)
        .app_permissions(Permissions::BAN_MEMBERS)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Banned"));
    assert_eq!(runs.count(), 2, "the check and the handler ran once each");
}

#[tokio::test(start_paused = true)]
async fn administrator_satisfies_every_requirement() {
    let (bot, runs) = bot();
    let out = bot
        .slash("ban")
        .guild(GUILD)
        .member_permissions(Permissions::ADMINISTRATOR)
        .app_permissions(Permissions::ADMINISTRATOR)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Banned"));
    assert_eq!(runs.count(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_user_check_is_skipped_in_dms() {
    let (bot, runs) = bot();
    // No guild: the payload has `user`, not `member`.
    let out = bot.slash("purge").send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Purged"));
    assert_eq!(runs.count(), 1);

    let out = bot
        .slash("purge")
        .guild(GUILD)
        .member_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ You need the Manage Messages permission to use this command.")
    );
    assert_eq!(runs.count(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_bot_check_is_skipped_without_app_permissions() {
    let (bot, runs) = bot();
    let out = bot.slash("promote").guild(GUILD).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Promoted"));
    assert_eq!(runs.count(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_group_requirement_is_inherited_by_its_subcommands() {
    let (bot, runs) = bot();
    let out = bot
        .subcommand("moderation", &["warn"])
        .guild(GUILD)
        .app_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ I need the Timeout Members permission here to do that.")
    );
    let out = bot
        .subcommand("moderation", &["kick"])
        .guild(GUILD)
        .app_permissions(Permissions::MODERATE_MEMBERS)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ I need the Kick Members permission here to do that.")
    );
    assert_eq!(runs.count(), 0);

    let out = bot
        .subcommand("moderation", &["kick"])
        .guild(GUILD)
        .app_permissions(Permissions::MODERATE_MEMBERS | Permissions::KICK_MEMBERS)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Kicked"));
    assert_eq!(runs.count(), 1);
}

#[test]
fn requirements_are_metadata_not_part_of_the_definition() {
    let required = ban.permissions();
    assert_eq!(required.user, Permissions::BAN_MEMBERS);
    assert_eq!(required.bot, Permissions::BAN_MEMBERS);
    let json = ban.spec().normalized().to_json();
    assert!(!json.contains("permissions"), "{json}");
    assert_eq!(
        moderation.all_bot_permissions(),
        Permissions::MODERATE_MEMBERS | Permissions::KICK_MEMBERS
    );
}

#[tokio::test(start_paused = true)]
async fn builder_commands_and_groups_check_permissions_too() {
    let runs = Runs::default();
    let state = runs.clone();
    let pin = CommandBuilder::slash("pin", "Pins a message")
        .bot_permissions(Permissions::PIN_MESSAGES)
        .user_permissions(Permissions::MANAGE_MESSAGES)
        .handler(async |ctx: Ctx, State(runs): State<Runs>| {
            runs.add();
            ctx.reply("Pinned").await?;
            Ok(())
        });
    let show = CommandBuilder::slash("show", "Shows a tag").handler(async |ctx: Ctx| {
        ctx.reply("Shown").await?;
        Ok(())
    });
    let tag = GroupBuilder::new("tag", "Manages tags")
        .bot_permissions(Permissions::EMBED_LINKS)
        .subcommand(show)
        .build();
    assert_eq!(tag.all_bot_permissions(), Permissions::EMBED_LINKS);
    let bot = TestBot::new(move |router| router.state(state).register(pin).register(tag));

    let out = bot
        .slash("pin")
        .guild(GUILD)
        .member_permissions(Permissions::MANAGE_MESSAGES)
        .app_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ I need the Pin Messages permission here to do that.")
    );
    assert_eq!(runs.count(), 0);

    let out = bot
        .subcommand("tag", &["show"])
        .guild(GUILD)
        .app_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ I need the Embed Links permission here to do that.")
    );
    let out = bot
        .subcommand("tag", &["show"])
        .guild(GUILD)
        .app_permissions(Permissions::EMBED_LINKS)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Shown"));
}

#[test]
fn from_commands_is_the_union_of_bot_permissions() {
    use rda::ext::PermissionsExt;

    let commands = (ban, promote, purge, moderation);
    let expected = Permissions::BAN_MEMBERS
        | Permissions::MANAGE_ROLES
        | Permissions::PIN_MESSAGES
        | Permissions::MODERATE_MEMBERS
        | Permissions::KICK_MEMBERS;
    assert_eq!(Permissions::from_commands(&commands), expected);
    // `user_permissions` (MANAGE_MESSAGES on purge) is not the bot's.
    assert!(!Permissions::from_commands(&commands).contains(Permissions::MANAGE_MESSAGES));
    assert_eq!(Permissions::from_commands(&purge), Permissions::empty());
    // Nested tuples work too.
    assert_eq!(
        Permissions::from_commands(&((ban, promote), (purge, moderation))),
        expected
    );

    let clock = Arc::new(rda_rt::test::TestClock::new(
        rda_base::time::Wall::from_unix_millis(0),
    ));
    let router = rda::interaction::router::Router::new(clock)
        .register(ban)
        .register(promote)
        .register(purge)
        .register(moderation);
    assert_eq!(router.bot_permissions(), expected);
}

#[test]
fn the_command_manifest_lists_the_commands_and_bot_permissions() {
    let client = rda::client::Client::builder(rda_model::secret::Token::new("abc.def").unwrap())
        .commands((ban, promote, purge, moderation))
        .build()
        .unwrap();
    let manifest: serde_json::Value = serde_json::from_str(&client.command_manifest()).unwrap();
    assert_eq!(manifest["format"], 1);
    let expected = Permissions::BAN_MEMBERS
        | Permissions::MANAGE_ROLES
        | Permissions::PIN_MESSAGES
        | Permissions::MODERATE_MEMBERS
        | Permissions::KICK_MEMBERS;
    assert_eq!(manifest["bot_permissions"], expected.bits().to_string());
    let names: Vec<_> = manifest["commands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|command| command["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["ban", "moderation", "promote", "purge"]);
}

/// Restarts the bot
#[rda::command(owners_only)]
async fn restart(ctx: Ctx) -> rda::Result {
    ctx.reply("Restarting").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn owners_only_commands_refuse_everyone_else() {
    use rda::interaction::command::Owners;
    use rda_model::id::UserId;

    let owner = UserId::new(42).unwrap();
    let bot = TestBot::new(|router| router.state(Owners::new([owner])).register(restart));
    let out = bot.slash("restart").user(42).send().await;
    assert_eq!(out.reply().unwrap().content(), Some("Restarting"));
    let out = bot.slash("restart").user(7).guild(GUILD).send().await;
    assert_eq!(
        out.reply().unwrap().content(),
        Some("❌ Only the bot's owners can use this.")
    );
    let german = bot.slash("restart").user(7).locale("de").send().await;
    assert!(
        german
            .reply()
            .unwrap()
            .content()
            .unwrap()
            .contains("Besitzer")
    );

    // Without a known owner list nobody may use it.
    let unknown = TestBot::new(|router| router.register(restart));
    let out = unknown.slash("restart").user(42).send().await;
    assert!(out.reply().unwrap().content().unwrap().starts_with("❌"));

    let built = CommandBuilder::slash("restart", "Restarts the bot")
        .owners_only()
        .handler(async |ctx: Ctx| {
            ctx.reply("ok").await?;
            Ok(())
        });
    assert!(built.permissions().owners_only);
    assert!(restart.permissions().owners_only);
}

const PRO: rda_model::id::SkuId = rda_model::id::SkuId::new(1_200_000_000_000_000_000).unwrap();

/// Exports the server's stats
#[rda::command(requires_sku = PRO)]
async fn export(ctx: Ctx) -> rda::Result {
    ctx.reply("Exported").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn requires_sku_answers_with_a_premium_button() {
    let bot = TestBot::new(|router| router.register(export));
    let out = bot
        .slash("export")
        .entitlement(1_200_000_000_000_000_000)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Exported"));

    let out = bot.slash("export").entitlement(5).send().await;
    let reply = out.reply().unwrap();
    assert_eq!(reply.content(), Some("❌ This is a premium feature."));
    let body = reply.message().unwrap().to_string();
    assert!(body.contains(r#""style":6"#), "{body}");
    assert!(body.contains(r#""sku_id":"1200000000000000000""#), "{body}");

    let german = bot.slash("export").locale("de").send().await;
    assert!(
        german
            .reply()
            .unwrap()
            .content()
            .unwrap()
            .contains("Premium-Funktion")
    );
    assert_eq!(export.permissions().skus().collect::<Vec<_>>(), [PRO]);
}

const ADDON: rda_model::id::SkuId = rda_model::id::SkuId::new(1_200_000_000_000_000_001).unwrap();

/// Premium tools
#[rda::group(subcommands(pro_export), requires_sku = PRO)]
struct pro;

/// Exports everything
#[rda::command(name = "export", requires_sku = ADDON)]
async fn pro_export(ctx: Ctx) -> rda::Result {
    ctx.reply("Exported everything").await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_subcommand_needs_its_groups_sku_and_its_own() {
    let bot = TestBot::new(|router| router.register(pro));
    // Owning only the subcommand's SKU is not enough: the group's is
    // required too, and the premium button offers it.
    let out = bot
        .subcommand("pro", &["export"])
        .entitlement(1_200_000_000_000_000_001)
        .send()
        .await;
    let body = out.reply().unwrap().message().unwrap().to_string();
    assert!(body.contains(r#""sku_id":"1200000000000000000""#), "{body}");

    // Owning only the group's SKU offers the subcommand's.
    let out = bot
        .subcommand("pro", &["export"])
        .entitlement(1_200_000_000_000_000_000)
        .send()
        .await;
    let body = out.reply().unwrap().message().unwrap().to_string();
    assert!(body.contains(r#""sku_id":"1200000000000000001""#), "{body}");

    let out = bot
        .subcommand("pro", &["export"])
        .entitlement(1_200_000_000_000_000_000)
        .entitlement(1_200_000_000_000_000_001)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Exported everything"));
}

#[test]
fn sku_requirements_accumulate_without_repeats() {
    use rda::interaction::command::RequiredPermissions;

    let group = RequiredPermissions::new().requires_sku(PRO);
    let sub = RequiredPermissions::new()
        .requires_sku(ADDON)
        .requires_sku(PRO);
    let united = group.union(sub);
    assert_eq!(united.skus().collect::<Vec<_>>(), [PRO, ADDON]);
    assert!(!united.is_empty());
}

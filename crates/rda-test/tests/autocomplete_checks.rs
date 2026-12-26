//! The built-in checks on autocomplete: permissions, `owners_only` and
//! `check` functions run before a completer, a refused request gets an
//! empty list (never a message), cooldowns are not applied, and
//! `checks = false` opts an option out.

#![cfg(feature = "gateway")]

use rda_model::interaction::InteractionCallbackType;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rda::interaction::autocomplete::AutocompleteCtx;
use rda::interaction::builder::{CommandBuilder, GroupBuilder};
use rda::interaction::command::Owners;
use rda::interaction::ctx::Ctx;
use rda::model::command::{CommandOption, OptionKind};
use rda_model::id::UserId;
use rda_model::permissions::Permissions;
use rda_test::bot::{TestBot, TestOutcome};

const GUILD: u64 = 500;
const OWNER: u64 = 42;
const STRANGER: u64 = 7;

thread_local! {
    /// How often the completers ran on this test's thread (each test
    /// runs on its own single-threaded runtime).
    static COMPLETIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

async fn server_names(_: AutocompleteCtx, typed: String) -> Vec<String> {
    COMPLETIONS.set(COMPLETIONS.get() + 1);
    vec![format!("{typed}-main"), format!("{typed}-backup")]
}

/// Restores a backup
#[rda::command(owners_only, cooldown = per_user(mins(1)))]
async fn restore(
    ctx: Ctx,
    #[option(desc = "Backup", autocomplete = server_names)] backup: String,
    #[option(desc = "Region", autocomplete = server_names, checks = false)] region: Option<String>,
) -> rda::Result {
    let _ = region;
    ctx.reply(format!("Restored {backup}")).await?;
    Ok(())
}

fn names(out: &TestOutcome) -> Vec<String> {
    out.suggestions()
        .into_iter()
        .map(|(name, _)| name)
        .collect()
}

/// An empty list of suggestions and nothing else: no error message.
fn assert_withheld(out: &TestOutcome) {
    assert_eq!(out.responses().len(), 1, "exactly one answer");
    assert_eq!(
        out.responses()[0].callback_type(),
        Some(InteractionCallbackType::ApplicationCommandAutocompleteResult)
    );
    assert!(out.suggestions().is_empty(), "{:?}", out.suggestions());
}

fn owners_bot() -> TestBot {
    let owner = UserId::new(OWNER).unwrap();
    TestBot::new(|router| router.state(Owners::new([owner])).register(restore))
}

#[tokio::test(start_paused = true)]
async fn an_owner_only_command_suggests_nothing_to_others() {
    let bot = owners_bot();
    let before = COMPLETIONS.get();
    let out = bot
        .autocomplete("restore")
        .focused("backup", "db")
        .user(STRANGER)
        .send()
        .await;
    assert_withheld(&out);
    assert_eq!(COMPLETIONS.get(), before, "the completer does not run");

    let out = bot
        .autocomplete("restore")
        .focused("backup", "db")
        .user(OWNER)
        .send()
        .await;
    assert_eq!(names(&out), ["db-main", "db-backup"]);
}

#[tokio::test(start_paused = true)]
async fn checks_false_opts_one_option_out() {
    let bot = owners_bot();
    let out = bot
        .autocomplete("restore")
        .focused("region", "eu")
        .user(STRANGER)
        .send()
        .await;
    assert_eq!(names(&out), ["eu-main", "eu-backup"]);
}

#[tokio::test(start_paused = true)]
async fn autocomplete_does_not_use_up_the_cooldown() {
    let bot = owners_bot();
    for _ in 0..3 {
        let out = bot
            .autocomplete("restore")
            .focused("backup", "db")
            .user(OWNER)
            .send()
            .await;
        assert_eq!(names(&out).len(), 2);
    }
    let out = bot
        .slash("restore")
        .option("backup", "db-main")
        .user(OWNER)
        .send()
        .await;
    assert_eq!(out.reply().unwrap().content(), Some("Restored db-main"));
}

async fn server_only(ctx: Ctx) -> rda::Result {
    ctx.guild_id().map(|_| ())
}

async fn role_names(_: AutocompleteCtx, typed: String) -> Vec<String> {
    vec![format!("{typed}-mods")]
}

/// Gives a role
#[rda::command(name = "give", user_permissions = MANAGE_ROLES)]
async fn roles_give(
    ctx: Ctx,
    #[option(desc = "Role", autocomplete = role_names)] role: String,
) -> rda::Result {
    ctx.reply(format!("Gave {role}")).await?;
    Ok(())
}

/// Manages roles
#[rda::group(subcommands(roles_give), check = server_only)]
pub struct roles;

#[tokio::test(start_paused = true)]
async fn group_checks_and_subcommand_permissions_apply() {
    let bot = TestBot::new(|router| router.register(roles));
    // The group's check: not in a server.
    let out = bot
        .autocomplete_subcommand("roles", &["give"])
        .focused("role", "top")
        .send()
        .await;
    assert_withheld(&out);
    // The subcommand's permission: the member lacks MANAGE_ROLES.
    let out = bot
        .autocomplete_subcommand("roles", &["give"])
        .focused("role", "top")
        .guild(GUILD)
        .member_permissions(Permissions::SEND_MESSAGES)
        .send()
        .await;
    assert_withheld(&out);
    let out = bot
        .autocomplete_subcommand("roles", &["give"])
        .focused("role", "top")
        .guild(GUILD)
        .member_permissions(Permissions::MANAGE_ROLES)
        .send()
        .await;
    assert_eq!(names(&out), ["top-mods"]);
}

#[derive(rda::Args)]
struct Target {
    /// Server name
    #[option(autocomplete = server_names, checks = false)]
    server: String,
}

/// Pings a server
#[rda::command(owners_only)]
async fn ping_server(ctx: Ctx, target: Target) -> rda::Result {
    ctx.reply(format!("Pinged {}", target.server)).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn args_fields_can_opt_out_too() {
    let bot = TestBot::new(|router| router.register(ping_server));
    let out = bot
        .autocomplete("ping_server")
        .focused("server", "eu")
        .user(STRANGER)
        .send()
        .await;
    assert_eq!(names(&out), ["eu-main", "eu-backup"]);
}

#[tokio::test(start_paused = true)]
async fn built_commands_check_unless_unchecked() {
    let option = |name: &str| {
        CommandOption::new(OptionKind::String, name, "A value")
            .required()
            .autocomplete()
    };
    let lookup = CommandBuilder::slash("lookup", "Looks something up")
        .option(option("secret"))
        .option(option("public"))
        .check(server_only)
        .autocomplete("secret", async |_: AutocompleteCtx, _: String| {
            vec!["classified"]
        })
        .autocomplete_unchecked("public", async |_: AutocompleteCtx, _: String| vec!["open"])
        .handler(async |ctx: Ctx| {
            ctx.reply("ok").await?;
            Ok(())
        });
    let admin = GroupBuilder::new("admin", "Admin tools")
        .owners_only()
        .subcommand(lookup.clone())
        .build();
    let bot = TestBot::new(|router| router.register(lookup).register(admin));

    let out = bot
        .autocomplete("lookup")
        .focused("secret", "")
        .send()
        .await;
    assert_withheld(&out);
    let out = bot
        .autocomplete("lookup")
        .focused("secret", "")
        .guild(GUILD)
        .send()
        .await;
    assert_eq!(names(&out), ["classified"]);
    let out = bot
        .autocomplete("lookup")
        .focused("public", "")
        .send()
        .await;
    assert_eq!(names(&out), ["open"]);

    // The group is owner-only and no owner list is known: nobody passes.
    let out = bot
        .autocomplete_subcommand("admin", &["lookup"])
        .focused("secret", "")
        .guild(GUILD)
        .send()
        .await;
    assert_withheld(&out);
    let out = bot
        .autocomplete_subcommand("admin", &["lookup"])
        .focused("public", "")
        .send()
        .await;
    assert_eq!(names(&out), ["open"], "the opt-out reaches through groups");
}

/// A check that breaks (not a user error) also yields an empty list.
async fn broken(_: Ctx) -> rda::Result {
    Err(rda::Error::internal("the database is down"))
}

/// Shows a profile
#[rda::command(check = broken)]
async fn profile(
    ctx: Ctx,
    #[option(desc = "Name", autocomplete = server_names)] name: String,
) -> rda::Result {
    ctx.reply(name).await?;
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_failing_check_gives_no_error_message() {
    let runs = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&runs);
    let bot = TestBot::new(move |router| {
        router
            .register(profile)
            .on_error(move |_: rda::interaction::router::ErrorCtx| {
                seen.fetch_add(1, Ordering::SeqCst);
                async { Ok(()) }
            })
    });
    let out = bot
        .autocomplete("profile")
        .focused("name", "x")
        .send()
        .await;
    assert_withheld(&out);
    assert_eq!(
        runs.load(Ordering::SeqCst),
        0,
        "a refusal is not a handler error"
    );
}

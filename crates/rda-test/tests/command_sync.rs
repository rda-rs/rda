//! The command sync engine of `rda_http::commands`.

use std::sync::Arc;

use rda_base::time::Wall;
use rda_http::client::Http;
use rda_http::commands::{CommandSync, SyncError};
use rda_http::error::HttpError;
use rda_http::route::Method;
use rda_model::application::ApplicationIntegrationType;
use rda_model::command::{CommandKind, CommandOption, CommandSpec, OptionKind};
use rda_model::id::{ApplicationId, GuildId};
use rda_model::interaction::InteractionContextType;
use rda_model::secret::Token;
use rda_model::user::Locale;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};
use rda_test::mock::{MockDiscord, MockResponse};

const GUILD: &str = "/applications/{application_id}/guilds/{guild_id}/commands";
const GLOBAL: &str = "/applications/{application_id}/commands";

fn client(discord: &MockDiscord) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(discord.transport())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    http
}

fn ping() -> CommandSpec {
    CommandSpec::slash("ping", "Check the bot")
}

fn ban() -> CommandSpec {
    CommandSpec::slash("ban", "Ban a member")
        .option(CommandOption::new(OptionKind::User, "member", "Who").required())
}

const REMOTE: &str = r#"[
    {"id": "11", "application_id": "1", "version": "1", "type": 1, "name": "ping",
     "description": "Check the bot", "nsfw": false, "integration_types": [0]},
    {"id": "12", "application_id": "1", "version": "1", "type": 4, "name": "launch",
     "description": "Start", "handler": 2}
]"#;

#[tokio::test(start_paused = true)]
async fn matching_commands_send_nothing_and_changes_send_one_overwrite() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, GUILD, MockResponse::json(200, REMOTE));
    let http = client(&discord);
    let application = ApplicationId::new(1).unwrap();
    let sync = CommandSync::guild(GuildId::new(5).unwrap());

    let report = http
        .sync_commands(application, &sync, &[ping()])
        .await
        .unwrap();
    assert!(!report.changed);
    assert_eq!(report.commands.len(), 2);
    assert!(discord.calls_to(Method::Put, GUILD).is_empty());
    let get = &discord.calls_to(Method::Get, GUILD)[0];
    assert!(
        get.path_and_query.ends_with("?with_localizations=true"),
        "{}",
        get.path_and_query
    );

    discord.respond(
        Method::Put,
        GUILD,
        MockResponse::json(
            200,
            r#"[{"id": "11", "type": 1, "name": "ping", "description": "Check the bot"},
                {"id": "13", "type": 1, "name": "ban", "description": "Ban a member"},
                {"id": "12", "type": 4, "name": "launch", "description": "Start", "handler": 2}]"#,
        ),
    );
    let report = http
        .sync_commands(application, &sync, &[ping(), ban()])
        .await
        .unwrap();
    assert!(report.changed);
    assert_eq!(report.created, ["ban"]);
    assert!(report.updated.is_empty() && report.deleted.is_empty());
    assert_eq!(report.commands.len(), 3);
    let body: serde_json::Value =
        serde_json::from_slice(&discord.calls_to(Method::Put, GUILD)[0].body).unwrap();
    let body = body.as_array().unwrap();
    assert_eq!(
        body.len(),
        3,
        "both local commands and the carried entry point"
    );
    assert_eq!(body[0]["id"], "11", "the kept command keeps its ID");
    assert!(body[1].get("id").is_none());
    assert_eq!(body[2]["type"], 4);
}

#[tokio::test(start_paused = true)]
async fn translations_equal_to_the_default_do_not_count_as_a_change() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, GUILD, MockResponse::json(200, REMOTE));
    let http = client(&discord);
    let sync = CommandSync::guild(GuildId::new(5).unwrap());
    // Discord drops a translation that equals the default, so it never
    // comes back in the registered command.
    let translated = ping()
        .name_localization(Locale::EnGb, "ping")
        .description_localization(Locale::De, "Check the bot");
    let report = http
        .sync_commands(ApplicationId::new(1).unwrap(), &sync, &[translated])
        .await
        .unwrap();
    assert!(!report.changed && report.updated.is_empty(), "{report:?}");
    assert!(discord.calls_to(Method::Put, GUILD).is_empty());
}

#[tokio::test(start_paused = true)]
async fn defaults_discord_fills_in_do_not_count_as_a_change() {
    let discord = MockDiscord::new();
    // Discord returns guild commands with default contexts, and fills in
    // the application's installation types for a command without them.
    discord.respond_always(
        Method::Get,
        GUILD,
        MockResponse::json(
            200,
            r#"[{"id": "11", "type": 1, "name": "ping", "description": "Check the bot",
                 "contexts": [0, 1, 2], "integration_types": [0]}]"#,
        ),
    );
    discord.respond_always(
        Method::Get,
        GLOBAL,
        MockResponse::json(
            200,
            r#"[{"id": "11", "type": 1, "name": "ping", "description": "Check the bot",
                 "contexts": [2, 0], "integration_types": [1, 0]}]"#,
        ),
    );
    discord.respond(
        Method::Put,
        GUILD,
        MockResponse::json(
            200,
            r#"[{"id": "11", "type": 1, "name": "ping", "description": "Check the bot v2"}]"#,
        ),
    );
    let http = client(&discord);
    let application = ApplicationId::new(1).unwrap();
    let guild = CommandSync::guild(GuildId::new(5).unwrap());
    let in_guild = ping().contexts([InteractionContextType::Guild]);
    let report = http
        .sync_commands(application, &guild, std::slice::from_ref(&in_guild))
        .await
        .unwrap();
    assert!(!report.changed, "{report:?}");

    let global = CommandSync::global();
    let anywhere_but_the_bot_dm = ping().contexts([
        InteractionContextType::Guild,
        InteractionContextType::PrivateChannel,
    ]);
    let report = http
        .sync_commands(application, &global, &[anywhere_but_the_bot_dm])
        .await
        .unwrap();
    assert!(!report.changed, "{report:?}");
    assert!(discord.calls_to(Method::Put, GLOBAL).is_empty());

    // A real change to a guild command sends it without the global-only
    // fields.
    let changed = CommandSpec::slash("ping", "Check the bot v2")
        .contexts([InteractionContextType::Guild])
        .integration_types([ApplicationIntegrationType::GuildInstall]);
    let report = http
        .sync_commands(application, &guild, &[changed])
        .await
        .unwrap();
    assert_eq!(report.updated, ["ping"]);
    let body: serde_json::Value =
        serde_json::from_slice(&discord.calls_to(Method::Put, GUILD)[0].body).unwrap();
    assert!(body[0].get("contexts").is_none(), "{body}");
    assert!(body[0].get("integration_types").is_none(), "{body}");
}

#[tokio::test(start_paused = true)]
async fn guards_refuse_wiping_commands() {
    let discord = MockDiscord::new();
    let many: Vec<String> = (0..6)
        .map(|i| {
            format!(
                r#"{{"id": "{}", "type": 1, "name": "c{i}", "description": "x"}}"#,
                20 + i
            )
        })
        .collect();
    discord.respond_always(
        Method::Get,
        GUILD,
        MockResponse::json(200, format!("[{}]", many.join(","))),
    );
    let http = client(&discord);
    let application = ApplicationId::new(1).unwrap();
    let sync = CommandSync::guild(GuildId::new(5).unwrap());

    let empty = http
        .sync_commands(application, &sync, &[])
        .await
        .unwrap_err();
    assert!(
        matches!(empty, SyncError::EmptyLocal { registered: 6, .. }),
        "{empty:?}"
    );
    let mass = http
        .sync_commands(application, &sync, &[ping()])
        .await
        .unwrap_err();
    assert!(
        matches!(
            mass,
            SyncError::MassDelete {
                registered: 6,
                removing: 6,
                ..
            }
        ),
        "{mass:?}"
    );
    assert!(discord.calls_to(Method::Put, GUILD).is_empty());

    let duplicate = http
        .sync_commands(application, &sync, &[ping(), ping()])
        .await
        .unwrap_err();
    assert!(matches!(duplicate, SyncError::Duplicate { .. }));
    let invalid = http
        .sync_commands(application, &sync, &[CommandSpec::slash("Ping", "x")])
        .await
        .unwrap_err();
    assert!(matches!(invalid, SyncError::Invalid(_)));

    discord.respond(Method::Put, GUILD, MockResponse::json(200, "[]"));
    let allowed = sync.allow_mass_delete();
    let report = http
        .sync_commands(application, &allowed, &[ping()])
        .await
        .unwrap();
    assert_eq!(report.deleted.len(), 6);
}

#[tokio::test(start_paused = true)]
async fn a_forced_sync_always_overwrites_and_skips_the_guards() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, GUILD, MockResponse::json(200, REMOTE));
    discord.respond_always(Method::Put, GUILD, MockResponse::json(200, REMOTE));
    let http = client(&discord);
    let application = ApplicationId::new(1).unwrap();
    let forced = CommandSync::guild(GuildId::new(5).unwrap()).force();

    // Nothing differs, yet the overwrite goes out.
    let report = http
        .sync_commands(application, &forced, &[ping()])
        .await
        .unwrap();
    assert!(report.changed);
    assert!(report.created.is_empty() && report.deleted.is_empty());
    assert_eq!(discord.calls_to(Method::Put, GUILD).len(), 1);

    // An empty list is not refused; the entry point is still carried over.
    let report = http.sync_commands(application, &forced, &[]).await.unwrap();
    assert_eq!(report.deleted, ["ping"]);
    let puts = discord.calls_to(Method::Put, GUILD);
    let body: serde_json::Value = serde_json::from_slice(&puts[1].body).unwrap();
    let body = body.as_array().unwrap();
    assert_eq!(body.len(), 1);
    assert_eq!(body[0]["type"], 4);
}

#[tokio::test(start_paused = true)]
async fn clearing_commands_overwrites_them_with_nothing() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Put, GUILD, MockResponse::json(200, "[]"));
    let http = client(&discord);
    http.clear_commands(ApplicationId::new(1).unwrap(), GuildId::new(5))
        .await
        .unwrap();
    let calls = discord.calls_to(Method::Put, GUILD);
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0]
            .path_and_query
            .ends_with("/applications/1/guilds/5/commands")
    );
    assert_eq!(&calls[0].body[..], b"[]");
}

#[tokio::test(start_paused = true)]
async fn a_dry_run_reports_changes_and_guards_without_writing() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, GUILD, MockResponse::json(200, REMOTE));
    let http = client(&discord);
    let application = ApplicationId::new(1).unwrap();
    let dry_run = CommandSync::guild(GuildId::new(5).unwrap()).dry_run();

    let report = http
        .sync_commands(application, &dry_run, &[ban()])
        .await
        .unwrap();
    assert!(!report.changed);
    assert_eq!(report.created, ["ban"]);
    assert_eq!(report.deleted, ["ping"]);
    // The commands registered now, entry point included.
    assert_eq!(report.commands.len(), 2);

    // A guard refuses a dry run the same way.
    let error = http
        .sync_commands(application, &dry_run, &[])
        .await
        .unwrap_err();
    assert!(matches!(error, SyncError::EmptyLocal { registered: 1, .. }));
    assert!(discord.calls_to(Method::Put, GUILD).is_empty());
}

#[tokio::test(start_paused = true)]
async fn normalized_commands_sync_like_specs() {
    use rda_model::command::NormalizedCommand;

    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, GUILD, MockResponse::json(200, REMOTE));
    let http = client(&discord);
    let application = ApplicationId::new(1).unwrap();
    let sync = CommandSync::guild(GuildId::new(5).unwrap());

    // The JSON of a commands.lock file or a command manifest.
    let ping = NormalizedCommand::from_value(serde_json::json!({
        "type": 1, "name": "ping", "description": "Check the bot"
    }));
    let report = http
        .sync_normalized_commands(application, &sync, std::slice::from_ref(&ping))
        .await
        .unwrap();
    assert!(!report.changed);

    let error = http
        .sync_normalized_commands(application, &sync, &[ping.clone(), ping])
        .await
        .unwrap_err();
    assert!(matches!(error, SyncError::Duplicate { name, .. } if name == "ping"));
    assert!(discord.calls_to(Method::Put, GUILD).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_servers_commands_change_one_at_a_time() {
    const ONE: &str = "/applications/{application_id}/guilds/{guild_id}/commands/{command_id}";
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, GUILD, MockResponse::json(200, REMOTE));
    discord.respond_always(Method::Put, GUILD, MockResponse::json(200, "[]"));
    let created = r#"{"id": "13", "application_id": "1", "version": "1", "type": 1,
        "name": "ban", "description": "Ban a member"}"#;
    discord.respond_always(Method::Post, GUILD, MockResponse::json(201, created));
    discord.respond_always(Method::Delete, ONE, MockResponse::no_content());
    let http = client(&discord);
    let commands = http.guild_commands(ApplicationId::new(1).unwrap(), GuildId::new(5).unwrap());

    let names: Vec<String> = commands
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|command| command.name)
        .collect();
    assert_eq!(names, ["ping", "launch"]);

    let made = commands.set(&ban()).await.unwrap();
    assert_eq!((made.id.get(), made.name.as_str()), (13, "ban"));
    let sent = discord.calls_to(Method::Post, GUILD)[0].json();
    assert_eq!(sent["options"][0]["name"], "member");
    let bad = commands.set(&CommandSpec::slash("Not Good", "No")).await;
    assert!(matches!(bad, Err(SyncError::Invalid(_))));

    assert!(commands.remove(CommandKind::Slash, "ping").await.unwrap());
    assert!(
        !commands.remove(CommandKind::Slash, "launch").await.unwrap(),
        "not a slash command"
    );
    let gone = discord.calls_to(Method::Delete, ONE);
    assert_eq!(gone.len(), 1);
    assert!(gone[0].path_and_query.ends_with("/11"));

    // A command of a menu can be removed as well, even one that shares its
    // name with a slash command.
    let both = r#"[{"id": "21", "application_id": "1", "version": "1", "type": 1,
        "name": "report", "description": "Reports"},
        {"id": "22", "application_id": "1", "version": "1", "type": 2,
        "name": "report", "description": ""}]"#;
    discord.respond(Method::Get, GUILD, MockResponse::json(200, both));
    assert!(commands.remove(CommandKind::User, "report").await.unwrap());
    let gone = discord.calls_to(Method::Delete, ONE);
    assert!(gone[1].path_and_query.ends_with("/22"));

    // An empty list is meant here, without a guard.
    commands.replace(&[]).await.unwrap();
    assert_eq!(discord.calls_to(Method::Put, GUILD).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_global_clear_keeps_the_entry_point_command() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, GLOBAL, MockResponse::json(200, REMOTE));
    discord.respond_always(Method::Put, GLOBAL, MockResponse::json(200, "[]"));
    let http = client(&discord);
    http.clear_commands(ApplicationId::new(1).unwrap(), None)
        .await
        .unwrap();
    let body = discord.calls_to(Method::Put, GLOBAL)[0].json();
    let kept = body.as_array().unwrap();
    assert_eq!(kept.len(), 1, "{body}");
    assert_eq!(
        (&kept[0]["id"], &kept[0]["type"]),
        (&"12".into(), &4.into())
    );
}

#[tokio::test(start_paused = true)]
async fn an_unreadable_list_is_an_unreadable_answer_and_nothing_is_removed() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, GLOBAL, MockResponse::json(200, "{}"));
    let http = client(&discord);
    let error = http
        .clear_commands(ApplicationId::new(1).unwrap(), None)
        .await
        .unwrap_err();
    assert!(matches!(error, HttpError::Json { .. }), "{error}");
    assert_eq!(error.route(), "GET /applications/{application_id}/commands");
    assert_eq!(&error.body().unwrap()[..], b"{}");
    assert!(error.to_string().contains("nothing was removed"), "{error}");
    assert!(discord.calls_to(Method::Put, GLOBAL).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_reserved_name_is_refused_for_its_type_only() {
    let discord = MockDiscord::new();
    let created = r#"{"id": "13", "application_id": "1", "version": "1", "type": 3,
        "name": "ban", "description": ""}"#;
    discord.respond_always(Method::Post, GUILD, MockResponse::json(201, created));
    let http = client(&discord);
    let own = [ban()];
    let commands = http
        .guild_commands(ApplicationId::new(1).unwrap(), GuildId::new(5).unwrap())
        .refusing(&own);
    let refused = commands.set(&ban()).await;
    assert!(matches!(refused, Err(SyncError::Reserved { ref name, .. }) if name == "ban"));
    let refused = commands.replace(&[ban()]).await;
    assert!(matches!(refused, Err(SyncError::Reserved { .. })));
    commands.set(&CommandSpec::message("ban")).await.unwrap();
    assert!(discord.calls_to(Method::Put, GUILD).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_refused_sync_names_the_command() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, GUILD, MockResponse::json(200, "[]"));
    let refusal = r#"{"code": 50035, "message": "Invalid Form Body", "errors": {"1": {
        "options": {"0": {"description": {"_errors": [
            {"code": "BASE_TYPE_BAD_LENGTH", "message": "Must be between 1 and 100 in length."}
        ]}}}
    }}}"#;
    discord.respond_always(Method::Put, GUILD, MockResponse::json(400, refusal));
    let http = client(&discord);
    let error = http
        .sync_commands(
            ApplicationId::new(1).unwrap(),
            &CommandSync::guild(GuildId::new(5).unwrap()),
            &[ping(), ban()],
        )
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.ends_with(
            "[1].options[0].description[BASE_TYPE_BAD_LENGTH]: \
             Must be between 1 and 100 in length. (command `ban`)"
        ),
        "{error}"
    );
}

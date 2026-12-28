use rda_http::route::Method;
use rda_test::mock::{MockDiscord, MockResponse};

use super::*;

const GUILD: &str = "/applications/{application_id}/guilds/{guild_id}/commands";
const GLOBAL: &str = "/applications/{application_id}/commands";

const REMOTE: &str = r#"[
    {"id": "11", "application_id": "1", "version": "1", "type": 1, "name": "ping",
     "description": "Check the bot", "nsfw": false, "integration_types": [0]},
    {"id": "12", "application_id": "1", "version": "1", "type": 1, "name": "old",
     "description": "Gone soon"}
]"#;

const MANIFEST: &str = r#"{"format": 1, "bot_permissions": "0", "commands": [
    {"type": 1, "name": "ping", "description": "Checks that the bot is online"},
    {"type": 1, "name": "roll", "description": "Roll a die"},
    {"type": 4, "name": "launch", "description": "Start", "handler": 2}
]}"#;

fn options(args: &[&str]) -> Options {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    parse(&args).unwrap().unwrap()
}

/// Runs `compare_and_sync` with the commands of [`MANIFEST`] against
/// `discord`; returns the exit code, stdout and stderr.
fn run_against(discord: &MockDiscord, args: &[&str], place: Place) -> (u8, String, String) {
    let local = manifest::parse(MANIFEST).unwrap().at(place, None);
    sync_against(discord, args, place, &local)
}

/// [`run_against`] with the commands `local`.
fn sync_against(
    discord: &MockDiscord,
    args: &[&str],
    place: Place,
    local: &[NormalizedCommand],
) -> (u8, String, String) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let options = options(args);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = runtime.block_on(async {
        let (http, _limiter) = Http::builder(Token::new("abc.def").unwrap())
            .transport(discord.transport())
            .build(
                &TokioRuntime::new(TaskTracker::new()),
                Arc::new(RealClock::new()),
            )
            .unwrap();
        let mut streams = Streams {
            out: &mut out,
            err: &mut err,
        };
        let application = ApplicationId::new(1).unwrap();
        compare_and_sync(&http, application, place, local, &options, &mut streams).await
    });
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn diff_shows_the_changes_and_writes_nothing() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, GUILD, MockResponse::json(200, REMOTE));
    let guild = Place::Guild(GuildId::new(5).unwrap());
    let (code, out, err) = run_against(&discord, &["diff"], guild);
    assert_eq!(code, EXIT_DRIFT, "{err}");
    assert_eq!(
        out,
        "Commands in guild 5:\n  - /old  (removed)\n  ~ /ping  (description)\n  \
         + /roll  (new)\n3 changes to sync.\n\
         Dry run: nothing was changed. Run the same command with `--apply` to apply.\n"
    );
    assert!(discord.calls_to(Method::Put, GUILD).is_empty());
    // `sync` without --apply is the same dry run.
    let (code, _, _) = run_against(&discord, &["sync"], guild);
    assert_eq!(code, EXIT_DRIFT);
    assert!(discord.calls_to(Method::Put, GUILD).is_empty());
}

#[test]
fn apply_sends_one_overwrite_without_the_entry_point_in_a_guild() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, GUILD, MockResponse::json(200, REMOTE));
    discord.respond(
        Method::Put,
        GUILD,
        MockResponse::json(
            200,
            r#"[{"id": "11", "type": 1, "name": "ping", "description": "Checks that the bot is online"},
                {"id": "13", "type": 1, "name": "roll", "description": "Roll a die"}]"#,
        ),
    );
    let guild = Place::Guild(GuildId::new(5).unwrap());
    let (code, out, err) = run_against(&discord, &["sync", "--apply"], guild);
    assert_eq!(code, EXIT_OK, "{err}");
    assert!(
        out.ends_with("Synced: 1 created, 1 updated, 1 removed.\n"),
        "{out}"
    );
    let puts = discord.calls_to(Method::Put, GUILD);
    assert_eq!(puts.len(), 1);
    let body: serde_json::Value = serde_json::from_slice(&puts[0].body).unwrap();
    let names: Vec<_> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|command| command["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["ping", "roll"]);
}

#[test]
fn up_to_date_commands_pass_and_the_global_target_keeps_entry_points() {
    let discord = MockDiscord::new();
    discord.respond_always(
        Method::Get,
        GLOBAL,
        MockResponse::json(
            200,
            r#"[{"id": "11", "type": 1, "name": "ping", "description": "Checks that the bot is online"},
                {"id": "13", "type": 1, "name": "roll", "description": "Roll a die"},
                {"id": "14", "type": 4, "name": "launch", "description": "Start", "handler": 2}]"#,
        ),
    );
    let (code, out, err) = run_against(&discord, &["diff"], Place::Global);
    assert_eq!(code, EXIT_OK, "{err}");
    assert_eq!(out, "The commands registered globally are up to date.\n");
}

#[test]
fn refused_syncs_explain_the_flag() {
    let discord = MockDiscord::new();
    let many: Vec<String> = (0..10)
        .map(|n| {
            format!(
                r#"{{"id": "{}", "type": 1, "name": "c{n}", "description": "x"}}"#,
                n + 20
            )
        })
        .collect();
    discord.respond_always(
        Method::Get,
        GUILD,
        MockResponse::json(200, format!("[{}]", many.join(","))),
    );
    let guild = Place::Guild(GuildId::new(5).unwrap());
    let (code, _, err) = run_against(&discord, &["sync", "--apply"], guild);
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("refusing to remove 10 of 10"), "{err}");
    assert!(err.contains("--allow-delete"), "{err}");
    assert!(discord.calls_to(Method::Put, GUILD).is_empty());
}

#[test]
fn a_bot_without_commands_removes_none() {
    let discord = MockDiscord::new();
    discord.respond_always(Method::Get, GUILD, MockResponse::json(200, REMOTE));
    let guild = Place::Guild(GuildId::new(5).unwrap());
    let args = ["sync", "--apply", "--allow-delete"];
    let (code, _, err) = sync_against(&discord, &args, guild, &[]);
    assert_eq!(code, EXIT_FAILED);
    assert!(err.contains("every registered command (2)"), "{err}");
    assert!(err.contains("Check that its code adds them"), "{err}");
    assert!(discord.calls_to(Method::Put, GUILD).is_empty());
}

#[test]
fn options_and_mistakes() {
    let parsed = options(&["sync", "--apply", "--guild", "5", "--allow-delete"]);
    assert_eq!(parsed.mode, Mode::Apply);
    assert_eq!(parsed.place, Some(Place::Guild(GuildId::new(5).unwrap())));
    assert!(parsed.allow_delete && !parsed.allow_dirty);
    assert_eq!(options(&["diff", "--global"]).place, Some(Place::Global));
    assert_eq!(options(&["diff"]).place, None);
    assert_eq!(options(&["sync"]).mode, Mode::Diff);

    let error = |args: &[&str]| {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        parse(&args).err().unwrap()
    };
    assert!(error(&[]).contains("missing the commands command"));
    assert!(error(&["push"]).contains("unknown commands command `push`"));
    assert!(error(&["diff", "--apply"]).contains("use `sync --apply`"));
    assert!(error(&["diff", "--global", "--guild", "5"]).contains("not both"));
    assert!(error(&["diff", "--guild", "test"]).contains("not a Discord ID"));
}

#[test]
fn porcelain_output() {
    assert!(!is_dirty(""));
    assert!(!is_dirty("\n"));
    assert!(is_dirty(" M src/main.rs\n"));
}

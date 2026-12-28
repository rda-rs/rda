use super::*;

fn file<'a>(files: &'a [(&str, String)], path: &str) -> &'a str {
    files
        .iter()
        .find(|(name, _)| *name == path)
        .map(|(_, content)| content.as_str())
        .unwrap_or_else(|| panic!("no {path}"))
}

#[test]
fn names_follow_cargo_rules() {
    for name in ["my-bot", "bot_2", "Helper", "rda-bot"] {
        assert!(check_name(name).is_ok(), "{name}");
    }
    for name in ["", "my bot", "bot!", "2bot", "Über"] {
        assert!(check_name(name).is_err(), "{name}");
    }
    for name in ["rda", "rda-rt", "rda_store", "tokio", "fn", "test", "self"] {
        let error = check_name(name).unwrap_err();
        assert!(error.contains("reserved"), "{name}: {error}");
    }
}

#[test]
fn the_standard_template_has_every_file() {
    let files = render(Template::Standard, "my-bot", &Source::Registry).unwrap();
    let paths: Vec<_> = files.iter().map(|(path, _)| *path).collect();
    assert_eq!(
        paths,
        [
            "Cargo.toml",
            ".env.example",
            ".gitignore",
            ".github/workflows/ci.yml",
            "README.md",
            "src/main.rs",
            "src/commands.rs",
        ]
    );
    for (path, content) in &files {
        assert!(!content.contains("{{"), "{path} has a placeholder left");
        assert!(content.ends_with('\n'), "{path}");
    }

    let manifest = file(&files, "Cargo.toml");
    assert!(
        manifest.starts_with("[package]\nname = \"my-bot\"\n"),
        "{manifest}"
    );
    let requirement = match env!("CARGO_PKG_VERSION").split('.').collect::<Vec<_>>()[..] {
        ["0", minor, ..] => format!("0.{minor}"),
        [major, ..] => major.to_owned(),
        _ => unreachable!(),
    };
    assert!(
        manifest.contains(&format!(
            "[dependencies]\n\
             rda = {{ version = \"{requirement}\", features = [\"persist\", \"local-store\", \"telemetry\"] }}\n\n\
             [lints.rust]"
        )),
        "{manifest}"
    );
    assert!(file(&files, ".gitignore").contains("\n.env\n"));
    assert!(file(&files, ".env.example").contains("\nDISCORD_TOKEN=\n"));
    assert!(file(&files, ".env.example").contains("my_bot=debug"));
    assert!(file(&files, "README.md").starts_with("# my-bot\n"));
    let main = file(&files, "src/main.rs");
    assert!(
        main.contains(".persist_sessions(Persistence::new())"),
        "{main}"
    );
    assert!(main.contains(".commands(commands::ping)"), "{main}");
    assert!(main.contains("Client::from_env()?"), "{main}");
    assert!(file(&files, "src/commands.rs").contains("pub async fn ping(ctx: Ctx)"));
}

#[test]
fn the_minimal_template_is_one_file() {
    let files = render(Template::Minimal, "pinger", &Source::Registry).unwrap();
    let sources: Vec<_> = files
        .iter()
        .map(|(path, _)| *path)
        .filter(|path| path.starts_with("src/"))
        .collect();
    assert_eq!(sources, ["src/main.rs"]);
    let manifest = file(&files, "Cargo.toml");
    assert!(manifest.contains("\nrda = { version = \"0."), "{manifest}");
    assert!(!manifest.contains("rda-store"), "{manifest}");
    assert!(!manifest.contains("tokio"), "{manifest}");
    let main = file(&files, "src/main.rs");
    assert!(main.contains(".commands(ping)"), "{main}");
    assert!(main.contains("#[rda::main]"), "{main}");
}

#[test]
fn the_moderation_template_has_its_commands() {
    let files = render(Template::Moderation, "mod-bot", &Source::Registry).unwrap();
    let paths: Vec<_> = files.iter().map(|(path, _)| *path).collect();
    assert_eq!(
        paths,
        [
            "Cargo.toml",
            ".env.example",
            ".gitignore",
            ".github/workflows/ci.yml",
            "README.md",
            "src/main.rs",
            "src/moderation.rs",
        ]
    );
    for (path, content) in &files {
        assert!(!content.contains("{{"), "{path} has a placeholder left");
        assert!(content.ends_with('\n'), "{path}");
    }
    let manifest = file(&files, "Cargo.toml");
    assert!(manifest.contains("\nrda = { version = \"0."), "{manifest}");
    assert!(!manifest.contains("rda-store"), "{manifest}");
    let main = file(&files, "src/main.rs");
    assert!(main.contains("Client::from_env()?"), "{main}");
    assert!(main.contains("#[rda::main]"), "{main}");
    assert!(
        main.contains(".commands((moderation::ban, moderation::kick, moderation::timeout))"),
        "{main}"
    );
    let commands = file(&files, "src/moderation.rs");
    for permission in ["BAN_MEMBERS", "KICK_MEMBERS", "MODERATE_MEMBERS"] {
        assert!(
            commands.contains(&format!("default_permissions = {permission}")),
            "{permission}"
        );
    }
    assert!(commands.contains("ctx.confirm("), "{commands}");
    let readme = file(&files, "README.md");
    assert!(readme.contains("Then try `/timeout`"), "{readme}");
    // The other templates keep their own last line.
    let files = render(Template::Minimal, "pinger", &Source::Registry).unwrap();
    assert!(file(&files, "README.md").ends_with("Then type `/ping` in your server.\n"));
}

#[test]
fn a_local_checkout_becomes_path_dependencies() {
    let root = std::path::absolute("checkout").unwrap();
    let files = render(Template::Standard, "bot", &Source::Path(root.clone())).unwrap();
    let manifest = file(&files, "Cargo.toml");
    let rda = root.join("crates").join("rda");
    assert!(
        manifest.contains(&format!(
            "rda = {{ path = '{}', features = [\"persist\", \"local-store\", \"telemetry\"] }}\n",
            rda.display()
        )),
        "{manifest}"
    );
    let files = render(Template::HttpWorker, "bot", &Source::Path(root.clone())).unwrap();
    let manifest = file(&files, "Cargo.toml");
    assert!(
        manifest.contains(&format!(
            "rda = {{ path = '{}', default-features = false, features = [\"worker-09\"] }}\n",
            rda.display()
        )),
        "{manifest}"
    );

    let quoted = Source::Path(PathBuf::from("it's here"));
    let error = render(Template::Minimal, "bot", &quoted).unwrap_err();
    assert!(error.contains("without quotes"), "{error}");
}

#[test]
fn the_worker_template_builds_for_workers_without_secrets_in_files() {
    let files = render(Template::HttpWorker, "edge-bot", &Source::Registry).unwrap();
    let paths: Vec<_> = files.iter().map(|(path, _)| *path).collect();
    assert_eq!(
        paths,
        [
            "Cargo.toml",
            "wrangler.toml",
            ".dev.vars.example",
            ".gitignore",
            ".github/workflows/ci.yml",
            "README.md",
            "src/lib.rs",
            "src/bin/commands.rs",
        ]
    );
    for (path, content) in &files {
        assert!(!content.contains("{{"), "{path} has a placeholder left");
        assert!(content.ends_with('\n'), "{path}");
    }
    let manifest = file(&files, "Cargo.toml");
    assert!(
        manifest.contains("\ncrate-type = [\"cdylib\", \"rlib\"]\n"),
        "{manifest}"
    );
    let commands = file(&files, "src/bin/commands.rs");
    assert!(commands.contains("(edge_bot::commands())"));
    assert!(commands.contains("export_commands_with"));
    assert!(
        manifest.contains("default-features = false, features = [\"worker-09\"] }\n"),
        "{manifest}"
    );
    assert!(manifest.contains("\nworker = \"0.9\"\n"), "{manifest}");
    assert!(!manifest.contains("tokio"), "{manifest}");
    let wrangler = file(&files, "wrangler.toml");
    assert!(wrangler.starts_with("# "), "{wrangler}");
    assert!(wrangler.contains("\nname = \"edge-bot\"\n"), "{wrangler}");
    assert!(wrangler.contains("wrangler secret put DISCORD_TOKEN"));
    assert!(
        !wrangler.contains("DISCORD_TOKEN ="),
        "no token in the file"
    );
    assert!(file(&files, ".gitignore").contains("\n.dev.vars\n"));
    assert!(file(&files, "src/lib.rs").contains("rda::workers::handle("));
    assert!(file(&files, ".github/workflows/ci.yml").contains("wasm32-unknown-unknown"));

    let root = std::path::absolute("checkout").unwrap();
    let files = render(Template::HttpWorker, "bot", &Source::Path(root.clone())).unwrap();
    let rda = root.join("crates").join("rda");
    assert!(
        file(&files, "Cargo.toml").contains(&format!(
            "rda = {{ path = '{}', default-features = false, features = [\"worker-09\"] }}\n",
            rda.display()
        )),
        "{}",
        file(&files, "Cargo.toml")
    );
}

#[test]
fn the_production_template_deploys_sharded_on_redis() {
    let files = render(Template::Production, "big-bot", &Source::Registry).unwrap();
    let paths: Vec<_> = files.iter().map(|(path, _)| *path).collect();
    assert_eq!(
        paths,
        [
            "Cargo.toml",
            ".env.example",
            ".gitignore",
            ".dockerignore",
            ".github/workflows/ci.yml",
            "README.md",
            "Dockerfile",
            "k8s/statefulset.yaml",
            "src/main.rs",
            "src/commands.rs",
        ]
    );
    for (path, content) in &files {
        assert!(!content.contains("{{"), "{path} has a placeholder left");
        assert!(content.ends_with('\n'), "{path}");
    }
    let manifest = file(&files, "Cargo.toml");
    assert!(
        manifest.contains("features = [\"persist\", \"redis\", \"telemetry\"] }\n"),
        "{manifest}"
    );
    let main = file(&files, "src/main.rs");
    for needle in [
        "rda::telemetry::init()?",
        "Store::redis(&redis_url()?).await?",
        "ShardRange::from_ordinal(",
        "CommandSyncPolicy::leader(store.lease(\"command-sync\"))",
        ".health_server(health)",
        ".persist_sessions(Persistence::new())",
    ] {
        assert!(main.contains(needle), "{needle}: {main}");
    }
    // The variables the binary reads are the ones the manifest sets.
    let statefulset = file(&files, "k8s/statefulset.yaml");
    for variable in [
        "RDA_TOKEN_FILE",
        "BOT_REDIS_URL_FILE",
        "BOT_POD_ORDINAL",
        "BOT_SHARDS_PER_POD",
        "BOT_SHARD_TOTAL",
        "BOT_HEALTH_LISTEN",
    ] {
        assert!(
            statefulset.contains(&format!("- name: {variable}\n")),
            "{variable}"
        );
        assert!(
            variable.starts_with("RDA_") || main.contains(&format!("\"{variable}\"")),
            "{variable}"
        );
    }
    assert!(statefulset.contains("\n  name: big-bot\n"), "{statefulset}");
    assert!(
        !statefulset.contains("DISCORD_TOKEN"),
        "no token in the file"
    );
    let dockerfile = file(&files, "Dockerfile");
    assert!(dockerfile.contains("--bin big-bot"), "{dockerfile}");
    assert!(dockerfile.contains("distroless"), "{dockerfile}");
    assert!(file(&files, ".dockerignore").contains(".env\n"));
    assert!(file(&files, ".env.example").contains("\nBOT_REDIS_URL="));
}

#[test]
fn the_plugin_template_is_a_tested_library() {
    let files = render(Template::Plugin, "greeter-plugin", &Source::Registry).unwrap();
    let paths: Vec<_> = files.iter().map(|(path, _)| *path).collect();
    assert_eq!(
        paths,
        [
            "Cargo.toml",
            ".gitignore",
            ".github/workflows/ci.yml",
            "README.md",
            "src/lib.rs",
            "tests/plugin.rs",
        ]
    );
    for (path, content) in &files {
        assert!(!content.contains("{{"), "{path} has a placeholder left");
        assert!(content.ends_with('\n'), "{path}");
    }
    let manifest = file(&files, "Cargo.toml");
    assert!(
        manifest.contains("[dependencies]\nrda = \"0."),
        "{manifest}"
    );
    assert!(
        manifest.contains("[dev-dependencies]\nrda-test = \"0."),
        "{manifest}"
    );
    assert!(!manifest.contains("[[bin]]"), "{manifest}");
    let library = file(&files, "src/lib.rs");
    assert!(library.contains("impl Plugin for Greetings"), "{library}");
    assert!(
        library.contains("use greeter_plugin::Greetings;"),
        "{library}"
    );
    let tests = file(&files, "tests/plugin.rs");
    assert!(
        tests.contains("use greeter_plugin::{Greetings, greet};"),
        "{tests}"
    );
    assert!(tests.contains("TestBot::new("), "{tests}");
    assert!(tests.contains("#[rda::test]"), "{tests}");

    let root = std::path::absolute("checkout").unwrap();
    let files = render(Template::Plugin, "bot", &Source::Path(root.clone())).unwrap();
    let test_kit = root.join("crates").join("rda-test");
    assert!(
        file(&files, "Cargo.toml").contains(&format!(
            "rda-test = {{ path = '{}' }}\n",
            test_kit.display()
        )),
        "{}",
        file(&files, "Cargo.toml")
    );
    let error = check_name("rda-test").unwrap_err();
    assert!(error.contains("reserved"), "{error}");
}

#[test]
fn the_community_template_has_one_file_per_feature() {
    let files = render(Template::Community, "club-bot", &Source::Registry).unwrap();
    // Escaped braces around a word in the source look like a placeholder.
    for (path, content) in files.iter().filter(|(path, _)| path.ends_with(".rs")) {
        assert!(
            !content.contains("club-bot"),
            "{path} has the name filled in"
        );
    }
    let main = file(&files, "src/main.rs");
    for feature in ["giveaways", "server_log", "starboard", "tickets", "welcome"] {
        assert!(
            main.contains(&format!("\nmod {feature};\n"))
                || main.starts_with(&format!("mod {feature};\n"))
        );
        assert!(main.contains(&format!(".plugin_fn({feature}::plugin)\n")));
        let module = file(&files, &format!("src/{feature}.rs"));
        assert!(module.contains("pub fn plugin(app: &mut App<'_>)"));
    }
    for (path, content) in &files {
        // `{{` is also an escaped brace in Rust.
        let left = path.ends_with(".rs") || !content.contains("{{");
        assert!(
            left && !content.contains("name}}"),
            "{path} has a placeholder left"
        );
        assert!(content.ends_with('\n'), "{path}");
    }
    let manifest = file(&files, "Cargo.toml");
    assert!(manifest.contains("\nserde = {"), "{manifest}");
    assert!(manifest.contains("\"local-store\""), "{manifest}");
    let readme = file(&files, "README.md");
    assert!(readme.contains("Server Members and Message Content"));
    // It says who sees which command.
    assert!(readme.contains("`/server-log` only as administrators"));
    assert!(file(&files, "src/server_log.rs").contains("default_permissions = ADMINISTRATOR"));
    // Discord sends audit log entries only to bots with this permission.
    assert!(file(&files, "src/server_log.rs").contains("bot_permissions = VIEW_AUDIT_LOG"));
}

/// The permissions the invite command in a template's README asks for on
/// top of those the commands declare.
fn invited_with(template: Template) -> rda_model::permissions::Permissions {
    let files = render(template, "my-bot", &Source::Registry).unwrap();
    let readme = file(&files, "README.md");
    let (_, rest) = readme
        .split_once("`rda invite --from-commands")
        .expect("the README says how to invite the bot");
    let (options, _) = rest.split_once('`').expect("the command ends");
    let Some(names) = options.trim().strip_prefix("--permissions ") else {
        assert_eq!(options, "");
        return rda_model::permissions::Permissions::empty();
    };
    names
        .trim_matches('"')
        .split(',')
        .map(|name| crate::perms::lookup(name).unwrap())
        .fold(rda_model::permissions::Permissions::empty(), |all, one| {
            all | one
        })
}

#[test]
fn the_invite_link_asks_for_what_event_handlers_need() {
    use rda_model::permissions::Permissions;

    // The greeting and the role of new members, the server log, the
    // starboard (which reads the message) and the winners of a giveaway.
    assert!(invited_with(Template::Community).contains(
        Permissions::VIEW_CHANNEL
            | Permissions::SEND_MESSAGES
            | Permissions::EMBED_LINKS
            | Permissions::READ_MESSAGE_HISTORY
            | Permissions::MANAGE_ROLES
    ));
    assert!(
        invited_with(Template::Music)
            .contains(Permissions::VIEW_CHANNEL | Permissions::CONNECT | Permissions::SPEAK)
    );
    for template in [Template::Minimal, Template::Standard, Template::Moderation] {
        assert_eq!(invited_with(template), Permissions::empty());
    }
}

#[test]
fn every_native_bot_shows_its_log() {
    for template in [
        Template::Minimal,
        Template::Standard,
        Template::Moderation,
        Template::Community,
        Template::Music,
        Template::Production,
    ] {
        let files = render(template, "bot", &Source::Registry).unwrap();
        let main = file(&files, "src/main.rs");
        assert!(main.contains("    rda::telemetry::init()?;\n"), "{main}");
        let manifest = file(&files, "Cargo.toml");
        assert!(manifest.contains("\"telemetry\""), "{manifest}");
    }
}

#[test]
fn the_music_template_plays_from_a_folder() {
    let files = render(Template::Music, "jukebox", &Source::Registry).unwrap();
    assert_eq!(file(&files, "music/.gitkeep"), "");
    let manifest = file(&files, "Cargo.toml");
    assert!(
        manifest.contains("features = [\"voice\", \"telemetry\"]"),
        "{manifest}"
    );
    let player = file(&files, "src/player.rs");
    assert!(player.contains("const FOLDER: &str = \"music\";"));
    assert!(file(&files, "src/main.rs").contains(".plugin_fn(player::plugin)"));
    assert!(file(&files, "README.md").contains("CMake"));
}

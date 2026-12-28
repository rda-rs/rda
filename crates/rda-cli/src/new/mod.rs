//! `rda new`: creates a bot project from a built-in template.
//!
//! The templates are embedded in the binary, so the command works offline
//! and always matches the RDA version of the tool. A project is only ever
//! created in a new or empty folder, and every file is created with
//! `create_new`: nothing that exists is overwritten.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::args::Args;
use crate::{EXIT_FAILED, EXIT_OK, Streams, usage_error};

/// The help text of `rda new`.
pub(crate) const USAGE: &str = "\
Usage: rda new <NAME> [OPTIONS]

Creates a bot project named NAME in the folder NAME (or --path), with
sample commands, .env.example, .gitignore and a CI workflow. The folder
must not exist or be empty; nothing is overwritten.

Templates:
  standard     Commands in their own module, a store on disk and session
               persistence, so restarts (rda dev) resume (default)
  minimal      One file with one command
  moderation   /ban, /kick and /timeout with a confirmation, permission
               defaults, a role hierarchy check and audit log reasons
  community    A server log, welcome messages, a starboard, giveaways and
               tickets, one file each to keep, change or delete
  music        Plays files, uploads and radio stations in voice channels,
               with a queue; needs CMake to build
  http-worker  A Cloudflare Worker that receives interactions over HTTP,
               with wrangler.toml; the token is a Worker secret
  production   A sharded bot for Kubernetes: Redis store, a shard range
               per pod, saved sessions, JSON logs, health and metrics,
               a Dockerfile and a StatefulSet
  plugin       A plugin as a library crate, with tests on rda-test's
               TestBot

Options:
  --template <NAME>   standard, minimal, moderation, community, music,
                      http-worker, production or plugin
                      [default: standard]
  --path <DIR>        Create the project in DIR instead of ./NAME
  --rda-path <DIR>    Depend on a local RDA checkout (its root folder)
                      instead of the crates.io release
  -h, --help          Show this help

Exit codes: 0 when the project was created, 1 when the folder cannot be
written, 2 for a wrong command line.";

/// A built-in project template.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Template {
    /// One `main.rs` with the `ping` command.
    Minimal,
    /// Commands in a module, a store on disk and session persistence.
    Standard,
    /// Moderation commands in a module.
    Moderation,
    /// The features many servers ask for, one module each.
    Community,
    /// Music commands on the built-in voice client.
    Music,
    /// A Cloudflare Worker in HTTP mode, with `wrangler.toml`.
    HttpWorker,
    /// A sharded bot on Redis with a Dockerfile and a StatefulSet.
    Production,
    /// A plugin library crate with `TestBot` tests.
    Plugin,
}

/// The files every template has: (path in the project, template text).
const COMMON: &[(&str, &str)] = &[
    (
        "Cargo.toml",
        include_str!("../../templates/Cargo.toml.tmpl"),
    ),
    (
        ".env.example",
        include_str!("../../templates/env.example.tmpl"),
    ),
    (".gitignore", include_str!("../../templates/gitignore.tmpl")),
    (
        ".github/workflows/ci.yml",
        include_str!("../../templates/ci.yml.tmpl"),
    ),
    ("README.md", include_str!("../../templates/README.md.tmpl")),
];

/// The files only the minimal template has.
const MINIMAL: &[(&str, &str)] = &[(
    "src/main.rs",
    include_str!("../../templates/minimal/main.rs.tmpl"),
)];

/// The files only the standard template has.
const STANDARD: &[(&str, &str)] = &[
    (
        "src/main.rs",
        include_str!("../../templates/standard/main.rs.tmpl"),
    ),
    (
        "src/commands.rs",
        include_str!("../../templates/standard/commands.rs.tmpl"),
    ),
];

/// The files only the moderation template has.
const MODERATION: &[(&str, &str)] = &[
    (
        "src/main.rs",
        include_str!("../../templates/moderation/main.rs.tmpl"),
    ),
    (
        "src/moderation.rs",
        include_str!("../../templates/moderation/moderation.rs.tmpl"),
    ),
];

/// The files only the community template has.
const COMMUNITY: &[(&str, &str)] = &[
    (
        "src/main.rs",
        include_str!("../../templates/community/main.rs.tmpl"),
    ),
    (
        "src/giveaways.rs",
        include_str!("../../templates/community/giveaways.rs.tmpl"),
    ),
    (
        "src/server_log.rs",
        include_str!("../../templates/community/server_log.rs.tmpl"),
    ),
    (
        "src/starboard.rs",
        include_str!("../../templates/community/starboard.rs.tmpl"),
    ),
    (
        "src/tickets.rs",
        include_str!("../../templates/community/tickets.rs.tmpl"),
    ),
    (
        "src/welcome.rs",
        include_str!("../../templates/community/welcome.rs.tmpl"),
    ),
];

/// The files only the music template has. The empty file keeps the folder for
/// the songs in Git.
const MUSIC: &[(&str, &str)] = &[
    (
        "src/main.rs",
        include_str!("../../templates/music/main.rs.tmpl"),
    ),
    (
        "src/player.rs",
        include_str!("../../templates/music/player.rs.tmpl"),
    ),
    ("music/.gitkeep", ""),
];

/// Every file of the production template: the shared manifest, ignore
/// list, CI workflow and commands, and its own setup and deployment files.
const PRODUCTION: &[(&str, &str)] = &[
    (
        "Cargo.toml",
        include_str!("../../templates/Cargo.toml.tmpl"),
    ),
    (
        ".env.example",
        include_str!("../../templates/production/env.example.tmpl"),
    ),
    (".gitignore", include_str!("../../templates/gitignore.tmpl")),
    (
        ".dockerignore",
        include_str!("../../templates/production/dockerignore.tmpl"),
    ),
    (
        ".github/workflows/ci.yml",
        include_str!("../../templates/ci.yml.tmpl"),
    ),
    (
        "README.md",
        include_str!("../../templates/production/README.md.tmpl"),
    ),
    (
        "Dockerfile",
        include_str!("../../templates/production/Dockerfile.tmpl"),
    ),
    (
        "k8s/statefulset.yaml",
        include_str!("../../templates/production/statefulset.yaml.tmpl"),
    ),
    (
        "src/main.rs",
        include_str!("../../templates/production/main.rs.tmpl"),
    ),
    (
        "src/commands.rs",
        include_str!("../../templates/standard/commands.rs.tmpl"),
    ),
];

/// Every file of the plugin template: a library crate, so it has its own
/// manifest (with `rda-test` for the tests) and no `.env`.
const PLUGIN: &[(&str, &str)] = &[
    (
        "Cargo.toml",
        include_str!("../../templates/plugin/Cargo.toml.tmpl"),
    ),
    (
        ".gitignore",
        include_str!("../../templates/plugin/gitignore.tmpl"),
    ),
    (
        ".github/workflows/ci.yml",
        include_str!("../../templates/ci.yml.tmpl"),
    ),
    (
        "README.md",
        include_str!("../../templates/plugin/README.md.tmpl"),
    ),
    (
        "src/lib.rs",
        include_str!("../../templates/plugin/lib.rs.tmpl"),
    ),
    (
        "tests/plugin.rs",
        include_str!("../../templates/plugin/tests.rs.tmpl"),
    ),
];

/// The command in the README of a gateway template that prints the invite
/// link: with the permissions of the commands, and with those that event
/// handlers, jobs and the voice client need, which no command declares.
fn invite(template: Template) -> &'static str {
    match template {
        Template::Community => {
            "rda invite --from-commands --permissions \
             \"View Channel, Send Messages, Embed Links, Attach Files, \
             Read Message History, Manage Roles\""
        }
        Template::Music => {
            "rda invite --from-commands --permissions \"View Channel, Connect, Speak\""
        }
        Template::Minimal
        | Template::Standard
        | Template::Moderation
        | Template::HttpWorker
        | Template::Production
        | Template::Plugin => "rda invite --from-commands",
    }
}

/// How the README of a gateway template ends: what to try first.
fn try_it(template: Template) -> &'static str {
    match template {
        Template::Moderation => {
            "Then try `/timeout` on a test member. The bot can only act on members whose \
             highest role is below its own: in Server Settings › Roles, drag the bot's role \
             above the roles of the members it should moderate. The commands are shown to \
             members with the Ban Members, Kick Members or Timeout Members permission; \
             server admins can change that in Server Settings › Integrations."
        }
        Template::Community => {
            "Turn on the Server Members and Message Content intents on the Bot page of the \
             Developer Portal; the bot does not start without them. Then set the features up \
             with `/welcome`, `/server-log`, `/starboard` and `/ticket-panel`, and start a \
             giveaway with `/giveaway start`. Members see these commands only with the Manage \
             Server permission, and `/server-log` only as administrators: it shows messages \
             of every channel. Each feature is one file in `src`: change it as you like, or \
             delete it together with its two lines in `src/main.rs`."
        }
        Template::Music => {
            "Building it takes CMake and a C compiler. Put audio files (MP3, AAC, FLAC, Ogg or \
             WAV) into the `music` folder, join a voice channel and type `/play`, `/upload` or \
             `/radio`. The bot needs the Connect and Speak permissions there. The stations are \
             a list in `src/player.rs`. Playing from video sites is not part of it: see the \
             music chapter of the RDA guide for that. Play only what you have the rights to."
        }
        Template::Minimal
        | Template::Standard
        | Template::HttpWorker
        | Template::Production
        | Template::Plugin => "Then type `/ping` in your server.",
    }
}

/// Every file of the Cloudflare Workers template, which shares none of
/// [`COMMON`]: it builds for wasm32 and keeps its token in a Worker
/// secret instead of `.env`.
const HTTP_WORKER: &[(&str, &str)] = &[
    (
        "Cargo.toml",
        include_str!("../../templates/http-worker/Cargo.toml.tmpl"),
    ),
    (
        "wrangler.toml",
        include_str!("../../templates/http-worker/wrangler.toml.tmpl"),
    ),
    (
        ".dev.vars.example",
        include_str!("../../templates/http-worker/dev.vars.example.tmpl"),
    ),
    (
        ".gitignore",
        include_str!("../../templates/http-worker/gitignore.tmpl"),
    ),
    (
        ".github/workflows/ci.yml",
        include_str!("../../templates/http-worker/ci.yml.tmpl"),
    ),
    (
        "README.md",
        include_str!("../../templates/http-worker/README.md.tmpl"),
    ),
    (
        "src/lib.rs",
        include_str!("../../templates/http-worker/lib.rs.tmpl"),
    ),
    (
        "src/bin/commands.rs",
        include_str!("../../templates/http-worker/commands.rs.tmpl"),
    ),
];

/// The `worker` release the Workers template depends on, matching RDA's
/// `worker-09` feature.
const WORKER_REQUIREMENT: &str = "0.9";

/// Names a new package may not have: Rust keywords (Cargo refuses them)
/// and crates the generated project depends on, whose names would clash.
const RESERVED: &[&str] = &[
    "as",
    "async",
    "await",
    "break",
    "const",
    "continue",
    "crate",
    "dyn",
    "else",
    "enum",
    "extern",
    "false",
    "fn",
    "for",
    "if",
    "impl",
    "in",
    "let",
    "loop",
    "match",
    "mod",
    "move",
    "mut",
    "pub",
    "ref",
    "return",
    "self",
    "static",
    "struct",
    "super",
    "trait",
    "true",
    "type",
    "unsafe",
    "use",
    "where",
    "while",
    "abstract",
    "become",
    "box",
    "do",
    "final",
    "gen",
    "macro",
    "override",
    "priv",
    "try",
    "typeof",
    "unsized",
    "virtual",
    "yield",
    "std",
    "core",
    "alloc",
    "proc_macro",
    "test",
    "rda",
    "rda_rt",
    "rda_store",
    "fastrand",
    "serde",
    "serde_json",
    "tokio",
    "worker",
    "rda_test",
];

/// Where the generated project gets RDA from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// The crates.io release matching this tool's version.
    Registry,
    /// A local checkout: the folder that holds RDA's `crates/` folder.
    Path(PathBuf),
}

/// Runs `rda new <args>` and returns the exit code.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    let args = match Args::parse(args, &[], &["--template", "--path", "--rda-path"]) {
        Ok(args) => args,
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    if args.help {
        let _ = writeln!(streams.out, "{USAGE}");
        return EXIT_OK;
    }
    if let Err(message) = args.at_most(1) {
        return usage_error(streams, USAGE, &message);
    }
    let Some(name) = args.positionals.first() else {
        return usage_error(streams, USAGE, "missing the project NAME");
    };
    let name = name.to_string_lossy().into_owned();
    if let Err(message) = check_name(&name) {
        return usage_error(streams, USAGE, &message);
    }
    let template = match args.value("--template").unwrap_or("standard") {
        "standard" => Template::Standard,
        "minimal" => Template::Minimal,
        "moderation" => Template::Moderation,
        "community" => Template::Community,
        "music" => Template::Music,
        "http-worker" => Template::HttpWorker,
        "production" => Template::Production,
        "plugin" => Template::Plugin,
        other => {
            return usage_error(
                streams,
                USAGE,
                &format!(
                    "unknown template `{other}`; \
                     use `standard`, `minimal`, `moderation`, `community`, `music`, \
                     `http-worker`, `production` or `plugin`"
                ),
            );
        }
    };
    let source = match args.value("--rda-path") {
        None => Source::Registry,
        Some(path) => match std::path::absolute(path) {
            Ok(path) => Source::Path(path),
            Err(error) => return fail(streams, &format!("cannot resolve `{path}`: {error}")),
        },
    };
    let dir = args
        .value("--path")
        .map_or_else(|| PathBuf::from(&name), PathBuf::from);

    let files = match render(template, &name, &source) {
        Ok(files) => files,
        Err(message) => return fail(streams, &message),
    };
    if let Err(message) = write_project(&dir, &files) {
        return fail(streams, &message);
    }
    let next = match template {
        Template::HttpWorker => {
            "set DISCORD_PUBLIC_KEY in wrangler.toml\n  \
             npx wrangler secret put DISCORD_TOKEN\n  \
             npx wrangler deploy  (then see README.md)"
        }
        Template::Plugin => {
            "cargo test\n  \
             (add it to a bot with `.plugin(..)`; see README.md)"
        }
        Template::Production => {
            "start Redis, copy .env.example to .env and set DISCORD_TOKEN\n  \
             rda dev  (see README.md for Docker and Kubernetes)"
        }
        Template::Minimal
        | Template::Standard
        | Template::Moderation
        | Template::Community
        | Template::Music => {
            "copy .env.example to .env and set DISCORD_TOKEN (and RDA_DEV_GUILD)\n  \
             rda dev"
        }
    };
    let _ = writeln!(
        streams.out,
        "Created the {} `{name}` in {}.\n\nNext steps:\n  cd {}\n  {next}",
        if template == Template::Plugin {
            "plugin"
        } else {
            "bot"
        },
        dir.display(),
        shell_path(&dir)
    );
    EXIT_OK
}

/// `path` as it is typed in a shell: in quotes when it has a space.
fn shell_path(path: &Path) -> String {
    let path = path.display().to_string();
    if path.contains(char::is_whitespace) {
        format!("\"{path}\"")
    } else {
        path
    }
}

/// Prints an error that is not a usage mistake; returns the exit code for
/// it.
fn fail(streams: &mut Streams<'_>, message: &str) -> u8 {
    let _ = writeln!(streams.err, "error: {message}");
    EXIT_FAILED
}

/// Checks that `name` can be a Cargo package name: ASCII letters, digits,
/// `-` and `_`, not starting with a digit, and not reserved.
///
/// # Errors
///
/// A message saying what is wrong and what to use instead.
pub(crate) fn check_name(name: &str) -> Result<(), String> {
    let valid_chars = name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if name.is_empty() || !valid_chars {
        return Err(format!(
            "`{name}` is not a valid package name: use ASCII letters, digits, `-` and `_`, \
             such as `my-bot`"
        ));
    }
    if name.starts_with(|c: char| c.is_ascii_digit()) {
        return Err(format!(
            "`{name}` is not a valid package name: it must not start with a digit"
        ));
    }
    let crate_name = name.replace('-', "_");
    if RESERVED.contains(&crate_name.as_str()) {
        return Err(format!(
            "`{name}` is reserved (a Rust keyword or a crate the bot depends on); \
             pick another name, such as `{name}-bot`"
        ));
    }
    Ok(())
}

/// `name` as container images, Kubernetes objects and Workers may be
/// called: lowercase letters, digits and `-`, with a letter or digit at
/// both ends.
// kubernetes: "Object Names and IDs", RFC 1035 label names (Services).
pub(crate) fn slug(name: &str) -> String {
    let slug = name.to_ascii_lowercase().replace('_', "-");
    match slug.trim_matches('-') {
        "" => "bot".to_owned(),
        slug => slug.to_owned(),
    }
}

/// The files of a new project: (relative path, content).
///
/// # Errors
///
/// A message when the RDA path cannot be written into `Cargo.toml`.
pub(crate) fn render(
    template: Template,
    name: &str,
    source: &Source,
) -> Result<Vec<(&'static str, String)>, String> {
    let dependencies = dependencies(template, source)?;
    let dev_dependencies = match template {
        // The tests run the plugin's commands through `rda-test`.
        Template::Plugin => dependency(source, "rda-test", true, &[])?,
        _ => String::new(),
    };
    let crate_name = name.replace('-', "_");
    let slug = slug(name);
    let (common, specific) = match template {
        Template::Minimal => (COMMON, MINIMAL),
        Template::Standard => (COMMON, STANDARD),
        Template::Moderation => (COMMON, MODERATION),
        Template::Community => (COMMON, COMMUNITY),
        Template::Music => (COMMON, MUSIC),
        Template::HttpWorker => (&[][..], HTTP_WORKER),
        Template::Production => (&[][..], PRODUCTION),
        Template::Plugin => (&[][..], PLUGIN),
    };
    Ok(common
        .iter()
        .chain(specific)
        .map(|(path, text)| {
            let content = text
                .replace("{{name}}", name)
                .replace("{{crate_name}}", &crate_name)
                .replace("{{slug}}", &slug)
                .replace("{{worker_version}}", WORKER_REQUIREMENT)
                .replace("{{dependencies}}", &dependencies)
                .replace("{{dev_dependencies}}", &dev_dependencies)
                .replace("{{invite}}", invite(template))
                .replace("{{try_it}}", try_it(template));
            (*path, content)
        })
        .collect())
}

/// The `[dependencies]` lines of a template.
fn dependencies(template: Template, source: &Source) -> Result<String, String> {
    // `#[rda::main]` starts the runtime, so the bot needs no `tokio`
    // dependency of its own.
    Ok(match template {
        Template::Plugin => dependency(source, "rda", true, &[])?,
        Template::Minimal | Template::Moderation => {
            dependency(source, "rda", true, &["telemetry"])?
        }
        Template::Standard => dependency(
            source,
            "rda",
            true,
            &["persist", "local-store", "telemetry"],
        )?,
        Template::Community => {
            dependency(
                source,
                "rda",
                true,
                &["persist", "local-store", "telemetry"],
            )? + "fastrand = \"2\"\n"
                + "serde = { version = \"1\", features = [\"derive\"] }\n"
                + "\n[dev-dependencies]\nserde_json = \"1\"\n"
        }
        Template::Music => dependency(source, "rda", true, &["voice", "telemetry"])?,
        Template::Production => {
            dependency(source, "rda", true, &["persist", "redis", "telemetry"])?
        }
        // No gateway, no runtime: the Worker runs on the JavaScript event
        // loop.
        Template::HttpWorker => {
            "[target.'cfg(target_arch = \"wasm32\")'.dependencies]\n".to_owned()
                + &dependency(source, "rda", false, &["worker-09"])?
                + &format!("worker = \"{WORKER_REQUIREMENT}\"\n")
                + "\n# For `src/bin/commands.rs` only.\n"
                + "[target.'cfg(not(target_arch = \"wasm32\"))'.dependencies]\n"
                + &dependency(source, "rda", false, &["http-mode", "tls-ring"])?
        }
    })
}

/// The dependency line for the RDA crate `name`, from `source`: with or
/// without its default features, and with `features`.
///
/// # Errors
///
/// A message when the checkout's path cannot be written into TOML.
fn dependency(
    source: &Source,
    name: &str,
    defaults: bool,
    features: &[&str],
) -> Result<String, String> {
    let version = env!("CARGO_PKG_VERSION");
    // `0.1.0` becomes `0.1`: any compatible release.
    let requirement = match version.split('.').collect::<Vec<_>>().as_slice() {
        ["0", minor, ..] => format!("0.{minor}"),
        [major, ..] => (*major).to_owned(),
        [] => version.to_owned(),
    };
    let location = match source {
        Source::Registry => format!("version = \"{requirement}\""),
        Source::Path(root) => {
            let path = root.join("crates").join(name);
            let path = path.to_string_lossy();
            // A TOML literal string keeps Windows backslashes as they are.
            if path.contains(['\'', '\n', '\r']) {
                return Err(format!(
                    "the path `{path}` cannot be written into Cargo.toml; \
                     move the RDA checkout to a path without quotes"
                ));
            }
            format!("path = '{path}'")
        }
    };
    let location = if defaults {
        location
    } else {
        format!("{location}, default-features = false")
    };
    Ok(
        if features.is_empty() && defaults && matches!(source, Source::Registry) {
            format!("{name} = \"{requirement}\"\n")
        } else if features.is_empty() {
            format!("{name} = {{ {location} }}\n")
        } else {
            let features = features
                .iter()
                .map(|feature| format!("\"{feature}\""))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{name} = {{ {location}, features = [{features}] }}\n")
        },
    )
}

/// Creates `dir` (if needed) and writes `files` into it.
///
/// # Errors
///
/// A message when `dir` is a file or a folder that is not empty (apart from
/// a `.git`), or a file cannot be written. Files written before the failure
/// stay.
pub(crate) fn write_project(dir: &Path, files: &[(&str, String)]) -> Result<(), String> {
    match std::fs::read_dir(dir) {
        Ok(mut entries) => {
            // A new repository cloned from its host holds only `.git`.
            if entries.any(|entry| entry.is_ok_and(|entry| entry.file_name() != ".git")) {
                return Err(format!(
                    "refusing to create the project in {}: the folder is not empty; \
                     pick a new name or an empty folder with --path",
                    dir.display()
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(format!("cannot use {}: {error}", dir.display()));
        }
    }
    for (path, content) in files {
        let path = dir.join(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
        file.write_all(content.as_bytes())
            .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;

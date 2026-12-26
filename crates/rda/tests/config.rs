//! Loading `Config`: the layers, validation, secrets and sections.

#![cfg(all(feature = "gateway", feature = "config-file"))]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use rda::config::{Config, ConfigError, ConfigLoader, LogFormat, ShardRange};

/// A new, empty directory for one test's files.
fn directory() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "rda-config-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// A loader reading `rda.toml` with `text` in a new directory, with the
/// given environment and no arguments.
fn with_file(text: &str, env: &[(&str, &str)]) -> (ConfigLoader, PathBuf) {
    let directory = directory();
    let path = directory.join("rda.toml");
    std::fs::write(&path, text).unwrap();
    let loader = Config::loader()
        .file(&path)
        .env(env.iter().map(|(name, value)| (*name, *value)))
        .args(Vec::<String>::new());
    (loader, directory)
}

/// A loader without a file.
fn without_file(env: &[(&str, &str)], args: &[&str]) -> ConfigLoader {
    Config::loader()
        .without_file()
        .env(env.iter().map(|(name, value)| (*name, *value)))
        .args(args.iter().copied())
}

fn refused(loader: &ConfigLoader) -> ConfigError {
    loader.load().expect_err("the configuration is refused")
}

#[test]
fn later_layers_override_earlier_ones() {
    let file = "dev_guild = 1\nlog_format = \"json\"\nlog_filter = \"warn\"\n";
    let (loader, _directory) = with_file(file, &[]);
    let config = loader.load().unwrap();
    assert_eq!(config.dev_guild().map(|guild| guild.get()), Some(1));
    assert_eq!(config.log_format(), Some(LogFormat::Json));
    assert_eq!(config.log_filter(), Some("warn"));

    let env = [("RDA_DEV_GUILD", "2"), ("RDA_LOG_FORMAT", "Pretty")];
    let config = loader.clone().env(env).load().unwrap();
    assert_eq!(config.dev_guild().map(|guild| guild.get()), Some(2));
    assert_eq!(config.log_format(), Some(LogFormat::Pretty), "lowercased");
    assert_eq!(config.log_filter(), Some("warn"), "kept from the file");

    let config = loader
        .clone()
        .env(env)
        .args(["--dev-guild=3", "--log-filter", "debug"])
        .load()
        .unwrap();
    assert_eq!(config.dev_guild().map(|guild| guild.get()), Some(3));
    assert_eq!(config.log_filter(), Some("debug"));
    assert_eq!(config.log_format(), Some(LogFormat::Pretty));

    // An empty variable counts as unset.
    let config = loader.env([("RDA_DEV_GUILD", " ")]).load().unwrap();
    assert_eq!(config.dev_guild().map(|guild| guild.get()), Some(1));
}

#[test]
fn a_missing_default_file_is_fine_and_a_named_one_is_not() {
    let config = without_file(&[("HOME", "/home/bot")], &[]).load().unwrap();
    assert_eq!(config.dev_guild(), None);
    assert_eq!(config.file_path(), None);

    let missing = directory().join("missing.toml");
    let loader = without_file(&[("RDA_CONFIG", missing.to_str().unwrap())], &[]);
    let error = refused(&loader);
    assert_eq!(error.path(), Some(missing.as_path()));
    assert!(error.to_string().contains("cannot read"), "{error}");

    let (_, directory) = with_file("dev_guild = 7\n", &[]);
    let path = directory.join("rda.toml");
    let config = without_file(&[], &["--config", path.to_str().unwrap()])
        .load()
        .unwrap();
    assert_eq!(config.dev_guild().map(|guild| guild.get()), Some(7));
    assert_eq!(config.file_path(), Some(path.as_path()));
}

#[test]
fn the_variables_kubernetes_adds_for_a_service_are_accepted() {
    // What a pod gets for a Service named `rda-rest` with a port 8080.
    let service = [
        ("RDA_REST_SERVICE_HOST", "10.0.0.7"),
        ("RDA_REST_SERVICE_PORT", "8080"),
        ("RDA_REST_SERVICE_PORT_HTTP", "8080"),
        ("RDA_REST_PORT", "tcp://10.0.0.7:8080"),
        ("RDA_REST_PORT_8080_TCP", "tcp://10.0.0.7:8080"),
        ("RDA_REST_PORT_8080_TCP_PROTO", "tcp"),
        ("RDA_REST_PORT_8080_TCP_PORT", "8080"),
        ("RDA_REST_PORT_8080_TCP_ADDR", "10.0.0.7"),
    ];
    without_file(&service, &[]).load().unwrap();
    // Without the Service, such a name is a mistake like any other.
    let error = refused(&without_file(&[("RDA_REST_PORT", "8080")], &[]));
    assert_eq!(error.variable(), Some("RDA_REST_PORT"));
    let error = refused(&without_file(
        &[
            ("RDA_REST_SERVICE_HOST", "10.0.0.7"),
            ("RDA_REST_POTR", "1"),
        ],
        &[],
    ));
    assert_eq!(error.variable(), Some("RDA_REST_POTR"));
}

#[test]
fn an_unknown_rda_variable_is_refused_with_a_suggestion() {
    let loader = without_file(&[("RDA_DEV_GIULD", "1"), ("PATH", "/bin")], &[]);
    let error = refused(&loader);
    assert_eq!(error.variable(), Some("RDA_DEV_GIULD"));
    let message = error.to_string();
    assert!(message.contains("did you mean RDA_DEV_GUILD?"), "{message}");
    assert!(message.contains("RDA_TOKEN_FILE"), "lists the known ones");

    // Variables of other programs, and of RDA's tools, are fine.
    let loader = without_file(
        &[
            ("DATABASE_URL", "x"),
            ("RDA_APPLICATION_ID", "1"),
            ("RDA_EXPORT_COMMANDS", "commands.json"),
            ("RDA_FATAL_REQUEST", "x"),
            ("RDA_FATAL_RESPONSE", "x"),
            ("RDA_JOBS_REQUEST", "x"),
            ("RDA_JOBS_RESPONSE", "x"),
            ("RDA_RESHARD_REQUEST", "x"),
            ("RDA_RESHARD_RESPONSE", "x"),
            ("RDA_STOP_ON_STDIN_EOF", "1"),
            ("RDA_UPDATE_COMMANDS_LOCK", "1"),
        ],
        &[],
    );
    assert!(loader.load().is_ok());
}

#[test]
fn invalid_values_name_their_place() {
    let (loader, directory) = with_file("# bot\n\ndev_guild = \"general\"\n", &[]);
    let error = refused(&loader);
    assert_eq!(error.key(), Some("dev_guild"));
    assert_eq!((error.line(), error.column()), (Some(3), Some(13)));
    let place = format!("{}:3:13", directory.join("rda.toml").display());
    assert!(error.to_string().starts_with(&place), "{error}");

    let (loader, _directory) = with_file("log_format = \"xml\"\n", &[]);
    let error = refused(&loader);
    assert_eq!(error.key(), Some("log_format"));
    assert!(error.to_string().contains("`text`, `pretty` or `json`"));

    let error = refused(&without_file(&[("RDA_SHARDS", "4..2/8")], &[]));
    assert_eq!(error.variable(), Some("RDA_SHARDS"));
    assert_eq!(error.key(), Some("shards"));

    let error = refused(&without_file(&[], &["--dev-guild"]));
    assert_eq!(error.variable(), Some("--dev-guild"));
    assert!(error.to_string().contains("needs a value"));

    let (loader, _directory) = with_file("log_filter = \"info\"\nshards = = 1\n", &[]);
    let error = refused(&loader);
    assert_eq!(error.line(), Some(2), "a syntax error has a place: {error}");
}

#[test]
fn unknown_and_forbidden_keys_in_the_file_are_refused() {
    let (loader, _directory) = with_file("dev_giuld = 1\n", &[]);
    let error = refused(&loader);
    assert_eq!(error.key(), Some("dev_giuld"));
    assert_eq!((error.line(), error.column()), (Some(1), Some(1)));
    assert!(error.to_string().contains("did you mean `dev_guild`?"));

    let (loader, _directory) = with_file("token = \"abc.def\"\n", &[]);
    let message = refused(&loader).to_string();
    assert!(message.contains("token_file"), "{message}");
    assert!(!message.contains("abc.def"), "never echoes the token");

    let message = refused(&without_file(&[], &["--token", "abc.def"])).to_string();
    assert!(!message.contains("abc.def") && message.contains("RDA_TOKEN"));
}

#[test]
fn a_setting_given_as_a_list_or_table_is_refused() {
    for text in ["shards = [\"0..2/4\"]\n", "[log_format]\nkind = \"json\"\n"] {
        let (loader, _directory) = with_file(text, &[]);
        let error = refused(&loader).to_string();
        assert!(error.contains("expected a string"), "{error}");
    }
}

#[test]
fn the_token_follows_the_file_rule() {
    let directory = directory();
    let secret = directory.join("token");
    std::fs::write(&secret, "  file.token\n").unwrap();
    let secret = secret.to_str().unwrap();

    let config = without_file(&[("RDA_TOKEN_FILE", secret)], &[])
        .load()
        .unwrap();
    assert_eq!(config.token().unwrap().expose_secret(), "file.token");

    let config = without_file(
        &[("RDA_TOKEN_FILE", secret), ("RDA_TOKEN", "plain.token")],
        &[],
    )
    .load()
    .unwrap();
    assert_eq!(
        config.token().unwrap().expose_secret(),
        "plain.token",
        "RDA_TOKEN comes first, as for Token::from_env"
    );

    let config = without_file(&[("RDA_TOKEN", "plain.token")], &["--token-file", secret])
        .load()
        .unwrap();
    assert_eq!(config.token().unwrap().expose_secret(), "file.token");

    // In rda.toml, relative to the file.
    let (loader, directory) = with_file("token_file = \"secrets/token\"\n", &[]);
    std::fs::create_dir_all(directory.join("secrets")).unwrap();
    std::fs::write(directory.join("secrets/token"), "relative.token").unwrap();
    let config = loader.load().unwrap();
    assert_eq!(config.token().unwrap().expose_secret(), "relative.token");
    assert_eq!(format!("{config:?}").matches("relative.token").count(), 0);

    let missing = without_file(&[], &[]).load().unwrap().token().unwrap_err();
    assert!(missing.to_string().contains("RDA_TOKEN"), "{missing}");

    let error = refused(&without_file(&[("RDA_TOKEN", "a b")], &[]));
    assert_eq!(error.variable(), Some("RDA_TOKEN"));
    assert!(!error.to_string().contains("a b"));
}

#[derive(Debug, PartialEq, serde::Deserialize)]
struct Music {
    #[serde(default)]
    volume: u8,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    station: Station,
}

#[derive(Debug, Default, PartialEq, serde::Deserialize)]
struct Station {
    #[serde(default)]
    password: Option<String>,
}

#[test]
fn sections_are_typed_and_read_secrets_from_files() {
    let file = "dev_guild = 5\n\n[music]\nvolume = 80\napi_key_file = \"key.txt\"\n\
                [music.station]\npassword_file = \"station.txt\"\n";
    let (loader, directory) = with_file(file, &[]);
    std::fs::write(directory.join("key.txt"), "music-key\n").unwrap();
    std::fs::write(directory.join("station.txt"), "Kennwort").unwrap();
    let config = loader.load().unwrap();
    assert!(config.has_section("music"));
    let music: Music = config.section("music").unwrap();
    assert_eq!(
        music,
        Music {
            volume: 80,
            api_key: Some("music-key".to_owned()),
            station: Station {
                password: Some("Kennwort".to_owned())
            },
        }
    );

    // A missing section reads as an empty table.
    assert!(!config.has_section("radio"));
    let radio: Music = config.section("radio").unwrap();
    assert_eq!(radio.volume, 0);
    #[derive(Debug, serde::Deserialize)]
    struct Required {
        #[expect(dead_code, reason = "only the error is looked at")]
        url: String,
    }
    let error = config.section::<Required>("database").unwrap_err();
    assert_eq!(error.key(), Some("database"));
    assert!(error.to_string().contains("url"), "{error}");
}

#[test]
fn section_errors_name_their_place() {
    let (loader, _directory) = with_file("[music]\nvolume = \"loud\"\n", &[]);
    let error = loader
        .load()
        .unwrap()
        .section::<Music>("music")
        .unwrap_err();
    assert_eq!(error.key(), Some("music"));
    assert_eq!((error.line(), error.column()), (Some(2), Some(10)));

    let (loader, _directory) = with_file("[music]\napi_key = \"a\"\napi_key_file = \"b\"\n", &[]);
    let error = loader
        .load()
        .unwrap()
        .section::<Music>("music")
        .unwrap_err();
    assert_eq!(error.key(), Some("music.api_key_file"));
    assert!(error.to_string().contains("keep one of them"));

    let (loader, _directory) = with_file("[music]\napi_key_file = \"missing.txt\"\n", &[]);
    let error = loader
        .load()
        .unwrap()
        .section::<Music>("music")
        .unwrap_err();
    assert_eq!(error.line(), Some(2));
    assert!(error.to_string().contains("cannot read the secret file"));
}

#[test]
fn reloading_reads_the_sources_again() {
    let (loader, directory) = with_file("[music]\nvolume = 10\n", &[]);
    let config = loader.load().unwrap();
    std::fs::write(directory.join("rda.toml"), "[music]\nvolume = 20\n").unwrap();
    let reloaded = config.reload().unwrap();
    assert_eq!(reloaded.section::<Music>("music").unwrap().volume, 20);
    assert_eq!(config.section::<Music>("music").unwrap().volume, 10);
}

#[test]
fn shard_ranges_parse() {
    let range: ShardRange = "16..32/64".parse().unwrap();
    assert_eq!((range.start(), range.end(), range.total()), (16, 32, 64));
    assert!(!range.is_full());
    assert_eq!(range.to_string(), "16..32/64");
    assert_eq!(ShardRange::full(4), "0..4/4".parse().ok());
    assert_eq!(ShardRange::full(0), None);
    for bad in ["", "0..4", "4..4/8", "0..9/8", "a..2/2", "0..2/0"] {
        assert!(bad.parse::<ShardRange>().is_err(), "{bad}");
    }
    let config = without_file(&[], &["--shards", "0..2/2", "--other", "value"])
        .load()
        .unwrap();
    assert_eq!(config.shards(), ShardRange::full(2));
}

#[cfg(feature = "telemetry")]
#[test]
fn telemetry_takes_the_log_settings() {
    use rda::telemetry::Telemetry;

    let config = without_file(&[("RDA_LOG_FORMAT", "json")], &["--log-filter=debug"])
        .load()
        .unwrap();
    assert_eq!(Telemetry::from_config(&config).format(), LogFormat::Json);
    assert_eq!(
        Telemetry::from_config(&config),
        Telemetry::json().filter("debug")
    );
}

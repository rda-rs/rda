//! End-to-end tests of `rda i18n check`: they run the built binary and
//! check its exit code and output.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Runs the `rda` binary with `args`.
fn rda(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rda"))
        .args(args)
        .output()
        .expect("the rda binary runs")
}

fn fixture(name: &str) -> String {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
        .to_string_lossy()
        .into_owned()
}

/// A fresh, empty folder under cargo's temporary directory for tests.
fn temp_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes `files` (`("en-US/main.ftl", "hello = Hello!")`, ...) under `dir`.
fn write_files(dir: &Path, files: &[(&str, &str)]) {
    for (path, contents) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).unwrap()
}

#[test]
fn clean_folder_exits_zero() {
    let output = rda(&["i18n", "check", &fixture("clean")]);
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(text.contains("\nde: 1 file, 5 keys, ok\n"), "{text}");
    assert!(text.contains("\nen-US: 2 files, 5 keys, ok\n"), "{text}");
    assert!(
        text.ends_with("passed: 0 errors, 0 warnings in 2 locales\n"),
        "{text}"
    );
}

#[test]
fn errors_exit_one_and_are_grouped_by_locale() {
    let output = rda(&["i18n", "check", &fixture("broken")]);
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(
        text.contains("\nde: 1 file, 5 keys, 3 errors, 1 warning\n"),
        "{text}"
    );
    assert!(text.contains("error[parse-error] "), "{text}");
    assert!(text.contains("fr/main.ftl:2: invalid Fluent"), "{text}");
    assert!(text.contains("\ngerman: 1 error, 0 warnings\n"), "{text}");
    assert!(
        text.ends_with("failed: 5 errors, 4 warnings in 3 locales\n"),
        "{text}"
    );
}

#[test]
fn warnings_pass_unless_strict() {
    let dir = temp_dir("i18n-warnings");
    write_files(
        &dir,
        &[
            ("en-US/main.ftl", "hello = Hello!\nbye = Goodbye!\n"),
            ("de/main.ftl", "hello = Hallo!\n"),
        ],
    );
    let dir = dir.to_string_lossy();
    let output = rda(&["i18n", "check", &dir]);
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(text.contains("warning[missing-key] `bye`"), "{text}");
    assert!(text.contains("with --strict"), "{text}");

    let output = rda(&["i18n", "check", "--strict", &dir]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout(&output));
    assert!(stdout(&output).contains("error[missing-key] `bye`"));
}

#[test]
fn a_file_outside_a_locale_folder_is_noticed() {
    let dir = temp_dir("i18n-stray");
    write_files(
        &dir,
        &[
            ("en-US/main.ftl", "hello = Hello!\n"),
            ("de.ftl", "hello = Hallo!\n"),
            ("notes.txt", "not a translation"),
        ],
    );
    let dir = dir.to_string_lossy();
    let output = rda(&["i18n", "check", &dir]);
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{text}");
    assert!(text.contains("warning[stray-file] "), "{text}");
    assert!(text.contains("/de.ftl: the bot does not read"), "{text}");
    assert!(text.contains("0 errors, 1 warning in 1 locale\n"), "{text}");

    let output = rda(&["i18n", "check", "--strict", &dir]);
    assert_eq!(output.status.code(), Some(1), "{}", stdout(&output));
}

#[test]
fn default_locale_can_be_changed() {
    let dir = temp_dir("i18n-default");
    write_files(
        &dir,
        &[
            ("en-GB/main.ftl", "colour = Colour\n"),
            ("en-US/main.ftl", "colour = Color\n"),
        ],
    );
    let dir = dir.to_string_lossy();
    let output = rda(&["i18n", "check", &dir, "--default=en-GB"]);
    assert_eq!(output.status.code(), Some(0), "{}", stdout(&output));
    assert!(stdout(&output).contains("default locale en-GB"));

    let output = rda(&["i18n", "check", &dir, "--default", "de"]);
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(text.contains("error[missing-default-locale]"), "{text}");
}

#[test]
fn json_output_is_machine_readable() {
    let output = rda(&["i18n", "check", "--format", "json", &fixture("broken")]);
    let json = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{json}");
    assert_eq!(json.lines().count(), 1, "{json}");
    assert!(json.starts_with("{\"version\":1,\"dir\":"), "{json}");
    assert!(
        json.contains(
            "\"summary\":{\"locales\":3,\"files\":3,\"keys\":11,\"errors\":5,\"warnings\":4}"
        ),
        "{json}"
    );
    assert!(
        json.contains(
            "{\"severity\":\"error\",\"code\":\"unknown-variable\",\"locale\":\"de\",\
             \"file\":\"de/main.ftl\",\"line\":2,\"key\":\"rolled\",\"variable\":\"sides\","
        ),
        "{json}"
    );
}

#[test]
fn an_unreadable_dir_fails_and_a_bad_default_is_a_usage_error() {
    let missing = temp_dir("i18n-missing").join("not-here");
    let output = rda(&["i18n", "check", &missing.to_string_lossy()]);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    let err = String::from_utf8(output.stderr).unwrap();
    assert!(err.starts_with("error: cannot read"), "{err}");

    let output = rda(&["i18n", "check", &fixture("clean"), "--default", "english"]);
    assert_eq!(output.status.code(), Some(2));
    let err = String::from_utf8(output.stderr).unwrap();
    assert!(err.contains("not a Discord locale"), "{err}");
}

#[test]
fn not_utf8_is_a_parse_error() {
    let dir = temp_dir("i18n-encoding");
    write_files(&dir, &[("en-US/main.ftl", "hello = Hello!\n")]);
    std::fs::write(dir.join("en-US").join("latin1.ftl"), b"bye = Tsch\xfcss\n").unwrap();
    let output = rda(&["i18n", "check", &dir.to_string_lossy()]);
    let text = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{text}");
    assert!(
        text.contains("latin1.ftl: the file is not valid UTF-8"),
        "{text}"
    );
}

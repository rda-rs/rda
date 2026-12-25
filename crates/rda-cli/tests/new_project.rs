//! End-to-end tests of `rda new`: they run the built binary.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// Runs the `rda` binary with `args`.
fn rda(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rda"))
        .args(args)
        .output()
        .expect("the rda binary runs")
}

/// A path under cargo's temporary directory for tests, removed first.
fn temp_path(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn creates_a_project_and_never_overwrites() {
    let dir = temp_path("new-standard");
    let path = dir.to_str().unwrap();
    let output = rda(&["new", "my-bot", "--path", path]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains("rda dev"));
    for file in [
        "Cargo.toml",
        ".env.example",
        ".gitignore",
        ".github/workflows/ci.yml",
        "README.md",
        "src/main.rs",
        "src/commands.rs",
    ] {
        assert!(dir.join(file).is_file(), "{file}");
    }
    let main = std::fs::read_to_string(dir.join("src/main.rs")).unwrap();

    // A second run refuses and leaves the files alone.
    std::fs::write(dir.join("src/main.rs"), "// edited\n").unwrap();
    let output = rda(&["new", "my-bot", "--path", path]);
    assert_eq!(output.status.code(), Some(2));
    assert!(
        text(&output.stderr).contains("not empty"),
        "{}",
        text(&output.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("src/main.rs")).unwrap(),
        "// edited\n"
    );
    assert!(main.contains("persist_sessions"));
}

#[test]
fn an_empty_folder_is_used_and_a_file_is_refused() {
    let dir = temp_path("new-empty");
    std::fs::create_dir_all(&dir).unwrap();
    let output = rda(&[
        "new",
        "pinger",
        "--template",
        "minimal",
        "--path",
        dir.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(dir.join("src/main.rs").is_file());
    assert!(!dir.join("src/commands.rs").exists());

    let file = temp_path("new-file");
    std::fs::write(&file, "").unwrap();
    let output = rda(&["new", "pinger", "--path", file.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(2));
    assert!(text(&output.stderr).starts_with("error: cannot use"));
    let _ = std::fs::remove_file(&file);
}

#[test]
fn the_moderation_template_is_created() {
    let dir = temp_path("new-moderation");
    let output = rda(&[
        "new",
        "mod-bot",
        "--template",
        "moderation",
        "--path",
        dir.to_str().unwrap(),
    ]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(text(&output.stdout).contains("rda dev"));
    assert!(dir.join("src/main.rs").is_file());
    assert!(dir.join("src/moderation.rs").is_file());
    assert!(!dir.join("src/commands.rs").exists());
}

#[test]
fn usage_mistakes_are_explained() {
    for (args, message) in [
        (&["new"][..], "missing the project NAME"),
        (&["new", "2bot"], "must not start with a digit"),
        (&["new", "rda"], "reserved"),
        (
            &["new", "bot", "--template", "huge"],
            "unknown template `huge`",
        ),
        (&["new", "bot", "extra"], "unexpected argument `extra`"),
    ] {
        let output = rda(args);
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        let stderr = text(&output.stderr);
        assert!(stderr.contains(message), "{args:?}: {stderr}");
    }
}

/// Generates every template against this checkout and builds and tests it.
/// Needs the `wasm32-unknown-unknown` target for the Worker. Slow (it compiles RDA), so it only runs on request:
/// `cargo test -p rda-cli -- --ignored`.
#[test]
#[ignore = "compiles RDA and the generated projects"]
fn generated_projects_build() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let root = std::path::absolute(root).unwrap();
    for template in [
        "minimal",
        "standard",
        "moderation",
        "community",
        "music",
        "production",
        "plugin",
        "http-worker",
    ] {
        let dir = temp_path(&format!("new-build-{template}"));
        let output = rda(&[
            "new",
            "built-bot",
            "--template",
            template,
            "--path",
            dir.to_str().unwrap(),
            "--rda-path",
            root.to_str().unwrap(),
        ]);
        assert!(output.status.success(), "{}", text(&output.stderr));
        let worker: &[&str] = &[
            "clippy",
            "--lib",
            "--target",
            "wasm32-unknown-unknown",
            "--",
            "-D",
            "warnings",
        ];
        for args in [
            &["fmt", "--check"][..],
            &["test"],
            &["clippy", "--", "-D", "warnings"],
        ]
        .into_iter()
        .chain((template == "http-worker").then_some(worker))
        {
            let status = Command::new(env!("CARGO"))
                .args(args)
                .current_dir(&dir)
                // Shares the build of RDA between the projects.
                .env("CARGO_TARGET_DIR", Path::new(env!("CARGO_TARGET_TMPDIR")).join("new-build-target"))
                .status()
                .unwrap();
            assert!(status.success(), "{template}: cargo {args:?}");
        }
    }
}

#[test]
fn the_clone_of_an_empty_repository_is_used() {
    let dir = temp_path("new cloned");
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    let path = dir.to_str().unwrap();
    let output = rda(&["new", "pinger", "--path", path]);
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert!(dir.join("src/main.rs").is_file());
    let stdout = text(&output.stdout);
    assert!(stdout.contains(&format!("cd \"{path}\"")), "{stdout}");
}

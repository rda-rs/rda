//! Ties RDA's error codes to their pages in `docs/guide/errors`.
//!
//! Every code the library can report has a page, every page belongs to a
//! code, and a released code never changes or disappears: a code that is no
//! longer emitted moves to [`RETIRED`] and keeps its page.

use std::collections::BTreeSet;
use std::path::Path;

use rda::error::ErrorKind;
use rda_gateway::shard::close::FatalReason;

/// Every code the library reports, as released. Changing an entry is a
/// breaking change; a new error type adds its codes here and a page each.
const RELEASED: &[&str] = &[
    // rda::error::ErrorKind
    "user",
    "internal",
    "http",
    "rate-limited",
    "missing-permissions",
    "missing-access",
    "permissions-unknown",
    "interaction-expired",
    "handler-timeout",
    "modal-too-late",
    "invalid-message",
    "capacity-exceeded",
    "wait-timed-out",
    "cooldown",
    "missing-sku",
    "needs-interaction",
    "setup",
    // rda_gateway::shard::close::FatalReason
    "token-invalid",
    "invalid-shard",
    "sharding-required",
    "invalid-api-version",
    "invalid-intents",
    "disallowed-intents",
    "session-starts-exhausted",
    "ready-too-large",
];

/// Codes that were released and are no longer emitted. Their pages stay,
/// marked "not emitted since", so old links keep working.
const RETIRED: &[&str] = &[];

/// The codes of every error type, from the types themselves.
fn emitted() -> Vec<&'static str> {
    [ErrorKind::ERROR_CODES, FatalReason::ERROR_CODES].concat()
}

fn pages_dir() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/guide/errors"
    ))
}

/// The pages: file stem and text, without the folder's `README.md` (the
/// index) and the helper files starting with `_` (the template).
fn pages() -> Vec<(String, String)> {
    let mut pages: Vec<(String, String)> = std::fs::read_dir(pages_dir())
        .expect("docs/guide/errors exists")
        .map(|entry| entry.expect("docs/guide/errors is readable").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .filter_map(|path| {
            let stem = path.file_stem()?.to_str()?.to_owned();
            (!stem.starts_with('_') && stem != "README").then(|| {
                let text = std::fs::read_to_string(&path)
                    .expect("pages are UTF-8")
                    .replace("\r\n", "\n");
                (stem, text)
            })
        })
        .collect();
    pages.sort();
    pages
}

#[test]
fn codes_are_unique_kebab_case_and_as_released() {
    let emitted = emitted();
    let unique: BTreeSet<_> = emitted.iter().copied().collect();
    assert_eq!(
        unique.len(),
        emitted.len(),
        "a code is used twice: {emitted:?}"
    );
    for code in &emitted {
        assert!(
            !code.is_empty()
                && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
                && !code.starts_with('-')
                && !code.ends_with('-'),
            "`{code}` is not kebab-case"
        );
    }
    let released: BTreeSet<_> = RELEASED.iter().copied().collect();
    assert_eq!(
        unique, released,
        "the codes changed; a released code must never change (retire it instead)"
    );
    for code in RETIRED {
        assert!(
            !unique.contains(code),
            "`{code}` is retired but still emitted"
        );
    }
}

#[test]
fn every_code_has_a_page_and_every_page_a_code() {
    let expected: BTreeSet<String> = RELEASED
        .iter()
        .chain(RETIRED)
        .map(|code| (*code).to_owned())
        .collect();
    let found: BTreeSet<String> = pages().into_iter().map(|(stem, _)| stem).collect();
    let missing: Vec<_> = expected.difference(&found).collect();
    let stray: Vec<_> = found.difference(&expected).collect();
    assert!(
        missing.is_empty(),
        "codes without a page in docs/guide/errors (copy _template.md): {missing:?}"
    );
    assert!(
        stray.is_empty(),
        "pages in docs/guide/errors without a code: {stray:?}"
    );
}

#[test]
fn every_page_follows_the_template() {
    for (code, text) in pages() {
        let mut lines = text.lines();
        let title = lines.next().unwrap_or_default();
        assert!(
            title.starts_with("# ") && title.len() > 2,
            "{code}.md: the first line must be the title (`# ...`)"
        );
        assert!(
            text.lines()
                .any(|line| line.starts_with(&format!("Code: `{code}`"))),
            "{code}.md: needs a line starting with Code: `{code}`"
        );
        for section in ["## What happens", "## What to do"] {
            assert!(
                text.lines().any(|line| line == section),
                "{code}.md: missing the section `{section}`"
            );
        }
        if RETIRED.contains(&code.as_str()) {
            assert!(
                text.contains("not emitted since"),
                "{code}.md: a retired code's page says since when it is not emitted"
            );
        }
    }
}

#[test]
fn links_hold_only_the_version_and_the_code() {
    let prefix = format!(
        "https://rda.rs/v/{}.{}/e/",
        env!("CARGO_PKG_VERSION_MAJOR"),
        env!("CARGO_PKG_VERSION_MINOR")
    );
    let error = rda::Error::internal("a message that must not leak");
    assert_eq!(error.docs_url(), format!("{prefix}internal"));
    assert_eq!(
        FatalReason::TokenInvalid.docs_url(),
        format!("{prefix}token-invalid")
    );
}

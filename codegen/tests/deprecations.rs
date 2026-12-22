//! Acceptance test for `deprecations.toml`: with entries for a real endpoint
//! and a real request field, the generated REST client marks them
//! `#[deprecated]` and reports their use at runtime. The entries are
//! given here, so the test does not depend on what the committed file lists.

use std::path::PathBuf;

use rda_codegen::deprecations::Deprecations;

const ENTRIES: &str = r#"
[[deprecation]]
item = "create_message"
since = "2026-11-01"
removal = "2027-03-01"
link = "https://example.com/endpoint"
replacement = "send_message"

[[deprecation]]
item = "MessageCreateRequest.sticker_ids"
since = "2026-11-02"
removal = "2027-04-01"
link = "https://example.com/field"
"#;

/// Generates the code with `ENTRIES` and returns the endpoint and request
/// files of `rda-http`.
fn generate() -> (String, String) {
    let dir = rda_codegen::package_dir();
    let (lock, mut spec) = rda_codegen::load_spec(&dir).expect("the pinned schema loads");
    let mut overrides = rda_codegen::overrides::Overrides::load(&dir).unwrap();
    overrides.load_lock(&dir).unwrap();
    overrides.deprecations = Deprecations::parse(ENTRIES).unwrap();
    overrides
        .deprecations
        .check(&spec)
        .expect("the entries name a real operation and field");
    let events = rda_codegen::events::Events::load(&dir).unwrap();
    rda_codegen::events::inject(&events, &mut spec, &mut overrides).unwrap();
    let limits = rda_codegen::limits::load(&dir).unwrap();
    let document: serde_json::Value =
        serde_json::from_slice(&lock.read_verified(&dir).unwrap()).unwrap();
    let files =
        rda_codegen::generate::generate(&lock, &spec, &overrides, &events, (&limits, &document))
            .unwrap();
    let file = |path: &str| {
        files
            .get(&PathBuf::from(path))
            .unwrap_or_else(|| panic!("{path} is generated"))
            .clone()
    };
    (
        file("crates/rda-http/src/generated/api/mod.rs"),
        file("crates/rda-http/src/generated/api/requests.rs"),
    )
}

/// The generated text around the first `start`: the attributes before it
/// and `len` bytes from it.
fn section<'a>(text: &'a str, start: &str, len: usize) -> &'a str {
    let at = text
        .find(start)
        .unwrap_or_else(|| panic!("`{start}` is generated"));
    &text[at.saturating_sub(300)..(at + len).min(text.len())]
}

#[test]
fn deprecated_items_are_marked_and_reported_at_runtime() {
    let (endpoints, requests) = generate();

    // The endpoint: the attribute, and a report before the request is built.
    let method = section(&endpoints, "pub fn create_message(", 900);
    assert!(method.contains("since: Some(\"2026-11-01\")"), "{method}");
    assert!(
        method.contains(
            "note = \"Discord: removal 2027-03-01 · use send_message · https://example.com/endpoint\""
        ),
        "{method}"
    );
    assert!(
        method.contains("self.http\n            .deprecated_use(")
            || method.contains("self.http.deprecated_use("),
        "{method}"
    );
    assert!(method.contains("item: \"create_message\""), "{method}");
    assert!(
        method.contains("replacement: Some(\"send_message\")"),
        "{method}"
    );
    // Its body has a deprecated field, so the body reports what it sets.
    assert!(
        method.contains("body.note_deprecated(self.http);"),
        "{method}"
    );

    // The field: the setter is marked, and the body reports it when set.
    // Other bodies have a `sticker_ids` too; only this one is listed.
    let start = requests
        .find("impl MessageCreateRequest {")
        .expect("MessageCreateRequest is generated");
    let message_create = &requests[start..];
    let setter = section(message_create, "pub fn sticker_ids(", 200);
    assert!(
        setter.contains("Discord: removal 2027-04-01 · https://example.com/field"),
        "{setter}"
    );
    let note = section(message_create, "pub(crate) fn note_deprecated(", 600);
    assert!(note.contains("if self.sticker_ids.is_some()"), "{note}");
    assert!(
        note.contains("item: \"MessageCreateRequest.sticker_ids\""),
        "{note}"
    );
    assert!(note.contains("replacement: None"), "{note}");

    // Other endpoints and bodies are unchanged.
    assert_eq!(endpoints.matches("deprecated_use(").count(), 1);
    assert_eq!(endpoints.matches("note_deprecated(").count(), 1);
    assert_eq!(requests.matches("fn note_deprecated(").count(), 1);
    assert_eq!(requests.matches("Discord: removal").count(), 1);
}

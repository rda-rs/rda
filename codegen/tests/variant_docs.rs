//! Acceptance test for `[variant_doc]`: an entry replaces the doc of a real
//! enum value in the generated model, and an entry naming no value is
//! rejected.

use std::collections::BTreeMap;
use std::path::PathBuf;

/// Generates the code with the committed overrides plus `docs`, and returns
/// the generated files or the error.
fn generate(docs: &[(&str, &str)]) -> Result<BTreeMap<PathBuf, String>, String> {
    let dir = rda_codegen::package_dir();
    let (lock, mut spec) = rda_codegen::load_spec(&dir).expect("the pinned schema loads");
    let mut overrides = rda_codegen::overrides::Overrides::load(&dir).unwrap();
    overrides.load_lock(&dir).unwrap();
    for (key, doc) in docs {
        overrides
            .variant_doc
            .insert((*key).to_owned(), (*doc).to_owned());
    }
    let events = rda_codegen::events::Events::load(&dir).unwrap();
    rda_codegen::events::inject(&events, &mut spec, &mut overrides).unwrap();
    let limits = rda_codegen::limits::load(&dir).unwrap();
    let document: serde_json::Value =
        serde_json::from_slice(&lock.read_verified(&dir).unwrap()).unwrap();
    rda_codegen::generate::generate(&lock, &spec, &overrides, &events, (&limits, &document))
}

#[test]
fn variant_docs_replace_value_docs_and_must_name_a_value() {
    let files = generate(&[("ButtonStyleTypes.DANGER", "a test doc for the red button")])
        .expect("the entry names a real value");
    let component = &files[&PathBuf::from("crates/rda-model/src/generated/component.rs")];
    let at = component
        .find("A test doc for the red button.")
        .expect("the doc is generated");
    let after = &component[at..(at + 200).min(component.len())];
    assert!(after.contains("Discord value: `4`."), "{after}");
    assert!(after.contains("Danger,"), "{after}");

    let error = generate(&[("ButtonStyleTypes.CRIMSON", "no such value")]).unwrap_err();
    assert!(
        error.contains("[variant_doc] `ButtonStyleTypes.CRIMSON`"),
        "{error}"
    );
}

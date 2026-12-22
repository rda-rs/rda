//! Acceptance test for the schema reader: the pinned Discord schema must load,
//! match its lock, and (with `schema_additions.json`) have the structure the
//! generator's design relies on.
//!
//! When the schema is updated these numbers may change. Update them in the same
//! change and check the report (`cargo run -p rda-codegen -- report`) for new
//! cycles or new shared types between requests and responses.

use std::collections::BTreeSet;

use rda_codegen::graph::Report;

#[test]
fn pinned_schema_has_the_expected_structure() {
    let (_, spec) =
        rda_codegen::load_spec(&rda_codegen::package_dir()).expect("the pinned schema loads");
    let report = Report::build(&spec).expect("no dangling references");

    assert_eq!(report.paths, 161);
    assert_eq!(report.operations, 255);
    assert_eq!(report.schemas, 573);
    assert_eq!(report.enums.len(), 94);
    assert_eq!(report.warnings, Vec::<String>::new());

    let primitives: BTreeSet<&str> = report.primitives.iter().map(String::as_str).collect();
    assert_eq!(
        primitives,
        BTreeSet::from(["Int53Type", "SnowflakeType", "UInt32Type"])
    );

    // The only reference cycle is the recursive error tree of 400 responses.
    assert_eq!(report.cycles, vec![vec!["ErrorDetails".to_owned()]]);

    // Requests and responses share only enums and the two ID primitives, so
    // request bodies can live with the REST client and responses with the model.
    let shared = report.shared();
    let non_enum: BTreeSet<&str> = shared
        .iter()
        .filter(|name| !report.enums.contains(*name))
        .map(String::as_str)
        .collect();
    assert_eq!(non_enum, BTreeSet::from(["Int53Type", "SnowflakeType"]));
    assert_eq!(shared.len(), 53);
}

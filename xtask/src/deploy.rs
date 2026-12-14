//! Checks of the files under `deploy/`: the Grafana dashboards and the
//! alert rules may only use metric names that RDA reports, so a renamed
//! metric cannot leave a dashboard panel silently empty.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use rda_base::metrics::CATALOG;

/// Metrics only `rda-proxy` reports; the rest come from the catalog.
const PROXY_ONLY: &[&str] = &[
    "rda_proxy_refusals_total",
    "rda_proxy_upstream_errors_total",
    "rda_proxy_gateway_published_total",
    "rda_proxy_gateway_publish_failures_total",
    "rda_proxy_gateway_commands_total",
    "rda_proxy_gateway_shards",
    "rda_proxy_gateway_shards_connected",
];

/// The series suffixes Prometheus adds to a histogram's name.
const HISTOGRAM_SUFFIXES: &[&str] = &["_bucket", "_sum", "_count"];

fn deploy_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the workspace root")
        .join("deploy")
}

/// Every `rda_...` word in `text`.
fn metric_names(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut start = 0;
    while let Some(found) = text[start..].find("rda_") {
        let begin = start + found;
        let boundary = begin == 0 || !is_name_byte(bytes[begin - 1]);
        let mut end = begin;
        while end < bytes.len() && is_name_byte(bytes[end]) {
            end += 1;
        }
        if boundary {
            names.insert(text[begin..end].to_owned());
        }
        start = end.max(begin + 4);
    }
    names
}

fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
}

/// Whether `name` is a known metric, or a histogram series of one.
fn is_known(name: &str) -> bool {
    let known =
        |name: &str| CATALOG.iter().any(|metric| metric.name == name) || PROXY_ONLY.contains(&name);
    known(name)
        || HISTOGRAM_SUFFIXES.iter().any(|suffix| {
            name.strip_suffix(suffix).is_some_and(|base| {
                CATALOG.iter().any(|metric| {
                    metric.name == base && metric.kind == rda_base::metrics::MetricKind::Histogram
                })
            })
        })
}

/// The files to check: every dashboard and rule file.
fn files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in ["grafana", "prometheus"] {
        let entries = std::fs::read_dir(deploy_dir().join(dir)).expect("the deploy folder");
        for entry in entries {
            files.push(entry.expect("a directory entry").path());
        }
    }
    files.sort();
    files
}

#[test]
fn deploy_files_use_only_known_metrics() {
    let files = files();
    assert!(
        files.len() >= 4,
        "the dashboards and rules exist: {files:?}"
    );
    for file in files {
        let text = std::fs::read_to_string(&file).expect("a readable file");
        if file
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            serde_json::from_str::<serde_json::Value>(&text)
                .unwrap_or_else(|error| panic!("{}: not JSON: {error}", file.display()));
        }
        let names = metric_names(&text);
        assert!(!names.is_empty(), "{} uses no metric", file.display());
        for name in names {
            assert!(
                is_known(&name),
                "{}: unknown metric `{name}`",
                file.display()
            );
        }
    }
}

#[test]
fn names_are_found_in_expressions() {
    let names = metric_names(r#"rate(rda_rest_429_total{scope="x"}[5m]) / my_rda_x"#);
    assert_eq!(
        names.into_iter().collect::<Vec<_>>(),
        ["rda_rest_429_total"]
    );
    assert!(is_known("rda_gateway_latency_seconds_bucket"));
    assert!(!is_known("rda_jobs_dead_bucket"));
    assert!(!is_known("rda_made_up_total"));
}

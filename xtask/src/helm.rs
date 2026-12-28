//! Checks of the Helm chart under `deploy/helm/rda`. Helm itself is not
//! needed: the checks catch the mistakes a review misses most easily, a
//! template that reads a value the values file does not define, an
//! unbalanced template block, and an `RDA_PROXY_*` variable the proxy
//! does not read.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the workspace root")
        .to_path_buf()
}

fn chart() -> PathBuf {
    workspace().join("deploy/helm/rda")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The templates, helpers included.
fn templates() -> Vec<(PathBuf, String)> {
    let mut files: Vec<_> = std::fs::read_dir(chart().join("templates"))
        .expect("the templates folder")
        .map(|entry| entry.expect("a directory entry").path())
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let text = read(&path);
            (path, text)
        })
        .collect()
}

/// Every key path of a YAML mapping written in block style (`a.b.c`),
/// read from the indentation. List items and their contents are skipped:
/// templates read lists whole.
fn key_paths(yaml: &str) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    // (indentation, key) of the mappings the current line is inside.
    let mut stack: Vec<(usize, String)> = Vec::new();
    for line in yaml.lines() {
        let content = line.trim_start();
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        let indent = line.len() - content.len();
        while stack.last().is_some_and(|(level, _)| *level >= indent) {
            stack.pop();
        }
        if content.starts_with("- ") || content == "-" {
            // A list item: nothing below it is a values path.
            stack.push((indent, String::new()));
            continue;
        }
        if stack.iter().any(|(_, key)| key.is_empty()) {
            continue;
        }
        let Some((key, _)) = content.split_once(':') else {
            continue;
        };
        let key = key.trim().to_owned();
        let mut path: Vec<&str> = stack.iter().map(|(_, key)| key.as_str()).collect();
        path.push(&key);
        paths.insert(path.join("."));
        stack.push((indent, key));
    }
    paths
}

/// Every `.Values.a.b` path a template reads.
fn values_read(text: &str) -> BTreeSet<String> {
    let mut paths = BTreeSet::new();
    let mut rest = text;
    while let Some(found) = rest.find(".Values.") {
        let start = found + ".Values.".len();
        let end = rest[start..]
            .find(|character: char| !(character.is_ascii_alphanumeric() || character == '.'))
            .map_or(rest.len(), |end| start + end);
        paths.insert(rest[start..end].trim_end_matches('.').to_owned());
        rest = &rest[end..];
    }
    paths
}

/// The template actions (`{{ ... }}`) of a file, trimmed of `-` and
/// spaces. Panics on an unclosed action.
fn actions(path: &Path, text: &str) -> Vec<String> {
    let mut actions = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find("{{") {
        let close = rest[open..]
            .find("}}")
            .unwrap_or_else(|| panic!("{}: unclosed `{{{{`", path.display()));
        let action = rest[open + 2..open + close]
            .trim_start_matches('-')
            .trim_end_matches('-')
            .trim();
        actions.push(action.to_owned());
        rest = &rest[open + close + 2..];
    }
    actions
}

#[test]
fn chart_metadata_is_complete() {
    let text = read(&chart().join("Chart.yaml"));
    let keys = key_paths(&text);
    for key in ["apiVersion", "name", "version", "appVersion", "description"] {
        assert!(keys.contains(key), "Chart.yaml has no `{key}`");
    }
    assert!(text.contains("apiVersion: v2"), "a Helm 3 chart");
}

#[test]
fn template_blocks_are_balanced() {
    for (path, text) in templates() {
        let mut open: Vec<String> = Vec::new();
        for action in actions(&path, &text) {
            if action.starts_with("/*") {
                assert!(
                    action.ends_with("*/"),
                    "{}: comment `{action}`",
                    path.display()
                );
                continue;
            }
            let word = action.split_whitespace().next().unwrap_or_default();
            match word {
                "if" | "range" | "with" | "define" | "block" => open.push(action.clone()),
                "else" => assert!(
                    open.last()
                        .is_some_and(|block| !block.starts_with("define")),
                    "{}: `else` outside a block",
                    path.display()
                ),
                "end" => {
                    open.pop()
                        .unwrap_or_else(|| panic!("{}: `end` without a block", path.display()));
                }
                _ => {}
            }
        }
        assert!(
            open.is_empty(),
            "{}: unclosed blocks {open:?}",
            path.display()
        );
    }
}

#[test]
fn templates_read_only_defined_values() {
    let defined = key_paths(&read(&chart().join("values.yaml")));
    let mut checked = 0;
    for (path, text) in templates() {
        for read in values_read(&text) {
            checked += 1;
            assert!(
                defined.contains(&read),
                "{}: `.Values.{read}` is not in values.yaml",
                path.display()
            );
        }
    }
    assert!(checked > 50, "the templates read values: {checked}");
}

#[test]
fn templates_use_only_proxy_variables_the_proxy_reads() {
    let mut source = String::new();
    for file in ["config.rs", "gateway/config.rs"] {
        source.push_str(&read(&workspace().join("crates/rda-proxy/src").join(file)));
    }
    for (path, text) in templates() {
        let mut rest = text.as_str();
        while let Some(found) = rest.find("RDA_PROXY_") {
            let end = rest[found..]
                .find(|character: char| !(character.is_ascii_uppercase() || character == '_'))
                .map_or(rest.len(), |end| found + end);
            let name = &rest[found..end];
            // A prefix such as `RDA_PROXY_REDIS_` in a comment is no variable.
            if !name.ends_with('_') {
                assert!(
                    source.contains(&format!("\"{name}\"")),
                    "{}: rda-proxy does not read `{name}`",
                    path.display()
                );
            }
            rest = &rest[end..];
        }
    }
}

#[test]
fn a_clustered_rest_proxy_shares_its_limits_and_rolls_without_surge() {
    let template = read(&chart().join("templates/rest-deployment.yaml"));
    for needed in [
        "RDA_PROXY_CLUSTER_SIZE",
        "RDA_PROXY_REDIS_UNAVAILABLE",
        "maxSurge: 0",
        "type: Recreate",
    ] {
        assert!(
            template.contains(needed),
            "rest-deployment.yaml: `{needed}`"
        );
    }
    // The cluster size is the replica count, the base of the fallback share.
    assert!(template.contains("value: {{ int .Values.restProxy.replicas | quote }}"));
    let values = read(&chart().join("values.yaml"));
    assert!(
        values.contains("redisUnavailable: local"),
        "the default policy"
    );
}

#[test]
fn values_show_the_opentelemetry_variables() {
    let values = read(&chart().join("values.yaml"));
    assert!(values.contains("deploy/otel/collector.yaml"));
    assert!(values.contains("OTEL_LOGS_EXPORTER=none"));
    for variable in [
        "OTEL_EXPORTER_OTLP_ENDPOINT",
        "OTEL_SERVICE_NAME",
        "OTEL_TRACES_SAMPLER",
    ] {
        // One example per component: bot, REST proxy, gateway proxy, workers.
        let examples = values.matches(&format!("- name: {variable}\n")).count();
        assert_eq!(examples, 4, "values.yaml: examples of `{variable}`");
    }
    // The variables the examples set are the ones the proxies read.
    let telemetry = read(&workspace().join("crates/rda-proxy/src/telemetry.rs"));
    for variable in [
        "OTEL_SERVICE_NAME",
        "OTEL_TRACES_SAMPLER",
        "OTEL_TRACES_SAMPLER_ARG",
        "OTEL_TRACES_EXPORTER",
        "OTEL_METRICS_EXPORTER",
        "OTEL_LOGS_EXPORTER",
    ] {
        assert!(telemetry.contains(&format!("\"{variable}\"")), "{variable}");
    }
}

#[test]
fn the_parsers_see_what_they_should() {
    let paths = key_paths("a:\n  b: 1\n  c:\n    - d: 2\n    - e\n  f: {}\ng: x # g\n");
    assert_eq!(
        paths.into_iter().collect::<Vec<_>>(),
        ["a", "a.b", "a.c", "a.f", "g"]
    );
    let read = values_read("{{ .Values.bot.image.tag }} {{ $.Values.shards.total | quote }}");
    assert_eq!(
        read.into_iter().collect::<Vec<_>>(),
        ["bot.image.tag", "shards.total"]
    );
    let found = actions(Path::new("x"), "a {{- if .x }} b {{ end -}}");
    assert_eq!(found, ["if .x", "end"]);
}

#[test]
fn pods_get_no_variables_for_the_services_around_them() {
    // Kubernetes names them after the Service, so one called `rda-..`
    // would add `RDA_..` variables to every pod.
    let production = workspace().join("crates/rda-cli/templates/production/statefulset.yaml.tmpl");
    let mut pods = 0;
    // Nor do they get a token for the Kubernetes API, which nothing calls.
    for (path, text) in templates()
        .into_iter()
        .chain([(production.clone(), read(&production))])
    {
        let containers = text.matches("\n      containers:\n").count();
        pods += containers;
        assert_eq!(
            text.matches("\n      enableServiceLinks: false\n").count(),
            containers,
            "{}",
            path.display()
        );
        assert_eq!(
            text.matches("\n      automountServiceAccountToken: false\n")
                .count(),
            containers,
            "{}",
            path.display()
        );
    }
    assert_eq!(pods, 5);
}

#[test]
fn a_bot_image_needs_its_own_tag() {
    for file in ["bot-statefulset.yaml", "workers-deployment.yaml"] {
        let text = read(&chart().join("templates").join(file));
        assert!(text.contains(r#"include "rda.botImage""#), "{file}");
    }
    let helpers = read(&chart().join("templates/_helpers.tpl"));
    assert!(helpers.contains("required"), "the tag is required");
}

#[test]
fn guide_pages_named_in_the_chart_exist() {
    for file in ["values.yaml", "Chart.yaml", "templates/NOTES.txt"] {
        let text = read(&chart().join(file));
        for part in text.split("docs/guide/").skip(1) {
            let page: String = part
                .chars()
                .take_while(|character| {
                    character.is_ascii_alphanumeric() || "-.".contains(*character)
                })
                .collect();
            let page = page.trim_end_matches('.');
            assert!(
                workspace().join("docs/guide").join(page).is_file(),
                "{file}: docs/guide/{page}"
            );
        }
    }
}

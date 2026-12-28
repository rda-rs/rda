//! Renders a [`Report`] as a human-readable text report or as JSON.
//!
//! # JSON shape
//!
//! `--format json` prints one JSON object on one line. Version 1 of the
//! shape is stable: fields may be added, but existing fields keep their
//! names, types and meaning. Optional fields are `null`, never left out.
//!
//! ```json
//! {
//!   "version": 1,
//!   "dir": "locales",
//!   "default_locale": "en-US",
//!   "strict": false,
//!   "passed": false,
//!   "summary": { "locales": 2, "files": 2, "keys": 7, "errors": 1, "warnings": 1 },
//!   "locales": [
//!     { "locale": "de", "files": 1, "keys": 3, "errors": 1, "warnings": 1 },
//!     { "locale": "en-US", "files": 1, "keys": 4, "errors": 0, "warnings": 0 }
//!   ],
//!   "findings": [
//!     {
//!       "severity": "error",
//!       "code": "unknown-key",
//!       "locale": "de",
//!       "file": "de/main.ftl",
//!       "line": 3,
//!       "key": "stale",
//!       "variable": null,
//!       "message": "`stale` is not in the default locale `en-US`, ..."
//!     }
//!   ]
//! }
//! ```
//!
//! - `severity` is `error` or `warning`.
//! - `code` is one of `missing-default-locale`, `unknown-locale`,
//!   `parse-error`, `duplicate-key`, `unknown-key`, `unknown-variable`,
//!   `missing-key` and `stray-file`.
//! - `locale` is `null` for problems of the whole folder; `file` is
//!   relative to `dir` with `/` separators; `line` counts from 1.
//! - `locales` lists only folders named after a Discord locale; findings
//!   for other folders carry the folder name as `locale`.

use std::fmt::Write as _;

use super::check::{Finding, Report, Severity};

/// The version of the JSON shape; raised only for a breaking change.
const JSON_VERSION: u32 = 1;

/// The report for people: one block per locale with its counts and
/// problems, problems of the whole folder first, and a summary line.
pub(crate) fn text(report: &Report) -> String {
    let mut out = String::new();
    let dir = report.dir.display().to_string();
    let _ = writeln!(
        out,
        "Checking {dir} (default locale {}{})",
        report.default_locale,
        if report.strict { ", strict" } else { "" }
    );
    let place = |finding: &Finding| match (&finding.file, finding.line) {
        (Some(file), Some(line)) => format!("{dir}/{file}:{line}: "),
        (Some(file), None) => format!("{dir}/{file}: "),
        _ => String::new(),
    };
    let write_findings = |out: &mut String, findings: &[&Finding]| {
        for finding in findings {
            let _ = writeln!(
                out,
                "  {}[{}] {}{}",
                finding.severity.as_str(),
                finding.code.as_str(),
                place(finding),
                finding.message
            );
        }
    };

    let general: Vec<&Finding> = for_locale(report, None).collect();
    if !general.is_empty() {
        let _ = writeln!(out, "\n{dir}");
        write_findings(&mut out, &general);
    }
    for (locale, files, keys) in groups(report) {
        let findings: Vec<&Finding> = for_locale(report, Some(&locale)).collect();
        let mut parts = Vec::new();
        if let Some((files, keys)) = files.zip(keys) {
            parts.push(plural(files, "file", "files"));
            parts.push(plural(keys, "key", "keys"));
        }
        if findings.is_empty() {
            parts.push("ok".to_owned());
        } else {
            let errors = count(&findings, Severity::Error);
            let warnings = count(&findings, Severity::Warning);
            parts.push(plural(errors, "error", "errors"));
            parts.push(plural(warnings, "warning", "warnings"));
        }
        let _ = writeln!(out, "\n{locale}: {}", parts.join(", "));
        write_findings(&mut out, &findings);
    }

    let errors = report.count(Severity::Error);
    let warnings = report.count(Severity::Warning);
    let verdict = if report.passed() { "passed" } else { "failed" };
    let _ = writeln!(
        out,
        "\n{verdict}: {}, {} in {}",
        plural(errors, "error", "errors"),
        plural(warnings, "warning", "warnings"),
        plural(report.locales.len(), "locale", "locales"),
    );
    if !report.strict && warnings > 0 && errors == 0 {
        let _ = writeln!(out, "(warnings fail the check with --strict)");
    }
    out
}

/// The report as one line of JSON; the shape is described in the module
/// documentation.
pub(crate) fn json(report: &Report) -> String {
    let mut out = String::new();
    let all: Vec<&Finding> = report.findings.iter().collect();
    let _ = write!(
        out,
        "{{\"version\":{JSON_VERSION},\"dir\":{},\"default_locale\":{},\"strict\":{},\
         \"passed\":{},\"summary\":{{\"locales\":{},\"files\":{},\"keys\":{},\"errors\":{},\
         \"warnings\":{}}},\"locales\":[",
        string(&report.dir.display().to_string()),
        string(&report.default_locale),
        report.strict,
        report.passed(),
        report.locales.len(),
        report.locales.iter().map(|l| l.files).sum::<usize>(),
        report.locales.iter().map(|l| l.keys).sum::<usize>(),
        count(&all, Severity::Error),
        count(&all, Severity::Warning),
    );
    for (index, summary) in report.locales.iter().enumerate() {
        let findings: Vec<&Finding> = for_locale(report, Some(&summary.locale)).collect();
        let _ = write!(
            out,
            "{}{{\"locale\":{},\"files\":{},\"keys\":{},\"errors\":{},\"warnings\":{}}}",
            if index == 0 { "" } else { "," },
            string(&summary.locale),
            summary.files,
            summary.keys,
            count(&findings, Severity::Error),
            count(&findings, Severity::Warning),
        );
    }
    out.push_str("],\"findings\":[");
    for (index, finding) in report.findings.iter().enumerate() {
        let _ = write!(
            out,
            "{}{{\"severity\":{},\"code\":{},\"locale\":{},\"file\":{},\"line\":{},\"key\":{},\
             \"variable\":{},\"message\":{}}}",
            if index == 0 { "" } else { "," },
            string(finding.severity.as_str()),
            string(finding.code.as_str()),
            optional(finding.locale.as_deref()),
            optional(finding.file.as_deref()),
            finding
                .line
                .map_or_else(|| "null".to_owned(), |line| line.to_string()),
            optional(finding.key.as_deref()),
            optional(finding.variable.as_deref()),
            string(&finding.message),
        );
    }
    out.push_str("]}\n");
    out
}

/// The findings of one locale, or of the whole folder for `None`.
fn for_locale<'a>(
    report: &'a Report,
    locale: Option<&'a str>,
) -> impl Iterator<Item = &'a Finding> {
    report
        .findings
        .iter()
        .filter(move |finding| finding.locale.as_deref() == locale)
}

/// Every locale block to print, in name order: the valid locales with
/// their file and key counts, and folders that only have findings.
fn groups(report: &Report) -> Vec<(String, Option<usize>, Option<usize>)> {
    let mut groups: Vec<(String, Option<usize>, Option<usize>)> = report
        .locales
        .iter()
        .map(|summary| {
            (
                summary.locale.clone(),
                Some(summary.files),
                Some(summary.keys),
            )
        })
        .collect();
    for finding in &report.findings {
        if let Some(locale) = &finding.locale
            && !groups.iter().any(|(known, _, _)| known == locale)
        {
            groups.push((locale.clone(), None, None));
        }
    }
    groups.sort();
    groups
}

fn count(findings: &[&Finding], severity: Severity) -> usize {
    findings
        .iter()
        .filter(|finding| finding.severity == severity)
        .count()
}

/// `1 file`, `2 files`.
fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

fn optional(value: Option<&str>) -> String {
    value.map_or_else(|| "null".to_owned(), string)
}

/// `value` as a JSON string literal.
fn string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::i18n::check::{Code, LocaleSummary};

    fn report() -> Report {
        Report {
            dir: PathBuf::from("locales"),
            default_locale: "en-US".to_owned(),
            strict: false,
            locales: vec![
                LocaleSummary {
                    locale: "de".to_owned(),
                    files: 1,
                    keys: 3,
                },
                LocaleSummary {
                    locale: "en-US".to_owned(),
                    files: 1,
                    keys: 4,
                },
            ],
            findings: vec![
                Finding {
                    severity: Severity::Error,
                    code: Code::UnknownKey,
                    locale: Some("de".to_owned()),
                    file: Some("de/main.ftl".to_owned()),
                    line: Some(3),
                    key: Some("stale".to_owned()),
                    variable: None,
                    message: "say \"why\"\tthen\\stop".to_owned(),
                },
                Finding {
                    severity: Severity::Warning,
                    code: Code::MissingKey,
                    locale: Some("de".to_owned()),
                    file: None,
                    line: None,
                    key: Some("bye".to_owned()),
                    variable: None,
                    message: "`bye` is not translated".to_owned(),
                },
            ],
        }
    }

    #[test]
    fn json_has_the_documented_shape() {
        assert_eq!(
            json(&report()),
            "{\"version\":1,\"dir\":\"locales\",\"default_locale\":\"en-US\",\"strict\":false,\
             \"passed\":false,\"summary\":{\"locales\":2,\"files\":2,\"keys\":7,\"errors\":1,\
             \"warnings\":1},\"locales\":[{\"locale\":\"de\",\"files\":1,\"keys\":3,\"errors\":1,\
             \"warnings\":1},{\"locale\":\"en-US\",\"files\":1,\"keys\":4,\"errors\":0,\
             \"warnings\":0}],\"findings\":[{\"severity\":\"error\",\"code\":\"unknown-key\",\
             \"locale\":\"de\",\"file\":\"de/main.ftl\",\"line\":3,\"key\":\"stale\",\
             \"variable\":null,\"message\":\"say \\\"why\\\"\\tthen\\\\stop\"},\
             {\"severity\":\"warning\",\"code\":\"missing-key\",\"locale\":\"de\",\"file\":null,\
             \"line\":null,\"key\":\"bye\",\"variable\":null,\
             \"message\":\"`bye` is not translated\"}]}\n"
        );
        assert_eq!(string("\u{1}"), "\"\\u0001\"");
    }

    #[test]
    fn text_groups_findings_by_locale_with_counts() {
        let text = text(&report());
        assert!(
            text.contains("\nde: 1 file, 3 keys, 1 error, 1 warning\n"),
            "{text}"
        );
        assert!(
            text.contains("  error[unknown-key] locales/de/main.ftl:3: say"),
            "{text}"
        );
        assert!(
            text.contains("  warning[missing-key] `bye` is not translated\n"),
            "{text}"
        );
        assert!(text.contains("\nen-US: 1 file, 4 keys, ok\n"), "{text}");
        assert!(
            text.ends_with("\nfailed: 1 error, 1 warning in 2 locales\n"),
            "{text}"
        );
    }
}

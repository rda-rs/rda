//! The checks behind `rda i18n check`, as a pure function from a locale
//! folder to a [`Report`]. Nothing here prints or exits; see
//! [`super::output`] for the rendering.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use fluent_bundle::FluentResource;

use super::scan::{Entry, scan};

/// Prefixes of keys whose default text is written in code, so they need
/// not exist in the default locale: command translations
/// (`cmd-roll-name`, `user-cmd-report-name`, ...) and RDA's own texts
/// (`rda-cooldown`, ...).
const CODE_DEFAULT_PREFIXES: [&str; 5] = ["cmd-", "user-cmd-", "msg-cmd-", "entry-cmd-", "rda-"];

/// Whether `key` has its default text in code; see
/// [`CODE_DEFAULT_PREFIXES`].
fn has_code_default(key: &str) -> bool {
    CODE_DEFAULT_PREFIXES
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

/// What to check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Options {
    /// The folder that holds one sub-folder per locale.
    pub(crate) dir: PathBuf,
    /// The locale every key must exist in; must be a Discord locale.
    pub(crate) default_locale: String,
    /// Whether what would be a warning, such as a missing translation, is an
    /// error.
    pub(crate) strict: bool,
}

/// How bad a finding is. Errors make the check fail; warnings only do so
/// with `--strict`, where they are raised to errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Severity {
    /// The translations are broken or will misbehave at run time.
    Error,
    /// A gap that the fallback chain covers at run time.
    Warning,
}

impl Severity {
    /// The stable lowercase name used in the text and JSON output.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
        }
    }
}

/// The kind of a finding. The names returned by [`Code::as_str`] are
/// part of the JSON output and stay stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Code {
    /// The default locale has no folder.
    MissingDefaultLocale,
    /// A folder is not named after a Discord locale; its files are not
    /// checked.
    UnknownLocale,
    /// A file is not valid Fluent (or not UTF-8).
    ParseError,
    /// A message or term is defined twice in one locale.
    DuplicateKey,
    /// A translation has a key that the default locale does not have.
    UnknownKey,
    /// A translation uses a variable that the default locale's message
    /// does not, so callers will not pass it.
    UnknownVariable,
    /// A locale lacks a key that the default locale (or, for command
    /// keys, another locale) has.
    MissingKey,
    /// A file lies next to the locale folders, where nothing reads it.
    StrayFile,
}

impl Code {
    /// The stable kebab-case name used in the text and JSON output.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::MissingDefaultLocale => "missing-default-locale",
            Self::UnknownLocale => "unknown-locale",
            Self::ParseError => "parse-error",
            Self::DuplicateKey => "duplicate-key",
            Self::UnknownKey => "unknown-key",
            Self::UnknownVariable => "unknown-variable",
            Self::MissingKey => "missing-key",
            Self::StrayFile => "stray-file",
        }
    }
}

/// One problem found in the translations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Finding {
    /// Whether the problem fails the check.
    pub(crate) severity: Severity,
    /// What kind of problem it is.
    pub(crate) code: Code,
    /// The locale folder it is about; `None` for problems of the whole
    /// folder, such as a missing default locale.
    pub(crate) locale: Option<String>,
    /// The file, relative to the checked folder with `/` separators
    /// (`de/main.ftl`), when the problem has a place.
    pub(crate) file: Option<String>,
    /// The 1-based line in [`file`](Self::file).
    pub(crate) line: Option<usize>,
    /// The message or term the problem is about.
    pub(crate) key: Option<String>,
    /// The variable, for [`Code::UnknownVariable`].
    pub(crate) variable: Option<String>,
    /// A sentence that says what is wrong and what to do.
    pub(crate) message: String,
}

/// The counts for one valid locale folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LocaleSummary {
    /// The locale tag (the folder name).
    pub(crate) locale: String,
    /// The number of `.ftl` files in the folder.
    pub(crate) files: usize,
    /// The number of distinct messages (terms not counted).
    pub(crate) keys: usize,
}

/// The result of a check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Report {
    /// The checked folder, as given.
    pub(crate) dir: PathBuf,
    /// The default locale it was checked against.
    pub(crate) default_locale: String,
    /// Whether missing translations count as errors.
    pub(crate) strict: bool,
    /// Every valid locale folder, in tag order.
    pub(crate) locales: Vec<LocaleSummary>,
    /// Every problem, sorted by locale, file and line; problems of the
    /// whole folder come first.
    pub(crate) findings: Vec<Finding>,
}

impl Report {
    /// The number of findings with `severity`.
    pub(crate) fn count(&self, severity: Severity) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.severity == severity)
            .count()
    }

    /// Whether the check passed: no errors (warnings are fine).
    pub(crate) fn passed(&self) -> bool {
        self.count(Severity::Error) == 0
    }
}

/// Why the folder could not be checked at all.
#[derive(Debug)]
pub(crate) enum CheckError {
    /// `default_locale` is not a Discord locale.
    UnknownDefault(String),
    /// A folder or file could not be read.
    Io {
        /// What could not be read.
        path: PathBuf,
        /// The reason from the operating system.
        source: std::io::Error,
    },
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownDefault(locale) => write!(
                f,
                "the default locale `{locale}` is not a Discord locale; use a tag such as \
                 `en-US`, `en-GB` or `de`"
            ),
            Self::Io { path, source } => write!(f, "cannot read `{}`: {source}", path.display()),
        }
    }
}

/// The entries of one valid locale folder, file by file.
struct Locale {
    tag: String,
    /// `(path relative to the checked folder, entries)` per file.
    files: Vec<(String, Vec<Entry>)>,
}

impl Locale {
    /// The first definition of every message (terms left out), by key.
    fn messages(&self) -> BTreeMap<&str, (&str, &Entry)> {
        let mut messages = BTreeMap::new();
        for (file, entries) in &self.files {
            for entry in entries.iter().filter(|entry| !entry.is_term()) {
                messages
                    .entry(entry.key.as_str())
                    .or_insert((file.as_str(), entry));
            }
        }
        messages
    }
}

/// Checks the locale folder described by `options`.
///
/// Files that are not `.ftl` are ignored. An `.ftl` file directly in the
/// folder is a finding: the bot does not load it.
///
/// # Errors
///
/// [`CheckError::UnknownDefault`] when the default locale is not a
/// Discord locale, and [`CheckError::Io`] when the folder or a file in it
/// cannot be read. A file that is not UTF-8 is a finding, not an error.
pub(crate) fn check(options: &Options) -> Result<Report, CheckError> {
    let default = options.default_locale.as_str();
    if !rda_model::user::Locale::from(default).is_supported() {
        return Err(CheckError::UnknownDefault(default.to_owned()));
    }
    let mut findings = Vec::new();
    let mut locales = Vec::new();
    for folder in sorted_entries(&options.dir)? {
        let tag = folder
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !folder.is_dir() {
            if folder
                .extension()
                .is_some_and(|extension| extension == "ftl")
            {
                findings.push(Finding {
                    file: Some(tag),
                    message: "the bot does not read this file; move it into a folder named after \
                              its locale, such as `de/main.ftl`"
                        .to_owned(),
                    ..finding(gap_severity(options.strict), Code::StrayFile, None)
                });
            }
            continue;
        }
        if !rda_model::user::Locale::from(tag.as_str()).is_supported() {
            findings.push(Finding {
                message: format!(
                    "the folder `{tag}` is not named after a Discord locale, so loading the \
                     translations fails; rename it to a tag such as `de`, `es-ES` or `pt-BR`"
                ),
                ..finding(Severity::Error, Code::UnknownLocale, Some(&tag))
            });
            continue;
        }
        locales.push(read_locale(&folder, tag, &mut findings)?);
    }
    for locale in &locales {
        check_duplicates(locale, &mut findings);
    }
    match locales.iter().find(|locale| locale.tag == default) {
        Some(reference) => compare(reference, &locales, options.strict, &mut findings),
        None => findings.push(Finding {
            message: format!(
                "there is no `{default}` folder for the default locale; create it with every \
                 key, or pass `--default` with the locale the texts are written in"
            ),
            ..finding(Severity::Error, Code::MissingDefaultLocale, None)
        }),
    }
    // Problems of the whole folder first; inside a locale, problems with a
    // place come before missing translations.
    findings.sort_by(|a, b| {
        let key = |f: &Finding| {
            (
                f.locale.clone(),
                f.file.is_none(),
                f.file.clone(),
                f.line,
                f.code,
                f.key.clone(),
                f.variable.clone(),
            )
        };
        key(a).cmp(&key(b))
    });
    Ok(Report {
        dir: options.dir.clone(),
        default_locale: default.to_owned(),
        strict: options.strict,
        locales: locales
            .iter()
            .map(|locale| LocaleSummary {
                locale: locale.tag.clone(),
                files: locale.files.len(),
                keys: locale.messages().len(),
            })
            .collect(),
        findings,
    })
}

/// How bad a gap is that the bot runs with: with `--strict` an error.
fn gap_severity(strict: bool) -> Severity {
    if strict {
        Severity::Error
    } else {
        Severity::Warning
    }
}

/// A finding with only its kind and locale filled in.
fn finding(severity: Severity, code: Code, locale: Option<&str>) -> Finding {
    Finding {
        severity,
        code,
        locale: locale.map(str::to_owned),
        file: None,
        line: None,
        key: None,
        variable: None,
        message: String::new(),
    }
}

/// Reads and scans every `.ftl` file of a locale folder, reporting parse
/// errors as it goes.
fn read_locale(
    folder: &Path,
    tag: String,
    findings: &mut Vec<Finding>,
) -> Result<Locale, CheckError> {
    let mut files = Vec::new();
    for path in sorted_entries(folder)? {
        if !path.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("ftl") {
            continue;
        }
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let file = format!("{tag}/{name}");
        let bytes = std::fs::read(&path).map_err(|source| CheckError::Io {
            path: path.clone(),
            source,
        })?;
        let Ok(source) = String::from_utf8(bytes) else {
            findings.push(Finding {
                file: Some(file.clone()),
                message: "the file is not valid UTF-8; save it as UTF-8".to_owned(),
                ..finding(Severity::Error, Code::ParseError, Some(&tag))
            });
            files.push((file, Vec::new()));
            continue;
        };
        let mut entries = scan(&source);
        if let Err((_, errors)) = FluentResource::try_new(source.clone()) {
            for error in &errors {
                findings.push(Finding {
                    file: Some(file.clone()),
                    line: Some(line_of(&source, error.pos.start)),
                    message: format!("invalid Fluent: {error}"),
                    ..finding(Severity::Error, Code::ParseError, Some(&tag))
                });
            }
            // The parser skips a broken entry, so the bot never sees it;
            // drop it here too instead of reporting it again.
            entries.retain(|entry| {
                !errors.iter().any(|error| {
                    error
                        .slice
                        .as_ref()
                        .is_some_and(|junk| junk.contains(&entry.offset))
                })
            });
        }
        files.push((file, entries));
    }
    Ok(Locale { tag, files })
}

/// Reports every message or term defined more than once in a locale; the
/// bot refuses to load such a locale.
fn check_duplicates(locale: &Locale, findings: &mut Vec<Finding>) {
    let mut seen: BTreeMap<&str, (&str, usize)> = BTreeMap::new();
    for (file, entries) in &locale.files {
        for entry in entries {
            if let Some((first_file, first_line)) = seen.get(entry.key.as_str()) {
                findings.push(Finding {
                    file: Some(file.clone()),
                    line: Some(entry.line),
                    key: Some(entry.key.clone()),
                    message: format!(
                        "`{}` is already defined at {first_file}:{first_line}; keep one of them",
                        entry.key
                    ),
                    ..finding(Severity::Error, Code::DuplicateKey, Some(&locale.tag))
                });
            } else {
                seen.insert(&entry.key, (file, entry.line));
            }
        }
    }
}

/// Compares every locale with the default one: unknown keys and
/// variables, and missing translations.
fn compare(reference: &Locale, locales: &[Locale], strict: bool, findings: &mut Vec<Finding>) {
    let default = reference.messages();
    // Command and RDA keys need not be in the default locale, so such a
    // key that any locale translates is expected in every translation.
    let mut expected = default.clone();
    for locale in locales {
        for (key, place) in locale.messages() {
            if has_code_default(key) {
                expected.entry(key).or_insert(place);
            }
        }
    }
    let missing_severity = gap_severity(strict);
    for locale in locales.iter().filter(|locale| locale.tag != reference.tag) {
        let tag = Some(locale.tag.as_str());
        let messages = locale.messages();
        for (key, (file, entry)) in &messages {
            let at = |code| Finding {
                file: Some((*file).to_owned()),
                line: Some(entry.line),
                key: Some((*key).to_owned()),
                ..finding(Severity::Error, code, tag)
            };
            let Some((_, known)) = default.get(key) else {
                if !has_code_default(key) {
                    findings.push(Finding {
                        message: format!(
                            "`{key}` is not in the default locale `{}`, so no code can use it; \
                             add it there or delete it here",
                            reference.tag
                        ),
                        ..at(Code::UnknownKey)
                    });
                }
                continue;
            };
            for variable in &entry.variables {
                if !known.variables.contains(variable) {
                    findings.push(Finding {
                        variable: Some(variable.clone()),
                        message: format!(
                            "`{key}` uses `${variable}`, which the `{}` text does not, so \
                             callers do not pass it; use it in the default text too or remove it",
                            reference.tag
                        ),
                        ..at(Code::UnknownVariable)
                    });
                }
            }
        }
        for (key, (file, entry)) in &expected {
            if !messages.contains_key(key) {
                findings.push(Finding {
                    key: Some((*key).to_owned()),
                    message: format!(
                        "`{key}` is not translated (defined at {file}:{}); the fallback text \
                         is shown instead",
                        entry.line
                    ),
                    ..finding(missing_severity, Code::MissingKey, tag)
                });
            }
        }
    }
}

/// The 1-based line of the byte `offset` in `source`.
fn line_of(source: &str, offset: usize) -> usize {
    let end = offset.min(source.len());
    source.as_bytes()[..end]
        .iter()
        .filter(|&&byte| byte == b'\n')
        .count()
        + 1
}

/// The entries of `dir`, sorted by name so the report is stable.
fn sorted_entries(dir: &Path) -> Result<Vec<PathBuf>, CheckError> {
    let io = |source| CheckError::Io {
        path: dir.to_owned(),
        source,
    };
    let mut entries = std::fs::read_dir(dir)
        .map_err(io)?
        .map(|entry| entry.map(|entry| entry.path()).map_err(io))
        .collect::<Result<Vec<_>, _>>()?;
    entries.sort();
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name)
    }

    fn run(name: &str, strict: bool) -> Report {
        check(&Options {
            dir: fixture(name),
            default_locale: "en-US".to_owned(),
            strict,
        })
        .unwrap()
    }

    fn codes(report: &Report) -> Vec<(Severity, Code, Option<&str>, Option<&str>)> {
        report
            .findings
            .iter()
            .map(|finding| {
                (
                    finding.severity,
                    finding.code,
                    finding.locale.as_deref(),
                    finding.key.as_deref(),
                )
            })
            .collect()
    }

    #[test]
    fn clean_folder_passes_with_counts() {
        let report = run("clean", false);
        assert_eq!(report.findings, []);
        assert!(report.passed());
        assert_eq!(
            report.locales,
            [
                LocaleSummary {
                    locale: "de".to_owned(),
                    files: 1,
                    keys: 5,
                },
                LocaleSummary {
                    locale: "en-US".to_owned(),
                    files: 2,
                    keys: 5,
                },
            ]
        );
    }

    #[test]
    fn broken_folder_reports_every_kind_of_problem() {
        let report = run("broken", false);
        use Code::*;
        use Severity::*;
        assert_eq!(
            codes(&report),
            [
                (Error, UnknownVariable, Some("de"), Some("rolled")),
                (Error, UnknownKey, Some("de"), Some("stale")),
                (Error, DuplicateKey, Some("de"), Some("hello")),
                (Warning, MissingKey, Some("de"), Some("bye")),
                (Error, ParseError, Some("fr"), None),
                (Warning, MissingKey, Some("fr"), Some("cmd-roll-name")),
                (
                    Warning,
                    MissingKey,
                    Some("fr"),
                    Some("cmd-roll-opt-sides-desc")
                ),
                (Warning, MissingKey, Some("fr"), Some("rolled")),
                (Error, UnknownLocale, Some("german"), None),
            ]
        );
        let parse = &report.findings[4];
        assert_eq!(parse.file.as_deref(), Some("fr/main.ftl"));
        assert_eq!(parse.line, Some(2));
        let duplicate = &report.findings[2];
        assert_eq!(duplicate.file.as_deref(), Some("de/main.ftl"));
        assert_eq!(duplicate.line, Some(5));
        assert!(duplicate.message.contains("de/main.ftl:1"), "{duplicate:?}");
        assert_eq!(report.findings[0].variable.as_deref(), Some("sides"));
        assert_eq!(report.findings[0].line, Some(2));
        assert_eq!(report.count(Severity::Error), 5);
        assert_eq!(report.count(Severity::Warning), 4);
        assert!(!report.passed());
    }

    #[test]
    fn strict_mode_turns_missing_translations_into_errors() {
        let report = run("broken", true);
        assert_eq!(report.count(Severity::Warning), 0);
        assert_eq!(report.count(Severity::Error), 9);
    }

    #[test]
    fn missing_default_locale_and_bad_default() {
        let report = check(&Options {
            dir: fixture("clean"),
            default_locale: "fr".to_owned(),
            strict: false,
        })
        .unwrap();
        assert_eq!(
            codes(&report),
            [(Severity::Error, Code::MissingDefaultLocale, None, None)]
        );
        let error = check(&Options {
            dir: fixture("clean"),
            default_locale: "english".to_owned(),
            strict: false,
        })
        .unwrap_err();
        assert!(matches!(error, CheckError::UnknownDefault(_)), "{error}");
        let error = check(&Options {
            dir: fixture("does-not-exist"),
            default_locale: "en-US".to_owned(),
            strict: false,
        })
        .unwrap_err();
        assert!(matches!(error, CheckError::Io { .. }), "{error}");
    }

    #[test]
    fn line_numbers_count_from_one() {
        assert_eq!(line_of("a\nb\nc", 0), 1);
        assert_eq!(line_of("a\nb\nc", 2), 2);
        assert_eq!(line_of("a\nb\nc", 99), 3);
    }
}

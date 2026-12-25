use serde_json::json;

use super::*;

fn parse_args(args: &[&str]) -> Result<Option<Options>, String> {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    parse(&args)
}

fn request(args: &[&str]) -> Vec<(String, String)> {
    let options = parse_args(args).unwrap().unwrap();
    options.request.into_iter().collect()
}

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut pairs: Vec<_> = pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .chain([("format".to_owned(), "1".to_owned())])
        .collect();
    pairs.sort();
    pairs
}

#[test]
fn commands_become_requests() {
    assert_eq!(request(&["stats"]), pairs(&[("op", "stats")]));
    assert_eq!(
        request(&["ls", "--queue", "mail", "--state", "due", "--limit", "5"]),
        pairs(&[
            ("op", "list"),
            ("queue", "mail"),
            ("state", "due"),
            ("limit", "5")
        ])
    );
    assert_eq!(
        request(&["dead", "--name=remind", "--after", "40"]),
        pairs(&[
            ("op", "dead"),
            ("name", "remind"),
            ("after", "40"),
            ("limit", "50")
        ])
    );
    assert_eq!(
        request(&["progress"]),
        pairs(&[("op", "list"), ("limit", "50"), ("view", "progress")])
    );
    assert_eq!(
        request(&["inspect", "12"]),
        pairs(&[("op", "inspect"), ("id", "12")])
    );
    assert_eq!(
        request(&["retry", "12", "--shards", "4"]),
        pairs(&[("op", "retry"), ("id", "12"), ("shards", "4")])
    );
    assert_eq!(
        request(&["retry", "12", "--from-start"]),
        pairs(&[("op", "retry"), ("id", "12"), ("from_start", "1")])
    );
    assert_eq!(
        request(&["retry", "--all", "--name", "remind"]),
        pairs(&[("op", "retry_all"), ("name", "remind")])
    );
    assert_eq!(
        request(&["retry", "--all", "--newer-than", "2h"]),
        pairs(&[("op", "retry_all"), ("died_within_secs", "7200")])
    );
    assert_eq!(
        request(&["cancel", "3"]),
        pairs(&[("op", "cancel"), ("id", "3")])
    );
    assert_eq!(
        request(&["delete", "3"]),
        pairs(&[("op", "delete"), ("id", "3")])
    );
    assert_eq!(
        request(&["purge", "--older-than", "7d"]),
        pairs(&[("op", "purge"), ("older_than_secs", "604800")])
    );
    assert!(parse_args(&["--help"]).unwrap().is_none());

    let options = parse_args(&["stats", "--json", "--exec", "bot.exe", "--release"])
        .unwrap()
        .unwrap();
    assert!(options.json);
    assert_eq!(options.exec, Some(PathBuf::from("bot.exe")));
    assert!(options.target.release);
}

#[test]
fn wrong_command_lines_are_explained() {
    for (args, message) in [
        (&[][..], "missing the jobs command"),
        (&["launch"][..], "unknown jobs command `launch`"),
        (&["inspect"][..], "needs a job ID"),
        (
            &["cancel", "x"][..],
            "the job ID: `x` is not a whole number",
        ),
        (&["stats", "extra"][..], "unexpected argument `extra`"),
        (
            &["stats", "--state", "due"][..],
            "`stats` does not take --state",
        ),
        (&["cancel", "1", "--name", "x"][..], "does not take --name"),
        (&["dead", "--all"][..], "does not take --all"),
        (
            &["purge", "--older-than", "1d", "--newer-than", "1h"][..],
            "`purge` does not take --newer-than",
        ),
        (
            &["ls", "--state", "dead"][..],
            "not scheduled, due or running",
        ),
        (&["ls", "--limit", "0"][..], "give 1 to 1000"),
        (&["purge"][..], "needs --older-than"),
        (&["purge", "--older-than", "7w"][..], "not an age"),
        (&["purge", "--older-than", "d"][..], "not a whole number"),
        (&["ls", "--color"][..], "--color"),
    ] {
        let error = parse_args(args).unwrap_err();
        assert!(error.contains(message), "{args:?}: {error}");
    }
}

#[test]
fn ages_have_units() {
    assert_eq!(age_secs("--older-than", "90s").unwrap(), 90);
    assert_eq!(age_secs("--older-than", "30m").unwrap(), 1800);
    assert_eq!(age_secs("--older-than", "12h").unwrap(), 43_200);
    assert_eq!(age_secs("--older-than", "0d").unwrap(), 0);
    assert!(age_secs("--older-than", "12").is_err());
    assert!(age_secs("--older-than", "99999999999999999999d").is_err());
    assert!(
        age_secs("--older-than", "999999999999999999d")
            .unwrap_err()
            .contains("too large")
    );
}

#[test]
fn answers_are_checked_for_their_format() {
    assert!(parse_response(r#"{"format":1,"ok":true,"result":{}}"#).is_ok());
    assert!(parse_response("{").unwrap_err().contains("not valid JSON"));
    assert!(
        parse_response(r#"{"format":2}"#)
            .unwrap_err()
            .contains("format 2")
    );
    assert!(parse_response("{}").unwrap_err().contains("no `format`"));
    assert!(not_answered(Path::new("bot"), true, "jobs").contains("exited without answering"));
    assert!(not_answered(Path::new("bot"), false, "jobs").contains("within 60s"));
}

/// Shows `response` for `args`; returns the exit code and the output.
fn shown(args: &[&str], response: &Value) -> (u8, String, String) {
    let options = parse_args(args).unwrap().unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = show(
        &options,
        response,
        &mut Streams {
            out: &mut out,
            err: &mut err,
        },
    );
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

fn ok(result: Value) -> Value {
    json!({"format": 1, "ok": true, "result": result})
}

#[test]
fn stats_are_a_table() {
    let response = ok(json!({
        "queues": [
            {"queue": "default", "scheduled": 2, "due": 1, "running": 0, "dead": 3,
             "oldest_due_lag_ms": 65_000},
            {"queue": "mail", "scheduled": 0, "due": 0, "running": 1, "dead": 0,
             "oldest_due_lag_ms": null}
        ],
        "total": {"scheduled": 2, "due": 1, "running": 1, "dead": 3, "oldest_due_lag_ms": 65_000},
        "shard_affine": true,
        "shards": 0
    }));
    let (code, out, _) = shown(&["stats"], &response);
    assert_eq!(code, EXIT_OK);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(
        lines[0],
        "QUEUE    SCHEDULED  DUE  RUNNING  DEAD  OLDEST DUE"
    );
    assert_eq!(lines[1], "default  2          1    0        3     1m 5s");
    assert_eq!(lines[2], "mail     0          0    1        0     -");
    assert_eq!(lines[3], "(all)    2          1    1        3     1m 5s");
    assert!(lines[4].contains("--shards"));

    let (_, json_out, _) = shown(&["stats", "--json"], &response);
    let parsed: Value = serde_json::from_str(&json_out).unwrap();
    assert_eq!(parsed["queues"][1]["queue"], "mail");
}

#[test]
fn listings_show_jobs_progress_and_paging() {
    let response = ok(json!({
        "jobs": [
            {"id": 7, "name": "remind", "state": "due", "attempt": 1, "priority": "normal",
             "due_at_ms": 1_800_000_000_000_i64, "progress": null},
            {"id": 9, "name": null, "state": "running", "attempt": 0, "priority": "bulk",
             "due_at_ms": 1_800_000_000_000_i64, "progress": {"done": 250, "total": 1000}}
        ],
        "next": 9
    }));
    let (code, out, _) = shown(&["ls"], &response);
    assert_eq!(code, EXIT_OK);
    assert!(out.contains("7   remind"), "{out}");
    assert!(out.contains("2027-01-15T08:00:00.000+00:00"), "{out}");
    assert!(out.contains("(unreadable)"), "{out}");
    assert!(out.contains("250/1000 (25%)"), "{out}");
    assert!(
        out.ends_with("more: pass --after 9 for the next page\n"),
        "{out}"
    );

    let (_, out, _) = shown(&["progress"], &response);
    assert!(!out.contains("remind"), "{out}");
    assert!(out.contains("250/1000 (25%)"), "{out}");
    let none = ok(json!({"jobs": [], "next": null}));
    let (_, out, _) = shown(&["progress"], &none);
    assert_eq!(out, "no bulk job with progress on this page\n");
}

#[test]
fn dead_jobs_and_one_job_in_detail() {
    let dead = json!({
        "id": 4, "name": "remind", "version": 1, "payload": "{\"user\":1}", "attempt": 5,
        "reason": "attempts_exhausted", "died_at_ms": 1_800_000_000_000_i64,
        "errors": [{"attempt": 5, "at_ms": 1_800_000_000_000_i64,
                    "message": "HTTP 500\nfrom Discord"}]
    });
    let (_, out, _) = shown(&["dead"], &ok(json!({"jobs": [dead], "next": null})));
    assert!(out.contains("attempts_exhausted"), "{out}");
    assert!(out.lines().nth(1).unwrap().ends_with("HTTP 500"), "{out}");

    let (code, out, _) = shown(&["inspect", "4"], &ok(json!({"job": null, "dead": dead})));
    assert_eq!(code, EXIT_OK);
    assert!(
        out.contains("state       dead (attempts_exhausted)"),
        "{out}"
    );
    assert!(out.contains("\"user\": 1"), "{out}");
    assert!(
        out.contains("attempt 5 at 2027-01-15T08:00:00.000+00:00: HTTP 500"),
        "{out}"
    );

    let (_, out, _) = shown(&["dead"], &ok(json!({"jobs": [], "next": null})));
    assert_eq!(out, "no dead jobs on this page\n");

    let (code, out, _) = shown(&["inspect", "5"], &ok(json!({"job": null, "dead": null})));
    assert_eq!((code, out.as_str()), (EXIT_FAILED, "no job with this ID\n"));
}

#[test]
fn changes_report_what_happened() {
    for (args, result, code, text) in [
        (
            &["retry", "1"][..],
            json!({"retried": true}),
            EXIT_OK,
            "put back",
        ),
        (
            &["retry", "1"][..],
            json!({"retried": false, "held_by": 8}),
            EXIT_FAILED,
            "job 8 holds its unique key",
        ),
        (
            &["retry", "1"][..],
            json!({"retried": false}),
            EXIT_FAILED,
            "no dead job",
        ),
        (
            &["retry", "--all"][..],
            json!({"retried": 3}),
            EXIT_OK,
            "3 dead jobs put back",
        ),
        (
            &["cancel", "1"][..],
            json!({"cancelled": true}),
            EXIT_OK,
            "cancelled",
        ),
        (
            &["cancel", "1"][..],
            json!({"cancelled": false}),
            EXIT_FAILED,
            "not cancelled",
        ),
        (
            &["delete", "1"][..],
            json!({"deleted": true}),
            EXIT_OK,
            "deleted",
        ),
        (
            &["delete", "1"][..],
            json!({"deleted": false}),
            EXIT_FAILED,
            "not deleted",
        ),
        (
            &["purge", "--older-than", "1d"][..],
            json!({"purged": 2}),
            EXIT_OK,
            "2 dead jobs deleted",
        ),
    ] {
        let (got, out, _) = shown(args, &ok(result));
        assert_eq!(got, code, "{args:?}");
        assert!(out.contains(text), "{args:?}: {out}");
    }
}

#[test]
fn errors_from_the_bot_fail() {
    let response = json!({"format": 1, "ok": false, "error": "the store is unreachable"});
    let (code, out, err) = shown(&["stats"], &response);
    assert_eq!(code, EXIT_FAILED);
    assert!(out.is_empty());
    assert_eq!(err, "error: the bot reported: the store is unreachable\n");
}

#[test]
fn a_binary_that_cannot_run_is_a_setup_error() {
    let options = parse_args(&["stats", "--exec", "no-such-bot-binary"])
        .unwrap()
        .unwrap();
    let bot = Bot {
        exec: options.exec.as_deref(),
        target: &options.target,
        tool: "jobs",
    };
    let error = ask(&bot, &options.request, &[]).unwrap_err();
    assert!(error.contains("cannot run no-such-bot-binary"), "{error}");
}

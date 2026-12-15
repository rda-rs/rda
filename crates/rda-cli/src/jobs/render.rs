//! The text output of `rda jobs`: tables for listings and counts, a
//! detailed view for one job, a line for a change.

use std::fmt::Write as _;

use rda_model::timestamp::Timestamp;
use serde_json::Value;

/// Renders the `result` of operation `op`. `progress` shows a listing as
/// bulk progress. Returns the text and whether the job asked for was
/// found (or the change was made).
pub(super) fn render(op: &str, progress: bool, result: &Value) -> (String, bool) {
    let mut out = String::new();
    let found = match op {
        "stats" => {
            stats(&mut out, result);
            true
        }
        "list" if progress => {
            progress_table(&mut out, result);
            true
        }
        "list" => {
            queued_table(&mut out, result);
            true
        }
        "dead" => {
            dead_table(&mut out, result);
            true
        }
        "inspect" => inspect(&mut out, result),
        "retry" => {
            let retried = result["retried"] == true;
            let line = match result["held_by"].as_u64() {
                _ if retried => "put back on its queue".to_owned(),
                Some(other) => {
                    format!("not retried: job {other} holds its unique key now; it stays dead")
                }
                None => "not retried: there is no dead job with this ID".to_owned(),
            };
            let _ = writeln!(out, "{line}");
            retried
        }
        "retry_all" => {
            let _ = writeln!(out, "{} dead jobs put back", int(&result["retried"]));
            true
        }
        "cancel" => {
            let cancelled = result["cancelled"] == true;
            let _ = writeln!(
                out,
                "{}",
                if cancelled {
                    "cancelled"
                } else {
                    "not cancelled: there is no waiting or running job with this ID"
                }
            );
            cancelled
        }
        "delete" => {
            let deleted = result["deleted"] == true;
            let _ = writeln!(
                out,
                "{}",
                if deleted {
                    "deleted"
                } else {
                    "not deleted: there is no dead job with this ID"
                }
            );
            deleted
        }
        "purge" => {
            let _ = writeln!(out, "{} dead jobs deleted", int(&result["purged"]));
            true
        }
        _ => {
            let _ = writeln!(out, "{result}");
            true
        }
    };
    (out, found)
}

fn stats(out: &mut String, result: &Value) {
    let mut rows = vec![row(&[
        "QUEUE",
        "SCHEDULED",
        "DUE",
        "RUNNING",
        "DEAD",
        "OLDEST DUE",
    ])];
    let empty = Vec::new();
    for queue in result["queues"].as_array().unwrap_or(&empty) {
        rows.push(stats_row(text(&queue["queue"]), queue));
    }
    if result["total"].is_object() {
        rows.push(stats_row("(all)".to_owned(), &result["total"]));
    }
    table(out, &rows);
    if result["shard_affine"] == true && result["shards"] == 0 {
        let _ = writeln!(
            out,
            "note: the jobs are shard-affine; pass --shards <N> to count the shard queues too"
        );
    }
}

fn stats_row(name: String, stats: &Value) -> Vec<String> {
    vec![
        name,
        int(&stats["scheduled"]),
        int(&stats["due"]),
        int(&stats["running"]),
        int(&stats["dead"]),
        stats["oldest_due_lag_ms"]
            .as_u64()
            .map_or_else(|| "-".to_owned(), lag),
    ]
}

fn queued_table(out: &mut String, result: &Value) {
    let mut rows = vec![row(&[
        "ID", "NAME", "STATE", "ATTEMPT", "PRIORITY", "DUE AT", "PROGRESS",
    ])];
    for job in jobs(result) {
        rows.push(vec![
            int(&job["id"]),
            name(job),
            text(&job["state"]),
            int(&job["attempt"]),
            text(&job["priority"]),
            time(&job["due_at_ms"]),
            progress(&job["progress"]),
        ]);
    }
    table_or(out, &rows, "no jobs on this page");
    next(out, result);
}

fn progress_table(out: &mut String, result: &Value) {
    let mut rows = vec![row(&["ID", "NAME", "STATE", "PROGRESS"])];
    for job in jobs(result).filter(|job| job["progress"].is_object()) {
        rows.push(vec![
            int(&job["id"]),
            name(job),
            text(&job["state"]),
            progress(&job["progress"]),
        ]);
    }
    table_or(out, &rows, "no bulk job with progress on this page");
    next(out, result);
}

fn dead_table(out: &mut String, result: &Value) {
    let mut rows = vec![row(&[
        "ID",
        "NAME",
        "REASON",
        "ATTEMPTS",
        "DIED AT",
        "LAST ERROR",
    ])];
    for job in jobs(result) {
        let last = job["errors"]
            .as_array()
            .and_then(|errors| errors.last())
            .map_or_else(String::new, |error| one_line(&text(&error["message"])));
        rows.push(vec![
            int(&job["id"]),
            name(job),
            text(&job["reason"]),
            int(&job["attempt"]),
            time(&job["died_at_ms"]),
            last,
        ]);
    }
    table_or(out, &rows, "no dead jobs on this page");
    next(out, result);
}

/// The detailed view of one job; `false` when there is none.
fn inspect(out: &mut String, result: &Value) -> bool {
    let (job, dead) = (&result["job"], &result["dead"]);
    let job = if job.is_object() {
        job
    } else if dead.is_object() {
        dead
    } else {
        let _ = writeln!(out, "no job with this ID");
        return false;
    };
    let field = |out: &mut String, label: &str, value: String| {
        let _ = writeln!(out, "{label:<11} {value}");
    };
    field(out, "id", int(&job["id"]));
    field(out, "name", name(job));
    field(out, "version", int(&job["version"]));
    if dead.is_object() {
        field(out, "state", format!("dead ({})", text(&job["reason"])));
        field(out, "died at", time(&job["died_at_ms"]));
    } else {
        field(out, "state", text(&job["state"]));
        field(out, "due at", time(&job["due_at_ms"]));
        field(out, "priority", text(&job["priority"]));
        if job["progress"].is_object() {
            field(out, "progress", progress(&job["progress"]));
        }
    }
    field(out, "attempts", int(&job["attempt"]));
    field(out, "payload", pretty(&job["payload"]));
    if job["checkpoint"].is_string() {
        field(out, "checkpoint", pretty(&job["checkpoint"]));
    }
    let errors = job["errors"].as_array().map_or(&[][..], Vec::as_slice);
    if !errors.is_empty() {
        let _ = writeln!(out, "errors:");
        for error in errors {
            let _ = writeln!(
                out,
                "  attempt {} at {}: {}",
                int(&error["attempt"]),
                time(&error["at_ms"]),
                text(&error["message"])
            );
        }
    }
    true
}

fn jobs(result: &Value) -> impl Iterator<Item = &Value> {
    result["jobs"].as_array().into_iter().flatten()
}

fn next(out: &mut String, result: &Value) {
    if let Some(next) = result["next"].as_u64() {
        let _ = writeln!(out, "more: pass --after {next} for the next page");
    }
}

fn row(cells: &[&str]) -> Vec<String> {
    cells.iter().map(|cell| (*cell).to_owned()).collect()
}

/// Writes `rows` as a table, or `empty` when there is only the header.
fn table_or(out: &mut String, rows: &[Vec<String>], empty: &str) {
    if rows.len() > 1 {
        table(out, rows);
    } else {
        let _ = writeln!(out, "{empty}");
    }
}

/// Writes `rows` with aligned columns; the last column is not padded.
fn table(out: &mut String, rows: &[Vec<String>]) {
    let columns = rows.first().map_or(0, Vec::len);
    let widths: Vec<usize> = (0..columns)
        .map(|column| {
            rows.iter()
                .map(|row| row.get(column).map_or(0, |cell| cell.chars().count()))
                .max()
                .unwrap_or(0)
        })
        .collect();
    for row in rows {
        let mut line = String::new();
        for (column, cell) in row.iter().enumerate() {
            if column + 1 == row.len() {
                line.push_str(cell);
            } else {
                let _ = write!(line, "{cell:<width$}  ", width = widths[column]);
            }
        }
        let _ = writeln!(out, "{}", line.trim_end());
    }
}

fn name(job: &Value) -> String {
    job["name"]
        .as_str()
        .map_or_else(|| "(unreadable)".to_owned(), str::to_owned)
}

fn text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

fn int(value: &Value) -> String {
    value
        .as_i64()
        .map_or_else(|| "-".to_owned(), |number| number.to_string())
}

/// A Unix millisecond time as an RFC 3339 UTC timestamp.
fn time(value: &Value) -> String {
    value
        .as_i64()
        .and_then(Timestamp::from_unix_millis)
        .map_or_else(|| "-".to_owned(), |at| at.to_string())
}

/// A waiting time such as `850ms`, `42s`, `5m 3s` or `2h 10m`.
fn lag(millis: u64) -> String {
    let secs = millis / 1000;
    match secs {
        0 => format!("{millis}ms"),
        1..60 => format!("{secs}s"),
        60..3600 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, secs / 60 % 60),
    }
}

fn progress(value: &Value) -> String {
    let Some(done) = value["done"].as_u64() else {
        return "-".to_owned();
    };
    match value["total"].as_u64() {
        Some(0) => format!("{done}/0"),
        // Rounded down, so a job is never shown at 100% before it is done.
        Some(total) => format!("{done}/{total} ({}%)", done.saturating_mul(100) / total),
        None => format!("{done} done"),
    }
}

/// JSON text pretty-printed, or as it is when it does not parse.
fn pretty(value: &Value) -> String {
    let raw = text(value);
    serde_json::from_str::<Value>(&raw)
        .ok()
        .and_then(|parsed| serde_json::to_string_pretty(&parsed).ok())
        .map_or(raw, |pretty| pretty.replace('\n', "\n            "))
}

fn one_line(message: &str) -> String {
    let line = message.lines().next().unwrap_or_default();
    if line.chars().count() > 60 {
        let cut: String = line.chars().take(59).collect();
        format!("{cut}…")
    } else {
        line.to_owned()
    }
}

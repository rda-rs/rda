//! `rda linked-roles sync`: registers the application's role connection
//! metadata records (the values its linked roles can require) from a
//! JSON file.
//!
//! The file holds the records as Discord takes them: a JSON array of
//! objects with `type`, `key`, `name`, `description` and optional
//! `name_localizations` / `description_localizations`. The records are
//! checked against Discord's limits before anything is sent, compared
//! with the registered ones, and replaced in one request with `--apply`;
//! without it the command is a dry run.

use std::ffi::OsString;
use std::path::PathBuf;

use rda_http::client::Http;
use rda_http::oauth::RoleConnectionMetadata;
use rda_model::application::ApplicationRoleConnectionsMetadataItem;
use rda_model::id::ApplicationId;

use crate::args::Args;
use crate::{EXIT_DRIFT, EXIT_FAILED, EXIT_OK, Streams, rest, usage_error};

/// The help text of `rda linked-roles`.
pub(crate) const USAGE: &str = "\
Usage: rda linked-roles sync [OPTIONS]

Register the application's role connection metadata records (the values
linked roles can require) from a JSON file: an array of objects with
type, key, name, description and optional name_localizations and
description_localizations, as Discord takes them. At most 5 records.

The records replace the registered ones, so a record left out of the file
is removed. Without --apply this is a dry run that shows the changes.

The token comes from RDA_TOKEN, RDA_TOKEN_FILE or DISCORD_TOKEN, in the
environment or .env; the application from RDA_APPLICATION_ID or the token.

Options:
  --file <FILE>   The records (default: linked-roles.json)
  --apply         Replace the registered records
  -h, --help      Show this help

Exit codes: 0 when up to date or applied, 1 when the file is invalid or a
request failed, 2 for a wrong command line, 3 when a dry run found changes.";

/// The default records file.
const FILE: &str = "linked-roles.json";

/// Runs `rda linked-roles <args>` and returns the exit code.
pub(crate) fn run(args: &[OsString], streams: &mut Streams<'_>) -> u8 {
    let args = match Args::parse(args, &["--apply"], &["--file"]) {
        Ok(args) if args.help => {
            let _ = writeln!(streams.out, "{USAGE}");
            return EXIT_OK;
        }
        Ok(args) => args,
        Err(message) => return usage_error(streams, USAGE, &message),
    };
    if let Err(message) = args.at_most(1) {
        return usage_error(streams, USAGE, &message);
    }
    match args.positionals.first().and_then(|arg| arg.to_str()) {
        Some("sync") => {}
        Some(other) => {
            return usage_error(
                streams,
                USAGE,
                &format!("unknown linked-roles command `{other}`"),
            );
        }
        None => return usage_error(streams, USAGE, "missing the linked-roles command: sync"),
    }
    let path = PathBuf::from(args.value("--file").unwrap_or(FILE));
    let records = match read(&path) {
        Ok(records) => records,
        Err(message) => {
            let _ = writeln!(streams.err, "error: {message}");
            return EXIT_FAILED;
        }
    };
    let apply = args.flag("--apply");
    rest::run(streams, async |http, application, streams| {
        sync(&http, application, &records, apply, streams).await
    })
}

/// Reads and checks the records in `path`.
fn read(path: &PathBuf) -> Result<Vec<RoleConnectionMetadata>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    parse(&text).map_err(|message| format!("{}: {message}", path.display()))
}

/// Parses records in Discord's JSON form and checks each against
/// Discord's limits.
fn parse(text: &str) -> Result<Vec<RoleConnectionMetadata>, String> {
    let items: Vec<ApplicationRoleConnectionsMetadataItem> = serde_json::from_str(text)
        .map_err(|error| format!("not a JSON array of metadata records: {error}"))?;
    let records: Vec<RoleConnectionMetadata> =
        items.iter().map(RoleConnectionMetadata::from).collect();
    for record in &records {
        record
            .validate()
            .map_err(|error| format!("record `{}`: {error}", record.key()))?;
    }
    Ok(records)
}

/// Compares `records` with the registered ones, prints the changes and
/// replaces them when `apply` is set.
async fn sync(
    http: &Http,
    application: ApplicationId,
    records: &[RoleConnectionMetadata],
    apply: bool,
    streams: &mut Streams<'_>,
) -> u8 {
    let registered: Vec<RoleConnectionMetadata> = match http
        .api()
        .list_application_role_connections_metadata(application)
        .await
    {
        Ok(items) => items.iter().map(RoleConnectionMetadata::from).collect(),
        Err(error) => {
            let _ = writeln!(
                streams.err,
                "error: {}",
                rest::unread("the records", &error)
            );
            return EXIT_FAILED;
        }
    };
    if registered == records {
        let _ = writeln!(streams.out, "The linked role records are up to date.");
        return EXIT_OK;
    }
    let _ = writeln!(streams.out, "Linked role records:");
    for record in records {
        let _ = match registered.iter().find(|other| other.key() == record.key()) {
            None => writeln!(streams.out, "  + {}  (new)", record.key()),
            Some(other) if other != record => {
                writeln!(streams.out, "  ~ {}  (changed)", record.key())
            }
            Some(_) => Ok(()),
        };
    }
    for record in &registered {
        if !records.iter().any(|other| other.key() == record.key()) {
            let _ = writeln!(streams.out, "  - {}  (removed)", record.key());
        }
    }
    if !apply {
        let _ = writeln!(
            streams.out,
            "Dry run: nothing was changed. Run the same command with `--apply` to apply."
        );
        return EXIT_DRIFT;
    }
    match http
        .api()
        .update_application_role_connections_metadata(application, records.to_vec())
        .await
    {
        Ok(saved) => {
            let _ = writeln!(streams.out, "Registered {} record(s).", saved.len());
            EXIT_OK
        }
        Err(error) => {
            let _ = writeln!(streams.err, "{}", rest::failure("the records", &error));
            EXIT_FAILED
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rda_http::route::Method;
    use rda_model::secret::Token;
    use rda_rt::tokio::{RealClock, TaskTracker, TokioRuntime};
    use rda_test::mock::{MockDiscord, MockResponse};

    use super::*;

    const METADATA: &str = "/applications/{application_id}/role-connections/metadata";
    // discord: resources/application-role-connection-metadata.mdx,
    // "Application Role Connection Metadata Structure" (type 7 is
    // BOOLEAN_EQUAL, 2 INTEGER_GREATER_THAN_OR_EQUAL).
    const FILE: &str = r#"[
        {"type": 7, "key": "verified", "name": "Verified", "description": "Has a verified account"},
        {"type": 2, "key": "level", "name": "Level", "description": "Reached this level",
         "name_localizations": {"de": "Stufe"}}
    ]"#;
    const REGISTERED: &str = r#"[
        {"type": 7, "key": "verified", "name": "Verified", "description": "Has a verified account"},
        {"type": 7, "key": "booster", "name": "Booster", "description": "Boosts the server"}
    ]"#;

    fn sync_against(discord: &MockDiscord, apply: bool) -> (u8, String, String) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let records = parse(FILE).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = runtime.block_on(async {
            let (http, _limiter) = Http::builder(Token::new("abc.def").unwrap())
                .transport(discord.transport())
                .build(
                    &TokioRuntime::new(TaskTracker::new()),
                    Arc::new(RealClock::new()),
                )
                .unwrap();
            let mut streams = Streams {
                out: &mut out,
                err: &mut err,
            };
            let application = ApplicationId::new(1).unwrap();
            sync(&http, application, &records, apply, &mut streams).await
        });
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn a_dry_run_shows_the_changes() {
        let discord = MockDiscord::new();
        discord.respond(Method::Get, METADATA, MockResponse::json(200, REGISTERED));
        let (code, out, _) = sync_against(&discord, false);
        assert_eq!(code, EXIT_DRIFT);
        assert!(out.contains("+ level  (new)"), "{out}");
        assert!(out.contains("- booster  (removed)"), "{out}");
        assert!(
            !out.contains("verified"),
            "unchanged records are left out: {out}"
        );
        assert!(discord.calls_to(Method::Put, METADATA).is_empty());
    }

    #[test]
    fn apply_replaces_the_records() {
        let discord = MockDiscord::new();
        discord.respond(Method::Get, METADATA, MockResponse::json(200, REGISTERED));
        discord.respond(Method::Put, METADATA, MockResponse::json(200, FILE));
        let (code, out, err) = sync_against(&discord, true);
        assert_eq!(code, EXIT_OK, "{err}");
        assert!(out.contains("Registered 2 record(s)."), "{out}");
        let puts = discord.calls_to(Method::Put, METADATA);
        let body: serde_json::Value = serde_json::from_slice(&puts[0].body).unwrap();
        assert_eq!(body[1]["key"], "level");
        assert_eq!(body[1]["name_localizations"]["de"], "Stufe");
    }

    #[test]
    fn matching_records_send_nothing() {
        let discord = MockDiscord::new();
        discord.respond(Method::Get, METADATA, MockResponse::json(200, FILE));
        let (code, out, _) = sync_against(&discord, true);
        assert_eq!(code, EXIT_OK);
        assert!(out.contains("up to date"), "{out}");
        assert!(discord.calls_to(Method::Put, METADATA).is_empty());
    }

    #[test]
    fn a_rejected_token_says_what_to_do() {
        let discord = MockDiscord::new();
        let refused = r#"{"message": "401: Unauthorized", "code": 0}"#;
        discord.respond(Method::Get, METADATA, MockResponse::json(401, refused));
        let (code, _, err) = sync_against(&discord, false);
        assert_eq!(code, EXIT_FAILED);
        assert!(err.contains("Discord does not accept the token"), "{err}");
    }

    #[test]
    fn invalid_files_are_refused() {
        assert!(parse("{}").is_err());
        let error = parse(r#"[{"type": 7, "key": "Not Valid", "name": "N", "description": "D"}]"#)
            .unwrap_err();
        assert!(error.contains("Not Valid"), "{error}");
    }
}
